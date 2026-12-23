//! Window manager core: X11 state and event handling.
//!
//! The core never calls into Lua directly. Anything that needs Lua (hooks,
//! key bindings, Lua layouts, widget updates) is queued as a [`Signal`] and
//! run by the main loop (see `app.rs`) once the core is no longer borrowed.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use mlua::Function;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

use crate::config::Config;
use crate::draw::Font;
use crate::keys::{self, Keymap};
use crate::layout::{Builtin, Rect};
use crate::world::World;
use crate::world::anim::Tween;

/// How long a bar notice stays up.
const NOTICE_TIME: Duration = Duration::from_secs(4);
/// A client that hasn't answered `_NET_WM_PING` after this is hung.
const PING_TIMEOUT: Duration = Duration::from_secs(3);

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        WM_TAKE_FOCUS,
        WM_STATE,
        WM_NAME,
        WM_CLASS,
        WM_HINTS,
        WM_NORMAL_HINTS,
        WM_TRANSIENT_FOR,
        UTF8_STRING,
        MANAGER,
        _NET_SYSTEM_TRAY_OPCODE,
        _NET_SYSTEM_TRAY_ORIENTATION,
        _NET_SYSTEM_TRAY_VISUAL,
        _XEMBED,
        _XEMBED_INFO,
        _XROOTPMAP_ID,
        ESETROOT_PMAP_ID,
        _NET_SUPPORTED,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_NAME,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_DEMANDS_ATTENTION,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_BELOW,
        _NET_WM_STATE_STICKY,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER,
        _NET_WM_ALLOWED_ACTIONS,
        _NET_WM_ACTION_MOVE,
        _NET_WM_ACTION_RESIZE,
        _NET_WM_ACTION_FULLSCREEN,
        _NET_WM_ACTION_CLOSE,
        _NET_WM_ACTION_CHANGE_DESKTOP,
        _NET_WM_ACTION_ABOVE,
        _NET_WM_ACTION_BELOW,
        _NET_WM_ACTION_MAXIMIZE_HORZ,
        _NET_WM_ACTION_MAXIMIZE_VERT,
        _NET_WM_ACTION_STICK,
        _NET_WORKAREA,
        _NET_FRAME_EXTENTS,
        _NET_REQUEST_FRAME_EXTENTS,
        _NET_DESKTOP_VIEWPORT,
        _NET_DESKTOP_GEOMETRY,
        _NET_WM_PID,
        _NET_WM_BYPASS_COMPOSITOR,
        _NET_WM_PING,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _NET_WM_WINDOW_TYPE_MENU,
        _NET_WM_WINDOW_TYPE_POPUP_MENU,
        _NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
        _NET_WM_WINDOW_TYPE_TOOLTIP,
        _NET_WM_WINDOW_TYPE_COMBO,
        _NET_WM_WINDOW_TYPE_DND,
        _NET_ACTIVE_WINDOW,
        _NET_CLIENT_LIST,
        _NET_CLOSE_WINDOW,
        _NET_NUMBER_OF_DESKTOPS,
        _NET_CURRENT_DESKTOP,
        _NET_DESKTOP_NAMES,
        _NET_WM_DESKTOP,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WM_WINDOW_TYPE_SPLASH,
        _NET_WM_WINDOW_TYPE_TOOLBAR,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_STRUT,
        _NET_WM_STRUT_PARTIAL,
        _MLCDE_STATE,
        _MLCDE_WORLD,
        CLIPBOARD,
        TARGETS,
        TIMESTAMP,
        INCR,
        IMAGE_PNG: b"image/png",
    }
}

#[derive(Clone, Debug)]
pub enum Arg {
    Client(Window),
    Int(i64),
    Num(f64),
    Str(String),
    Bool(bool),
    Nil,
}

pub enum Signal {
    Hook(&'static str, Vec<Arg>),
    Call(Function, Vec<Arg>),
    WidgetUpdate(String),
}

#[derive(Clone, Debug, Default)]
pub struct Segment {
    /// A built-in icon before the text (see icons.rs).
    pub icon: Option<String>,
    pub text: String,
    pub fg: Option<u32>,
    pub bg: Option<u32>,
}

pub struct Widget {
    pub name: String,
    pub content: Vec<Segment>,
    pub update: Option<Function>,
    pub on_click: Option<Function>,
    pub timer: Option<u64>,
}

pub enum TimerAction {
    Call(Function),
    Widget(String),
}

pub struct Timer {
    pub id: u64,
    pub next: Instant,
    pub interval: Option<Duration>,
    pub action: TimerAction,
}

pub enum LayoutKind {
    Builtin(Builtin),
    Lua(Function),
}

pub struct LayoutDef {
    pub name: String,
    pub symbol: String,
    pub kind: LayoutKind,
}

pub struct Client {
    pub win: Window,
    pub ws: usize,
    pub geom: Rect,
    pub float_geom: Rect,
    pub floating: bool,
    pub fullscreen: bool,
    pub urgent: bool,
    /// `_NET_WM_STATE` atoms, written back whole whenever one changes (so
    /// states the client set itself aren't erased).
    pub net_state: Vec<Atom>,
    /// Parked out of sight: `_NET_WM_STATE_HIDDEN` and WM_STATE = Iconic are set,
    /// so apps can stop rendering (issue #8). The window stays mapped.
    pub hidden: bool,
    /// Floating geometry before `_NET_WM_STATE_MAXIMIZED_*` was set.
    pub pre_max: Option<Rect>,
    /// `_NET_WM_PID`, if set.
    pub pid: Option<u32>,
    /// `_NET_WM_BYPASS_COMPOSITOR` (#40): 0 no preference, 1 please
    /// unredirect me (games, video), 2 keep compositing me.
    pub bypass: u32,
    pub managed_at: Instant,
    /// Tectonic mode: the monitor it is fullscreen on (the camera may move away
    /// from where the window is in the world).
    pub fs_mon: usize,
    /// When it became fullscreen: the newest wins its monitor.
    pub fs_at: Instant,
    /// The client answers `_NET_WM_PING`; when the last ping was sent and
    /// not yet answered.
    pub ping: bool,
    pub ping_sent: Option<Instant>,
    pub fixed: bool,
    pub never_focus: bool,
    pub can_delete: bool,
    pub take_focus: bool,
    pub class: String,
    pub instance: String,
    pub title: String,
    pub transient_for: Option<Window>,
    pub border: u16,
    /// Tectonic mode: outer rect (borders included) in world space.
    pub world: Rect,
    /// Tectonic mode: in-flight slide of the top-left corner towards `world`.
    pub slide: Option<Tween>,
    /// Tectonic mode: glued to the glass (screen space, uses `float_geom`).
    pub pinned: bool,
    /// Classic mode: last outer rect on screen, relative to its monitor
    /// (where the zoom view draws it while its workspace is hidden).
    pub shown: Option<Rect>,
}

pub struct Workspace {
    pub name: String,
    pub layout: usize,
    pub ratio: f32,
    pub nmaster: usize,
    /// Tiling order.
    pub clients: Vec<Window>,
    /// Focus history, most recent last.
    pub history: Vec<Window>,
}

#[derive(Clone, Copy)]
pub enum HitTarget {
    Workspace(usize),
    Layout,
    Title,
    Widget(usize),
    Radar,
}

pub struct Monitor {
    pub rect: Rect,
    pub ws: usize,
    pub prev_ws: usize,
    pub bar: Window,
    pub hits: Vec<(i32, i32, HitTarget)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DragKind {
    Move,
    Resize,
    /// Drag the camera across the world.
    Pan,
}

pub struct Drag {
    pub win: Window,
    pub kind: DragKind,
    pub start: (i32, i32),
    pub geom: Rect,
    /// Camera position when a pan started.
    pub cam: (f64, f64),
}

pub enum ButtonAction {
    Move,
    Resize,
    Pan,
    Lua(Function),
}

pub struct KeyBinding {
    pub spec: String,
    pub mods: u16,
    pub sym: u32,
    pub func: Function,
    pub desc: String,
}

pub struct ButtonBinding {
    pub mods: u16,
    pub button: u8,
    pub action: ButtonAction,
    pub on_root: bool,
}

/// Screen coordinates are clamped to ±this before reaching X (see `Core::configure`).
pub const OFFSCREEN: i32 = 16000;

/// Tectonic mode: a window this close to a monitor still counts as visible,
/// so panning along an edge doesn't flip it between hidden and shown.
const HIDE_MARGIN: i32 = 64;

/// (monitor, work area, tiled windows, computed rects or None for floating)
pub type Arrangement = (usize, Rect, Vec<Window>, Option<Vec<Rect>>);

pub struct Dock {
    pub geom: Rect,
    pub strut: [i32; 4], // left right top bottom
}

pub struct Core {
    pub conn: RustConnection,
    pub root: Window,
    pub depth: u8,
    pub visual: Visualid,
    pub screen_w: i32,
    pub screen_h: i32,
    pub atoms: Atoms,
    pub gc: Gcontext,
    pub check_win: Window,
    pub cursor: Cursor,

    pub cfg: Config,
    pub font: Font,
    /// For titles (notifications).
    pub bold: Font,
    /// What mlcde's own surfaces show through (see glass.rs).
    pub glass: crate::glass::Glass,
    /// The wallpaper right behind each bar: (pixmap, place, pixels).
    pub bar_back: std::collections::HashMap<usize, (Pixmap, Rect, Vec<u32>)>,
    pub clients: HashMap<Window, Client>,
    pub workspaces: Vec<Workspace>,
    pub monitors: Vec<Monitor>,
    pub mon: usize,
    pub focused: Option<Window>,
    pub docks: HashMap<Window, Dock>,

    pub keymap: Keymap,
    pub numlock: u16,
    pub keys: Vec<KeyBinding>,
    pub buttons: Vec<ButtonBinding>,
    pub hooks: HashMap<String, Vec<Function>>,
    pub layouts: Vec<LayoutDef>,
    pub widgets: Vec<Widget>,
    pub timers: Vec<Timer>,
    pub next_timer: u64,
    pub status_text: String,
    pub error: Option<(String, Instant)>,
    /// A short informational message for the bar (e.g. "screenshot saved").
    pub notice: Option<(String, Instant)>,

    pub signals: VecDeque<Signal>,
    pub dirty_layout: bool,
    pub dirty_bar: bool,
    pub dirty_grabs: bool,
    pub pending_map: Vec<Window>,
    pub pending_focus: Option<Window>,
    /// The last key binding, menu choice or bar click, and the last program
    /// started because of one (see fullscreen.rs).
    pub input_at: Option<Instant>,
    pub launched_at: Option<Instant>,
    pub drag: Option<Drag>,
    pub menu: Option<crate::menu::Menu>,
    pub zoom: Option<crate::zoom::ZoomView>,
    pub dirty_zoom: bool,
    /// The screenshot region picker, while open.
    pub picker: Option<crate::shot::Picker>,
    /// A window capture waiting for the window to repaint (#31, #33).
    pub winshot: Option<crate::shot::WinShot>,
    pub shot_delayed: Option<crate::shot::Delayed>,
    pub comp_sup: crate::comp_proc::Supervisor,
    /// Where the pointer was at the last EnterNotify, or when focus last
    /// changed some other way (see the EnterNotify handler).
    pub enter_at: Option<(i16, i16)>,
    pub game: crate::gamemode::Game,
    focus_by_pointer: bool,
    pub damage_ready: std::cell::Cell<bool>,
    /// Clipboard contents mlcde serves (screenshots).
    pub clip: crate::shot::Clip,
    /// Screenshots being encoded/saved in the background.
    pub shots: crate::shot::Jobs,
    /// Commands run by `de.spawn_read`, whose output is still coming.
    pub procs: crate::procs::Procs,
    /// The system tray, while a bar section lists `tray` (see `tray.rs`).
    pub tray: Option<crate::tray::Tray>,
    pub wallpaper: crate::wallpaper::State,
    /// Desktop notifications (see `notify.rs`).
    pub notes: crate::notify::State,
    /// MIT-SHM for screenshots: None until tried, then whether it works (#30).
    pub shm: std::cell::Cell<Option<bool>>,
    pub dirty_wallpaper: bool,
    /// The built-in compositor (opt-in, see `compositor.rs`).
    pub comp: crate::compositor::State,
    pub thumbs: crate::thumbs::Thumbs,
    /// Zoom scale when a touchpad pinch began.
    pub pinch: Option<f64>,
    pub xi: crate::input::Xi,
    /// RandR output → connected, to notice monitors being plugged in or out.
    pub output_conn: HashMap<u32, bool>,
    pub world: World,
    pub telemetry: crate::telemetry::Telemetry,
    /// The camera moved because of the user (not a reveal): refocus when it lands.
    pub pan_user: bool,
    pub pan_pending: bool,
    pub last_stack: Vec<Window>,
    /// What `_NET_WORKAREA` was last written from.
    pub last_workarea: Vec<u32>,
    pub running: bool,
    pub restart: bool,
    pub started: bool,
}

/// Information gathered about a new window before managing it.
struct WinInfo {
    geom: Rect,
    class: String,
    instance: String,
    title: String,
    transient_for: Option<Window>,
    types: Vec<Atom>,
    fixed: bool,
    never_focus: bool,
    urgent: bool,
    protocols: Vec<Atom>,
    saved: Option<Saved>,
    net_state: Vec<Atom>,
}

/// Per-window state kept in `_MLCDE_STATE` so restarts keep everything in place.
struct Saved {
    ws: usize,
    floating: bool,
    world: Option<Rect>,
    pinned: bool,
}

impl Core {
    pub fn new(conn: RustConnection, screen_num: usize) -> Result<Core, String> {
        let screen = conn.setup().roots[screen_num].clone();
        let root = screen.root;
        let e = |e: &dyn std::fmt::Display| e.to_string();

        let attrs = ChangeWindowAttributesAux::new().event_mask(
            EventMask::SUBSTRUCTURE_REDIRECT
                | EventMask::SUBSTRUCTURE_NOTIFY
                | EventMask::BUTTON_PRESS
                | EventMask::POINTER_MOTION
                | EventMask::ENTER_WINDOW
                | EventMask::PROPERTY_CHANGE
                | EventMask::STRUCTURE_NOTIFY,
        );
        conn.change_window_attributes(root, &attrs)
            .map_err(|x| e(&x))?
            .check()
            .map_err(|_| "another window manager is already running".to_string())?;

        let atoms = Atoms::new(&conn).map_err(|x| e(&x))?.reply().map_err(|x| e(&x))?;
        let gc = conn.generate_id().map_err(|x| e(&x))?;
        conn.create_gc(gc, root, &CreateGCAux::new().graphics_exposures(0)).map_err(|x| e(&x))?;

        // left_ptr cursor from the core cursor font
        let cursor_font = conn.generate_id().map_err(|x| e(&x))?;
        let cursor = conn.generate_id().map_err(|x| e(&x))?;
        let _ = conn.open_font(cursor_font, b"cursor");
        let _ = conn.create_glyph_cursor(cursor, cursor_font, cursor_font, 68, 69, 0, 0, 0, 0xffff, 0xffff, 0xffff);
        let _ = conn.close_font(cursor_font);
        let _ = conn.change_window_attributes(root, &ChangeWindowAttributesAux::new().cursor(cursor));

        // EWMH check window
        let check_win = conn.generate_id().map_err(|x| e(&x))?;
        conn.create_window(
            0,
            check_win,
            root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .map_err(|x| e(&x))?;
        for w in [root, check_win] {
            let _ = conn.change_property32(
                PropMode::REPLACE,
                w,
                atoms._NET_SUPPORTING_WM_CHECK,
                AtomEnum::WINDOW,
                &[check_win],
            );
        }
        let _ = conn.change_property8(PropMode::REPLACE, check_win, atoms._NET_WM_NAME, atoms.UTF8_STRING, b"mlcde");
        let supported = [
            atoms._NET_SUPPORTED,
            atoms._NET_SUPPORTING_WM_CHECK,
            atoms._NET_WM_NAME,
            atoms._NET_WM_STATE,
            atoms._NET_WM_STATE_FULLSCREEN,
            atoms._NET_WM_STATE_DEMANDS_ATTENTION,
            atoms._NET_WM_STATE_HIDDEN,
            atoms._NET_WM_STATE_ABOVE,
            atoms._NET_WM_STATE_BELOW,
            atoms._NET_WM_STATE_STICKY,
            atoms._NET_WM_STATE_MAXIMIZED_VERT,
            atoms._NET_WM_STATE_MAXIMIZED_HORZ,
            atoms._NET_WM_STATE_SKIP_TASKBAR,
            atoms._NET_WM_STATE_SKIP_PAGER,
            atoms._NET_WM_ALLOWED_ACTIONS,
            atoms._NET_WORKAREA,
            atoms._NET_FRAME_EXTENTS,
            atoms._NET_REQUEST_FRAME_EXTENTS,
            atoms._NET_DESKTOP_VIEWPORT,
            atoms._NET_DESKTOP_GEOMETRY,
            atoms._NET_WM_PID,
            atoms._NET_WM_BYPASS_COMPOSITOR,
            atoms._NET_WM_PING,
            atoms._NET_WM_WINDOW_TYPE_NOTIFICATION,
            atoms._NET_WM_WINDOW_TYPE_MENU,
            atoms._NET_WM_WINDOW_TYPE_POPUP_MENU,
            atoms._NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
            atoms._NET_WM_WINDOW_TYPE_TOOLTIP,
            atoms._NET_WM_WINDOW_TYPE_UTILITY,
            atoms._NET_WM_WINDOW_TYPE_SPLASH,
            atoms._NET_ACTIVE_WINDOW,
            atoms._NET_CLIENT_LIST,
            atoms._NET_CLOSE_WINDOW,
            atoms._NET_NUMBER_OF_DESKTOPS,
            atoms._NET_CURRENT_DESKTOP,
            atoms._NET_DESKTOP_NAMES,
            atoms._NET_WM_DESKTOP,
            atoms._NET_WM_WINDOW_TYPE,
            atoms._NET_WM_WINDOW_TYPE_DOCK,
            atoms._NET_WM_WINDOW_TYPE_DIALOG,
            atoms._NET_WM_STRUT,
            atoms._NET_WM_STRUT_PARTIAL,
        ];
        let _ = conn.change_property32(PropMode::REPLACE, root, atoms._NET_SUPPORTED, AtomEnum::ATOM, &supported);
        let _ = conn.delete_property(root, atoms._NET_CLIENT_LIST);

        let _ = conn.randr_select_input(root, randr::NotifyMask::SCREEN_CHANGE | randr::NotifyMask::OUTPUT_CHANGE);
        let xi = crate::input::Xi::init(&conn, root);

        let cfg = Config::default();
        let font = Font::load(&cfg.fonts, cfg.font_size)?;
        // (load_font replaces it once the config ran)
        let bold = Font::load(&cfg.fonts, cfg.font_size)?;
        let bar_bg = cfg.colors.bar_bg;
        let thumbs = crate::thumbs::Thumbs::probe(&conn, &screen);
        let mut core = Core {
            conn,
            root,
            depth: screen.root_depth,
            visual: screen.root_visual,
            screen_w: screen.width_in_pixels as i32,
            screen_h: screen.height_in_pixels as i32,
            atoms,
            gc,
            check_win,
            cursor,
            cfg,
            font,
            bold,
            glass: crate::glass::Glass::solid(bar_bg),
            bar_back: Default::default(),
            clients: HashMap::new(),
            workspaces: vec![],
            monitors: vec![],
            mon: 0,
            focused: None,
            docks: HashMap::new(),
            keymap: Keymap::default(),
            numlock: 0,
            keys: vec![],
            buttons: vec![],
            hooks: HashMap::new(),
            layouts: Builtin::ALL
                .iter()
                .map(|(n, s, b)| LayoutDef {
                    name: n.to_string(),
                    symbol: s.to_string(),
                    kind: LayoutKind::Builtin(*b),
                })
                .collect(),
            widgets: vec![],
            timers: vec![],
            next_timer: 1,
            status_text: String::new(),
            error: None,
            notice: None,
            signals: VecDeque::new(),
            dirty_layout: true,
            dirty_bar: true,
            dirty_grabs: true,
            pending_map: vec![],
            pending_focus: None,
            input_at: None,
            launched_at: None,
            drag: None,
            menu: None,
            zoom: None,
            dirty_zoom: false,
            winshot: None,
            shot_delayed: None,
            comp_sup: Default::default(),
            enter_at: None,
            game: Default::default(),
            focus_by_pointer: false,
            damage_ready: Default::default(),
            picker: None,
            procs: Default::default(),
            comp: Default::default(),
            clip: Default::default(),
            shots: Default::default(),
            tray: None,
            wallpaper: Default::default(),
            notes: Default::default(),
            shm: Default::default(),
            dirty_wallpaper: false,
            thumbs,
            pinch: None,
            xi,
            output_conn: HashMap::new(),
            world: World::new(),
            telemetry: Default::default(),
            pan_user: false,
            pan_pending: false,
            last_stack: vec![],
            last_workarea: vec![],
            running: true,
            restart: false,
            started: false,
        };
        core.sync_workspaces();
        core.refresh_keymap();
        Ok(core)
    }

    // ------------------------------------------------------------------
    // Startup

    /// Called after the user config ran: sets up monitors, bars and adopts
    /// windows that already exist (e.g. after a restart).
    pub fn start(&mut self) {
        self.load_font();
        self.sync_workspaces();
        // Resolve the default layout now: Lua layouts may be registered after de.config{}.
        match self.layout_index(&self.cfg.default_layout) {
            Some(l) => self.workspaces.iter_mut().for_each(|w| w.layout = l),
            None => self.report_error(format!("unknown default_layout '{}'", self.cfg.default_layout)),
        }
        self.update_monitors();
        if let Ok(s) = crate::outputs::query(&self.conn, self.root) {
            self.output_conn = s.outputs.iter().map(|o| (o.id, o.connected)).collect();
        }
        self.apply_output_rules(None);
        self.dirty_wallpaper = true;
        self.status_text = self.text_prop(self.root, self.atoms.WM_NAME);
        if self.tectonic() {
            self.restore_world();
        }
        self.adopt_existing();
        self.started = true;
        self.notify_sync();
        self.sync_telemetry();
        self.dirty_grabs = true;
        self.dirty_layout = true;
        self.dirty_bar = true;
        self.update_desktop_props();
        self.focus(None);
    }

    fn adopt_existing(&mut self) {
        let Ok(Ok(tree)) = self.conn.query_tree(self.root).map(|c| c.reply()) else { return };
        let mut transients = vec![];
        for &w in &tree.children {
            if self.monitors.iter().any(|m| m.bar == w) || w == self.check_win {
                continue;
            }
            let Ok(Ok(a)) = self.conn.get_window_attributes(w).map(|c| c.reply()) else { continue };
            if a.override_redirect || a.map_state != MapState::VIEWABLE {
                continue;
            }
            if self.is_tray_icon(w) {
                // put back on the root window when the last mlcde exited
                self.tray_dock(w);
            } else if self.prop_window(w, self.atoms.WM_TRANSIENT_FOR).is_some() {
                transients.push(w);
            } else {
                self.manage(w);
            }
        }
        for w in transients {
            self.manage(w);
        }
    }

    pub fn sync_workspaces(&mut self) {
        let names = self.cfg.workspaces.clone();
        let layout = self.layout_index(&self.cfg.default_layout).unwrap_or(0);
        while self.workspaces.len() < names.len() {
            self.workspaces.push(Workspace {
                name: String::new(),
                layout,
                ratio: self.cfg.master_ratio,
                nmaster: self.cfg.master_count,
                clients: vec![],
                history: vec![],
            });
        }
        // Shrinking: move clients from removed workspaces to the last one.
        if self.workspaces.len() > names.len() {
            let removed: Vec<Window> =
                self.workspaces.drain(names.len()..).flat_map(|w| w.clients.into_iter()).collect();
            let last = names.len() - 1;
            for w in removed {
                if let Some(c) = self.clients.get_mut(&w) {
                    c.ws = last;
                }
                self.workspaces[last].clients.push(w);
            }
            for m in &mut self.monitors {
                m.ws = m.ws.min(last);
                m.prev_ws = m.prev_ws.min(last);
            }
        }
        for (ws, n) in self.workspaces.iter_mut().zip(names) {
            ws.name = n;
        }
        self.dirty_layout = true;
        self.dirty_bar = true;
        self.update_desktop_props();
    }

    fn load_font(&mut self) {
        match Font::load(&self.cfg.fonts, self.cfg.font_size) {
            Ok(f) => self.font = f,
            Err(e) => self.report_error(format!("font: {e}")),
        }
        let fonts = &self.cfg.fonts;
        let names: Vec<String> = fonts
            .iter()
            .filter(|f| !f.contains('/'))
            .map(|f| format!("{f}:bold"))
            .chain(fonts.iter().cloned())
            .collect();
        if let Ok(f) = Font::load(&names, self.cfg.font_size) {
            self.bold = f;
        }
        self.dirty_bar = true;
    }

    /// Font changed via de.config: before startup the font is loaded once in start().
    pub fn reload_font(&mut self) {
        if self.started {
            self.load_font();
            self.update_monitors();
        }
    }

    pub fn intern(&self, name: &str) -> Atom {
        self.conn.intern_atom(false, name.as_bytes()).ok().and_then(|c| c.reply().ok()).map_or(NONE, |r| r.atom)
    }

    pub fn bar_height(&self) -> i32 {
        if !self.cfg.bar.enabled {
            0
        } else if self.cfg.bar.height > 0 {
            self.cfg.bar.height as i32
        } else {
            self.font.height + if self.cfg.bar.floating { 16 } else { 10 }
        }
    }

    /// Top and height of the islands inside the bar window.
    pub fn bar_island(&self) -> (i32, i32) {
        let h = self.bar_height();
        if !self.cfg.bar.floating {
            return (0, h);
        }
        // a low bar gives up its margin before its content
        let m = ((h - self.font.height - 6) / 2).clamp(0, 5);
        // nearer to the windows than to the screen edge: they have a gap of their own
        let inner = h - m - m / 2;
        (if self.cfg.bar.top { m } else { m / 2 }, inner)
    }

    pub fn update_monitors(&mut self) {
        let mut rects: Vec<Rect> = vec![];
        if let Ok(Ok(r)) = self.conn.randr_get_monitors(self.root, true).map(|c| c.reply()) {
            for m in r.monitors {
                let r = Rect::new(m.x as i32, m.y as i32, m.width as i32, m.height as i32);
                if r.w > 0 && !rects.contains(&r) {
                    rects.push(r);
                }
            }
        }
        if let Ok(Ok(g)) = self.conn.get_geometry(self.root).map(|c| c.reply()) {
            self.screen_w = g.width as i32;
            self.screen_h = g.height as i32;
        }
        if rects.is_empty() {
            rects.push(Rect::new(0, 0, self.screen_w, self.screen_h));
        }
        rects.sort_by_key(|r| (r.x, r.y));

        // Drop extra monitors.
        while self.monitors.len() > rects.len() {
            let Some(m) = self.monitors.pop() else { break };
            self.tray_park(m.bar);
            let _ = self.conn.destroy_window(m.bar);
        }
        for (i, r) in rects.into_iter().enumerate() {
            if i >= self.monitors.len() {
                let ws = (0..self.workspaces.len()).find(|w| !self.monitors.iter().any(|m| m.ws == *w)).unwrap_or(0);
                self.monitors.push(Monitor { rect: r, ws, prev_ws: ws, bar: NONE, hits: vec![] });
            }
            self.monitors[i].rect = r;
        }
        self.mon = self.mon.min(self.monitors.len() - 1);
        self.recreate_bars();
        self.dirty_layout = true;
        self.dirty_bar = true;
        self.dirty_wallpaper = true;
    }

    fn recreate_bars(&mut self) {
        let h = self.bar_height();
        for i in 0..self.monitors.len() {
            let r = self.monitors[i].rect;
            let y = if self.cfg.bar.top { r.y } else { r.y + r.h - h };
            if self.monitors[i].bar != NONE {
                if h == 0 {
                    self.tray_park(self.monitors[i].bar);
                    let _ = self.conn.destroy_window(self.monitors[i].bar);
                    self.monitors[i].bar = NONE;
                } else {
                    let aux = ConfigureWindowAux::new().x(r.x).y(y).width(r.w as u32).height(h as u32);
                    let _ = self.conn.configure_window(self.monitors[i].bar, &aux);
                }
                continue;
            }
            if h == 0 {
                continue;
            }
            let Ok(win) = self.conn.generate_id() else { continue };
            let aux = CreateWindowAux::new()
                .override_redirect(1)
                .background_pixel(self.cfg.colors.bar_bg)
                .event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS)
                .cursor(self.cursor);
            let _ = self.conn.create_window(
                self.depth,
                win,
                self.root,
                r.x as i16,
                y as i16,
                r.w as u16,
                h as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                self.visual,
                &aux,
            );
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                win,
                self.atoms._NET_WM_WINDOW_TYPE,
                AtomEnum::ATOM,
                &[self.atoms._NET_WM_WINDOW_TYPE_DOCK],
            );
            let _ =
                self.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"mlcde-bar");
            let _ = self.conn.map_window(win);
            self.monitors[i].bar = win;
        }
        self.tray_sync();
    }

    /// Applies the `outputs` config rules (all, or one output's) through RandR.
    pub fn apply_output_rules(&mut self, only: Option<&str>) {
        if self.cfg.outputs.is_empty() {
            return;
        }
        let r = (|| {
            let s = crate::outputs::query(&self.conn, self.root)?;
            let wants = crate::outputs::resolve_rules(&s, &self.cfg.outputs, only);
            if wants.is_empty() {
                return Ok(false);
            }
            let p = crate::outputs::plan(&s, &wants)?;
            if p.is_empty() {
                return Ok(false);
            }
            crate::outputs::apply(&self.conn, self.root, &s, &p).map(|_| true)
        })();
        match r {
            Ok(true) => {
                crate::log::info!(
                    "wm",
                    "applied the outputs config{}",
                    only.map(|n| format!(" for {n}")).unwrap_or_default()
                );
                self.update_monitors();
            }
            Ok(false) => {}
            Err(e) => self.report_error(format!("outputs: {e}")),
        }
    }

    // ------------------------------------------------------------------
    // Errors / signals

    pub fn report_error(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        crate::log::error!("wm", "{msg}");
        self.error = Some((msg, Instant::now()));
        self.dirty_bar = true;
    }

    /// Shows an informational message in the bar for a few seconds.
    pub fn notice(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        crate::log::info!("notice", "{msg}");
        self.notice = Some((msg, Instant::now()));
        self.dirty_bar = true;
    }

    pub fn emit(&mut self, name: &'static str, args: Vec<Arg>) {
        if self.hooks.get(name).is_some_and(|h| !h.is_empty()) {
            self.signals.push_back(Signal::Hook(name, args));
        }
    }

    // ------------------------------------------------------------------
    // Properties

    pub fn text_prop(&self, win: Window, atom: Atom) -> String {
        let get = |a: Atom| -> Option<String> {
            let r = self.conn.get_property(false, win, a, AtomEnum::ANY, 0, 1024).ok()?.reply().ok()?;
            if r.value.is_empty() {
                return None;
            }
            Some(String::from_utf8_lossy(&r.value).trim_end_matches('\0').to_string())
        };
        if atom == self.atoms.WM_NAME || atom == u32::from(AtomEnum::WM_NAME) {
            get(self.atoms._NET_WM_NAME).or_else(|| get(AtomEnum::WM_NAME.into())).unwrap_or_default()
        } else {
            get(atom).unwrap_or_default()
        }
    }

    pub fn prop32(&self, win: Window, atom: Atom, len: u32) -> Vec<u32> {
        self.conn
            .get_property(false, win, atom, AtomEnum::ANY, 0, len)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|v| v.collect()))
            .unwrap_or_default()
    }

    fn prop_window(&self, win: Window, atom: Atom) -> Option<Window> {
        self.prop32(win, atom, 1).first().copied().filter(|&w| w != NONE)
    }

    fn read_info(&self, win: Window) -> Option<WinInfo> {
        let g = self.conn.get_geometry(win).ok()?.reply().ok()?;
        let class_raw = self
            .conn
            .get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.value)
            .unwrap_or_default();
        let mut parts = class_raw.split(|&b| b == 0).map(|s| String::from_utf8_lossy(s).to_string());
        let instance = parts.next().unwrap_or_default();
        let class = parts.next().unwrap_or_default();

        // WM_NORMAL_HINTS: flags at [0], min w/h at [5,6], max w/h at [7,8]
        let hints = self.prop32(win, self.atoms.WM_NORMAL_HINTS, 18);
        let fixed = hints.len() >= 9 && {
            let flags = hints[0];
            let (pmin, pmax) = (flags & 16 != 0, flags & 32 != 0);
            pmin && pmax && hints[5] == hints[7] && hints[6] == hints[8] && hints[5] > 0
        };
        // WM_HINTS: flags [0], input [1]; urgency flag = 256
        let wmh = self.prop32(win, self.atoms.WM_HINTS, 9);
        let never_focus = wmh.len() >= 2 && wmh[0] & 1 != 0 && wmh[1] == 0;
        let urgent = !wmh.is_empty() && wmh[0] & 256 != 0;
        let saved = {
            let s = self.prop32(win, self.atoms._MLCDE_STATE, 8);
            (s.len() >= 2).then(|| Saved {
                ws: s[0] as usize,
                floating: s[1] != 0,
                world: (s.len() >= 8 && s[2] != 0)
                    .then(|| Rect::new(s[3] as i32, s[4] as i32, s[5] as i32, s[6] as i32))
                    .filter(|r| r.w > 0 && r.h > 0),
                pinned: s.len() >= 8 && s[7] != 0,
            })
        };
        let state = self.prop32(win, self.atoms._NET_WM_STATE, 16);
        Some(WinInfo {
            geom: Rect::new(g.x as i32, g.y as i32, g.width as i32, g.height as i32),
            class,
            instance,
            title: self.text_prop(win, self.atoms.WM_NAME),
            transient_for: self.prop_window(win, self.atoms.WM_TRANSIENT_FOR),
            types: self.prop32(win, self.atoms._NET_WM_WINDOW_TYPE, 16),
            fixed,
            never_focus,
            urgent,
            protocols: self.prop32(win, self.atoms.WM_PROTOCOLS, 16),
            saved,
            net_state: state,
        })
    }

    pub fn save_state(&self, c: &Client) {
        let w = c.world;
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            c.win,
            self.atoms._MLCDE_STATE,
            AtomEnum::CARDINAL,
            &[
                c.ws as u32,
                c.floating as u32,
                (w.w > 0) as u32,
                w.x as u32,
                w.y as u32,
                w.w as u32,
                w.h as u32,
                c.pinned as u32,
            ],
        );
        let desktop = if c.net_state.contains(&self.atoms._NET_WM_STATE_STICKY) { 0xFFFF_FFFF } else { c.ws as u32 };
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            c.win,
            self.atoms._NET_WM_DESKTOP,
            AtomEnum::CARDINAL,
            &[desktop],
        );
    }

    fn update_client_list(&self) {
        let list: Vec<u32> = self.workspaces.iter().flat_map(|w| w.clients.iter().copied()).collect();
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms._NET_CLIENT_LIST,
            AtomEnum::WINDOW,
            &list,
        );
    }

    pub fn update_desktop_props(&self) {
        let n = self.workspaces.len() as u32;
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms._NET_NUMBER_OF_DESKTOPS,
            AtomEnum::CARDINAL,
            &[n],
        );
        let cur = self.monitors.get(self.mon).map(|m| m.ws as u32).unwrap_or(0);
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms._NET_CURRENT_DESKTOP,
            AtomEnum::CARDINAL,
            &[cur],
        );
        let mut names = vec![];
        for w in &self.workspaces {
            names.extend_from_slice(w.name.as_bytes());
            names.push(0);
        }
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            self.root,
            self.atoms._NET_DESKTOP_NAMES,
            self.atoms.UTF8_STRING,
            &names,
        );
    }

    // ------------------------------------------------------------------
    // Queries

    pub fn layout_index(&self, name: &str) -> Option<usize> {
        self.layouts.iter().position(|l| l.name == name)
    }

    /// In tectonic mode there is one world, kept in workspace 0, seen by every monitor.
    pub fn cur_ws(&self) -> usize {
        if self.tectonic() {
            return 0;
        }
        self.monitors.get(self.mon).map(|m| m.ws).unwrap_or(0)
    }

    pub fn ws_monitor(&self, ws: usize) -> Option<usize> {
        if self.tectonic() {
            return (ws == 0 && !self.monitors.is_empty()).then_some(self.mon);
        }
        self.monitors.iter().position(|m| m.ws == ws)
    }

    pub fn is_visible(&self, win: Window) -> bool {
        self.clients.get(&win).is_some_and(|c| self.ws_monitor(c.ws).is_some())
    }

    pub fn monitor_at(&self, x: i32, y: i32) -> usize {
        self.monitors.iter().position(|m| m.rect.contains(x, y)).unwrap_or(self.mon)
    }

    pub fn monitor_for_rect(&self, r: &Rect) -> usize {
        let (cx, cy) = r.center();
        if let Some(i) = self.monitors.iter().position(|m| m.rect.contains(cx, cy)) {
            return i;
        }
        (0..self.monitors.len()).max_by_key(|&i| self.monitors[i].rect.intersect_area(r)).unwrap_or(self.mon)
    }

    /// Usable area of a monitor: minus bar and dock struts.
    pub fn work_area(&self, mi: usize) -> Rect {
        let m = &self.monitors[mi];
        let mut r = m.rect;
        let bh = self.bar_height();
        if self.cfg.bar.top {
            r.y += bh;
        }
        r.h -= bh;
        let (mut l, mut rt, mut t, mut b) = (0, 0, 0, 0);
        for d in self.docks.values() {
            if self.monitor_for_rect(&d.geom) != mi {
                continue;
            }
            l = l.max(d.strut[0] - m.rect.x);
            rt = rt.max(d.strut[1] - (self.screen_w - (m.rect.x + m.rect.w)));
            t = t.max(d.strut[2] - m.rect.y);
            b = b.max(d.strut[3] - (self.screen_h - (m.rect.y + m.rect.h)));
        }
        let top_used = if self.cfg.bar.top { bh } else { 0 };
        let bot_used = if self.cfg.bar.top { 0 } else { bh };
        let t = (t - top_used).max(0);
        let b = (b - bot_used).max(0);
        Rect::new(r.x + l.max(0), r.y + t, (r.w - l.max(0) - rt.max(0)).max(1), (r.h - t - b).max(1))
    }

    pub fn tiled_clients(&self, ws: usize) -> Vec<Window> {
        self.workspaces[ws]
            .clients
            .iter()
            .copied()
            .filter(|w| self.clients.get(w).is_some_and(|c| !c.floating && !c.fullscreen))
            .collect()
    }

    pub fn is_floating_layout(&self, ws: usize) -> bool {
        matches!(
            self.layouts.get(self.workspaces[ws].layout).map(|l| &l.kind),
            Some(LayoutKind::Builtin(Builtin::Float))
        )
    }

    // ------------------------------------------------------------------
    // Managing windows

    pub fn manage(&mut self, win: Window) {
        if self.clients.contains_key(&win) || self.docks.contains_key(&win) {
            return;
        }
        let Some(info) = self.read_info(win) else { return };
        let a = &self.atoms;
        if info.types.contains(&a._NET_WM_WINDOW_TYPE_DOCK) || info.types.contains(&a._NET_WM_WINDOW_TYPE_DESKTOP) {
            self.manage_dock(win, info.geom);
            return;
        }
        let transient = info.transient_for.and_then(|t| self.clients.get(&t).map(|c| c.ws));
        let mut ws = transient.unwrap_or_else(|| self.cur_ws());
        // Notifications, menus and tooltips that aren't override-redirect:
        // float them where they asked to be, and don't give them focus.
        let popup = [
            a._NET_WM_WINDOW_TYPE_NOTIFICATION,
            a._NET_WM_WINDOW_TYPE_MENU,
            a._NET_WM_WINDOW_TYPE_POPUP_MENU,
            a._NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
            a._NET_WM_WINDOW_TYPE_TOOLTIP,
            a._NET_WM_WINDOW_TYPE_COMBO,
            a._NET_WM_WINDOW_TYPE_DND,
        ]
        .iter()
        .any(|t| info.types.contains(t));
        let mut floating = info.fixed
            || popup
            || transient.is_some()
            || info.transient_for.is_some()
            || [
                a._NET_WM_WINDOW_TYPE_DIALOG,
                a._NET_WM_WINDOW_TYPE_UTILITY,
                a._NET_WM_WINDOW_TYPE_SPLASH,
                a._NET_WM_WINDOW_TYPE_TOOLBAR,
            ]
            .iter()
            .any(|t| info.types.contains(t));
        let (mut saved_world, mut pinned) = (None, false);
        if let Some(sv) = &info.saved {
            if sv.ws < self.workspaces.len() {
                ws = sv.ws;
            }
            floating = sv.floating;
            saved_world = sv.world;
            pinned = sv.pinned;
        }
        if self.tectonic() {
            ws = 0;
        } else {
            saved_world = None;
        }

        // Initial floating geometry: keep requested position if it's on a monitor, otherwise centre.
        let mi = self.ws_monitor(ws).unwrap_or(self.mon);
        let area = self.work_area(mi);
        let mut fg = info.geom;
        fg.w = fg.w.min(area.w);
        fg.h = fg.h.min(area.h);
        let on_screen = self.monitors.iter().any(|m| m.rect.contains(fg.x + fg.w / 2, fg.y + fg.h / 2));
        if !popup && ((fg.x == 0 && fg.y == 0) || !on_screen || transient.is_some()) {
            let parent = info.transient_for.and_then(|t| self.clients.get(&t)).map(|c| c.geom).unwrap_or(area);
            fg.x = parent.x + (parent.w - fg.w) / 2;
            fg.y = parent.y + (parent.h - fg.h) / 2;
        }

        let bw = self.cfg.border_width;
        let client = Client {
            win,
            ws,
            geom: info.geom,
            float_geom: fg,
            floating,
            fullscreen: false,
            urgent: false,
            hidden: false,
            pre_max: None,
            pid: self.prop32(win, self.atoms._NET_WM_PID, 1).first().copied(),
            bypass: self.prop32(win, self.atoms._NET_WM_BYPASS_COMPOSITOR, 1).first().copied().unwrap_or(0),
            managed_at: Instant::now(),
            fs_mon: mi,
            fs_at: Instant::now(),
            ping: info.protocols.contains(&self.atoms._NET_WM_PING),
            ping_sent: None,
            net_state: info.net_state.clone(),
            fixed: info.fixed,
            never_focus: info.never_focus || popup,
            can_delete: info.protocols.contains(&self.atoms.WM_DELETE_WINDOW),
            take_focus: info.protocols.contains(&self.atoms.WM_TAKE_FOCUS),
            class: info.class,
            instance: info.instance,
            title: info.title,
            transient_for: info.transient_for,
            border: bw,
            world: saved_world.unwrap_or_default(),
            slide: None,
            pinned,
            shown: None,
        };
        let _ = self.conn.change_window_attributes(
            win,
            &ChangeWindowAttributesAux::new()
                .event_mask(
                    EventMask::ENTER_WINDOW
                        | EventMask::FOCUS_CHANGE
                        | EventMask::PROPERTY_CHANGE
                        | EventMask::STRUCTURE_NOTIFY,
                )
                .border_pixel(self.cfg.colors.border_normal | 0xff00_0000),
        );
        let _ = self.conn.configure_window(win, &ConfigureWindowAux::new().border_width(bw as u32));
        // WM_STATE = NormalState
        let _ =
            self.conn.change_property32(PropMode::REPLACE, win, self.atoms.WM_STATE, self.atoms.WM_STATE, &[1, NONE]);
        self.clients.insert(win, client);
        self.workspaces[ws].clients.push(win);
        if self.tectonic() && saved_world.is_none() {
            match &info.saved {
                // coming from classic mode: workspace n becomes district n
                Some(sv) if !self.started && sv.ws < self.workspaces.len() => {
                    self.place_from_workspace(win, info.geom, sv.ws)
                }
                _ => self.place_new(win, info.geom, None),
            }
        }
        self.save_state(&self.clients[&win]);
        self.grab_buttons(win, false);
        self.update_client_list();
        if info.net_state.contains(&self.atoms._NET_WM_STATE_FULLSCREEN) {
            self.fullscreen_request(win, true, true);
        }
        if info.urgent || info.net_state.contains(&self.atoms._NET_WM_STATE_DEMANDS_ATTENTION) {
            self.set_urgent(win, true);
        }
        // Left over from before a restart: the next arrangement decides again.
        self.set_net_state(win, self.atoms._NET_WM_STATE_HIDDEN, false);
        if info.net_state.contains(&self.atoms._NET_WM_STATE_STICKY) || self.sticky_desktop(win) {
            self.set_sticky(win, true);
        }
        let allowed = [
            self.atoms._NET_WM_ACTION_MOVE,
            self.atoms._NET_WM_ACTION_RESIZE,
            self.atoms._NET_WM_ACTION_FULLSCREEN,
            self.atoms._NET_WM_ACTION_CLOSE,
            self.atoms._NET_WM_ACTION_CHANGE_DESKTOP,
            self.atoms._NET_WM_ACTION_ABOVE,
            self.atoms._NET_WM_ACTION_BELOW,
            self.atoms._NET_WM_ACTION_MAXIMIZE_HORZ,
            self.atoms._NET_WM_ACTION_MAXIMIZE_VERT,
            self.atoms._NET_WM_ACTION_STICK,
        ];
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            win,
            self.atoms._NET_WM_ALLOWED_ACTIONS,
            AtomEnum::ATOM,
            &allowed,
        );
        self.set_frame_extents(win, bw as u32);
        self.pending_map.push(win);
        if !popup {
            self.pending_focus = Some(win);
        }
        self.dirty_layout = true;
        self.dirty_bar = true;
        self.emit("manage", vec![Arg::Client(win)]);
    }

    fn manage_dock(&mut self, win: Window, geom: Rect) {
        let s = self.prop32(win, self.atoms._NET_WM_STRUT_PARTIAL, 12);
        let s = if s.len() >= 4 { s } else { self.prop32(win, self.atoms._NET_WM_STRUT, 4) };
        let strut = if s.len() >= 4 { [s[0] as i32, s[1] as i32, s[2] as i32, s[3] as i32] } else { [0; 4] };
        let _ = self.conn.change_window_attributes(
            win,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        );
        let _ = self.conn.map_window(win);
        self.docks.insert(win, Dock { geom, strut });
        self.dirty_layout = true;
    }

    /// ICCCM 4.1.4 / EWMH: a withdrawn window gets WM_STATE = WithdrawnState,
    /// and loses the properties the WM maintains, so clients, pagers and a
    /// WM started later can tell it was withdrawn rather than hidden.
    fn withdraw(&self, win: Window) {
        let _ =
            self.conn.change_property32(PropMode::REPLACE, win, self.atoms.WM_STATE, self.atoms.WM_STATE, &[0, NONE]);
        // (_MLCDE_STATE stays: a window that is shown again goes back where it was.)
        for a in [self.atoms._NET_WM_STATE, self.atoms._NET_WM_DESKTOP] {
            let _ = self.conn.delete_property(win, a);
        }
    }

    pub fn unmanage(&mut self, win: Window) {
        if self.docks.remove(&win).is_some() {
            self.dirty_layout = true;
            return;
        }
        let Some(c) = self.clients.remove(&win) else { return };
        self.zoom_forget(win);
        let ws = &mut self.workspaces[c.ws];
        ws.clients.retain(|&w| w != win);
        ws.history.retain(|&w| w != win);
        if let Some(d) = &self.drag
            && d.win == win
        {
            self.drag = None;
            let _ = self.conn.ungrab_pointer(CURRENT_TIME);
        }
        if self.pending_focus == Some(win) {
            self.pending_focus = None;
        }
        self.pending_map.retain(|&w| w != win);
        self.update_client_list();
        if self.focused == Some(win) {
            self.focused = None;
            if let Some(mi) = self.ws_monitor(c.ws) {
                self.mon = mi;
            }
            self.focus(None);
        }
        self.dirty_layout = true;
        self.dirty_bar = true;
        self.emit("unmanage", vec![Arg::Int(win as i64), Arg::Str(c.class)]);
    }

    pub fn grab_buttons(&self, win: Window, focused: bool) {
        let _ = self.conn.ungrab_button(ButtonIndex::ANY, win, ModMask::ANY);
        // Tectonic mode also watches clicks on the focused window: clicking a
        // half-visible window glides it into view (the click is replayed to it).
        if (!focused || self.tectonic()) && self.cfg.click_to_focus {
            let _ = self.conn.grab_button(
                false,
                win,
                EventMask::BUTTON_PRESS,
                GrabMode::SYNC,
                GrabMode::ASYNC,
                NONE,
                NONE,
                ButtonIndex::ANY,
                ModMask::ANY,
            );
        }
        for b in self.buttons.iter().filter(|b| !b.on_root) {
            for extra in [0, keys::LOCK, self.numlock, self.numlock | keys::LOCK] {
                let _ = self.conn.grab_button(
                    false,
                    win,
                    EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    NONE,
                    NONE,
                    ButtonIndex::from(b.button),
                    keys::modmask(b.mods | extra),
                );
            }
        }
    }

    pub fn refresh_keymap(&mut self) {
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        if let Ok(Ok(r)) = self.conn.get_keyboard_mapping(min, max - min + 1).map(|c| c.reply()) {
            self.keymap = Keymap { min_keycode: min, per: r.keysyms_per_keycode as usize, syms: r.keysyms };
        }
        self.numlock = 0;
        let numcodes = self.keymap.keycodes_for(keys::XK_NUM_LOCK);
        if let Ok(Ok(mm)) = self.conn.get_modifier_mapping().map(|c| c.reply()) {
            let per = mm.keycodes_per_modifier() as usize;
            for (i, chunk) in mm.keycodes.chunks(per.max(1)).enumerate() {
                if chunk.iter().any(|k| numcodes.contains(k)) {
                    self.numlock = 1 << i;
                }
            }
        }
        self.dirty_grabs = true;
    }

    pub fn regrab(&mut self) {
        self.dirty_grabs = false;
        let _ = self.conn.ungrab_key(0, self.root, ModMask::ANY);
        let extras = [0, keys::LOCK, self.numlock, self.numlock | keys::LOCK];
        for k in &self.keys {
            for code in self.keymap.keycodes_for(k.sym) {
                for extra in extras {
                    let _ = self.conn.grab_key(
                        true,
                        self.root,
                        keys::modmask(k.mods | extra),
                        code,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                    );
                }
            }
        }
        let _ = self.conn.ungrab_button(ButtonIndex::ANY, self.root, ModMask::ANY);
        for b in self.buttons.iter().filter(|b| b.on_root) {
            for extra in extras {
                let _ = self.conn.grab_button(
                    false,
                    self.root,
                    EventMask::BUTTON_PRESS,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    NONE,
                    NONE,
                    ButtonIndex::from(b.button),
                    keys::modmask(b.mods | extra),
                );
            }
        }
        let wins: Vec<Window> = self.clients.keys().copied().collect();
        for w in wins {
            self.grab_buttons(w, self.focused == Some(w));
        }
    }

    // ------------------------------------------------------------------
    // Focus

    pub fn focus(&mut self, win: Option<Window>) {
        let win = win.filter(|w| self.is_visible(*w)).or_else(|| {
            if self.tectonic() {
                return self.world_fallback_focus();
            }
            let ws = self.cur_ws();
            self.workspaces.get(ws).and_then(|w| w.history.last().or(w.clients.first()).copied())
        });
        self.set_focus(win);
    }

    /// Focuses exactly `win`; None: no window.
    fn set_focus(&mut self, win: Option<Window>) {
        if win != self.focused && !self.focus_by_pointer && self.cfg.focus_follows_mouse {
            // where the pointer is now, so a crossing without movement doesn't undo this
            self.enter_at =
                self.conn.query_pointer(self.root).ok().and_then(|c| c.reply().ok()).map(|p| (p.root_x, p.root_y));
        }
        if let Some(old) = self.focused.filter(|o| Some(*o) != win)
            && let Some(c) = self.clients.get(&old)
        {
            let col = if c.urgent { self.cfg.colors.border_urgent } else { self.cfg.colors.border_normal };
            let _ = self
                .conn
                .change_window_attributes(old, &ChangeWindowAttributesAux::new().border_pixel(col | 0xff00_0000));
            self.grab_buttons(old, false);
        }
        let changed = self.focused != win;
        self.focused = win;
        if changed && self.clients.values().any(|c| c.fullscreen) {
            self.dirty_layout = true; // which fullscreen window is in front may change
        }
        match win {
            Some(w) => {
                self.set_urgent(w, false);
                let Some(c) = self.clients.get(&w) else { return };
                let (ws, never, take) = (c.ws, c.never_focus, c.take_focus);
                if self.tectonic() {
                    if let Some(mi) = self.world_monitor(w) {
                        self.mon = mi;
                    }
                } else if let Some(mi) = self.ws_monitor(ws) {
                    self.mon = mi;
                }
                let h = &mut self.workspaces[ws].history;
                h.retain(|&x| x != w);
                h.push(w);
                let _ = self.conn.change_window_attributes(
                    w,
                    &ChangeWindowAttributesAux::new().border_pixel(self.cfg.colors.border_focus | 0xff00_0000),
                );
                self.grab_buttons(w, true);
                if !never {
                    let _ = self.conn.set_input_focus(InputFocus::POINTER_ROOT, w, CURRENT_TIME);
                }
                if take {
                    self.send_protocol(w, self.atoms.WM_TAKE_FOCUS);
                }
                let _ = self.conn.change_property32(
                    PropMode::REPLACE,
                    self.root,
                    self.atoms._NET_ACTIVE_WINDOW,
                    AtomEnum::WINDOW,
                    &[w],
                );
                if self.clients.get(&w).is_some_and(|c| c.floating) {
                    let _ = self.conn.configure_window(w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
                }
            }
            None => {
                let _ = self.conn.set_input_focus(InputFocus::POINTER_ROOT, self.root, CURRENT_TIME);
                let _ = self.conn.delete_property(self.root, self.atoms._NET_ACTIVE_WINDOW);
            }
        }
        self.dirty_bar = true;
        self.update_desktop_props();
        if changed {
            self.telemetry.focus(win);
            self.emit("focus", vec![win.map(Arg::Client).unwrap_or(Arg::Nil)]);
        }
    }

    fn send_protocol(&self, win: Window, proto: Atom) {
        let ev = ClientMessageEvent::new(32, win, self.atoms.WM_PROTOCOLS, [proto, CURRENT_TIME, 0, 0, 0]);
        let _ = self.conn.send_event(false, win, EventMask::NO_EVENT, ev);
    }

    /// Asks the window to close. A client that supports `_NET_WM_PING` is
    /// pinged too: if it hasn't answered a ping within PING_TIMEOUT when
    /// asked again, it is hung and gets killed.
    pub fn close(&mut self, win: Window) {
        let Some(c) = self.clients.get(&win) else { return };
        if !c.can_delete {
            let _ = self.conn.kill_client(win);
            return;
        }
        if c.ping_sent.is_some_and(|t| t.elapsed() > PING_TIMEOUT) {
            crate::log::warn!("wm", "{:#x} ({}) doesn't answer pings: killing it", win, c.class);
            self.kill(win);
            return;
        }
        self.send_protocol(win, self.atoms.WM_DELETE_WINDOW);
        if c.ping && c.ping_sent.is_none() {
            let ev = ClientMessageEvent::new(
                32,
                win,
                self.atoms.WM_PROTOCOLS,
                [self.atoms._NET_WM_PING, CURRENT_TIME, win, 0, 0],
            );
            let _ = self.conn.send_event(false, win, EventMask::NO_EVENT, ev);
            if let Some(c) = self.clients.get_mut(&win) {
                c.ping_sent = Some(Instant::now());
            }
        }
    }

    /// Whether the client answered its last ping (or was never pinged).
    pub fn responding(&self, win: Window) -> bool {
        self.clients.get(&win).is_none_or(|c| c.ping_sent.is_none_or(|t| t.elapsed() <= PING_TIMEOUT))
    }

    pub fn kill(&mut self, win: Window) {
        let _ = self.conn.kill_client(win);
    }

    /// Cycles focus through the current workspace's clients.
    pub fn focus_step(&mut self, delta: i32) {
        let ws = self.cur_ws();
        let list = &self.workspaces[ws].clients;
        if list.is_empty() {
            return;
        }
        let i = self.focused.and_then(|f| list.iter().position(|&w| w == f)).unwrap_or(0) as i32;
        let n = list.len() as i32;
        let w = list[(i + delta).rem_euclid(n) as usize];
        self.focus_and_reveal(w);
        self.dirty_layout = true; // monocle needs restacking
    }

    pub fn swap_step(&mut self, delta: i32) {
        let Some(f) = self.focused else { return };
        let Some(ws) = self.clients.get(&f).map(|c| c.ws) else { return };
        let list = &mut self.workspaces[ws].clients;
        let Some(i) = list.iter().position(|&w| w == f) else { return };
        let n = list.len() as i32;
        let j = (i as i32 + delta).rem_euclid(n) as usize;
        list.swap(i, j);
        self.dirty_layout = true;
        self.telemetry.tax("swap");
    }

    /// Swaps the focused client with the master, or the master with the next one.
    pub fn zoom(&mut self) {
        let Some(f) = self.focused else { return };
        let Some(ws) = self.clients.get(&f).map(|c| c.ws) else { return };
        let tiled = self.tiled_clients(ws);
        let Some(&master) = tiled.first() else { return };
        let target = if master == f { tiled.get(1).copied() } else { Some(f) };
        let Some(t) = target else { return };
        let list = &mut self.workspaces[ws].clients;
        let Some(ti) = list.iter().position(|&w| w == t) else { return };
        list.remove(ti);
        list.insert(0, t);
        self.telemetry.tax("swap");
        self.focus(Some(t));
        self.dirty_layout = true;
    }

    pub fn focus_monitor(&mut self, delta: i32) {
        let n = self.monitors.len() as i32;
        if n <= 1 {
            return;
        }
        self.mon = (self.mon as i32 + delta).rem_euclid(n) as usize;
        if self.tectonic() {
            // stay there even if it is empty, rather than go back to a window elsewhere
            self.set_focus(self.last_focused_on(self.mon));
        } else {
            self.focus(None);
        }
        self.dirty_bar = true;
        let (cx, cy) = self.monitors[self.mon].rect.center();
        let _ = self.conn.warp_pointer(NONE, self.root, 0, 0, 0, 0, cx as i16, cy as i16);
    }

    fn focused_none_on_monitor(&mut self) {
        self.focus(None);
    }

    // ------------------------------------------------------------------
    // Workspaces

    pub fn view(&mut self, ws: usize) {
        if ws >= self.workspaces.len() || self.monitors.is_empty() || self.tectonic() {
            return;
        }
        let cur = self.mon;
        if self.monitors[cur].ws == ws {
            return;
        }
        let old = self.monitors[cur].ws;
        if let Some(other) = self.ws_monitor(ws) {
            // xmonad-style: swap with the monitor currently showing it
            self.monitors[other].ws = old;
        }
        self.monitors[cur].prev_ws = old;
        self.monitors[cur].ws = ws;
        // Sticky windows come along to the newly shown workspace.
        let sticky: Vec<Window> = self.workspaces[old].clients.iter().copied().filter(|&w| self.is_sticky(w)).collect();
        for w in sticky {
            self.move_to_ws(w, ws);
        }
        self.telemetry.tax("workspace_switch");
        self.dirty_layout = true;
        self.dirty_bar = true;
        self.focus(None);
        self.update_desktop_props();
        self.emit("workspace", vec![Arg::Int(ws as i64 + 1)]);
    }

    pub fn move_to_ws(&mut self, win: Window, ws: usize) {
        if ws >= self.workspaces.len() || self.tectonic() {
            return;
        }
        let Some(c) = self.clients.get_mut(&win) else { return };
        if c.ws == ws {
            return;
        }
        let old = c.ws;
        c.ws = ws;
        c.fs_at = Instant::now();
        let w = &mut self.workspaces[old];
        w.clients.retain(|&x| x != win);
        w.history.retain(|&x| x != win);
        self.workspaces[ws].clients.push(win);
        self.workspaces[ws].history.insert(0, win);
        if let Some(c) = self.clients.get(&win) {
            self.save_state(c);
        }
        if self.focused == Some(win) {
            self.focused = None;
            self.focus(None);
        }
        self.dirty_layout = true;
        self.dirty_bar = true;
    }

    pub fn set_layout(&mut self, idx: usize) {
        let ws = self.cur_ws();
        if idx < self.layouts.len() {
            self.workspaces[ws].layout = idx;
            self.telemetry.tax("layout");
            self.dirty_layout = true;
            self.dirty_bar = true;
            self.emit("layout", vec![Arg::Str(self.layouts[idx].name.clone())]);
        }
    }

    pub fn set_floating(&mut self, win: Window, floating: bool) {
        let Some(c) = self.clients.get_mut(&win) else { return };
        if c.floating == floating {
            return;
        }
        c.floating = floating;
        if floating {
            // keep it where it is but a bit smaller so it is visibly floating
            if c.float_geom.w <= 1 {
                c.float_geom = c.geom;
            }
        }
        self.save_state(&self.clients[&win]);
        self.dirty_layout = true;
        if !floating && self.tectonic() {
            // it became a solid plate again: make room for it
            self.settle(&[win]);
        }
    }

    pub fn set_fullscreen(&mut self, win: Window, fs: bool) {
        if self.clients.get(&win).is_none_or(|c| c.fullscreen == fs) {
            return;
        }
        let mi = self.win_monitor(win).unwrap_or(self.mon);
        let Some(c) = self.clients.get_mut(&win) else { return };
        c.fs_mon = mi;
        c.fs_at = Instant::now();
        c.fullscreen = fs;
        self.set_net_state(win, self.atoms._NET_WM_STATE_FULLSCREEN, fs);
        self.dirty_layout = true;
    }

    /// Adds or removes one `_NET_WM_STATE` atom and writes the whole set back.
    pub fn set_net_state(&mut self, win: Window, atom: Atom, on: bool) {
        let Some(c) = self.clients.get_mut(&win) else { return };
        let has = c.net_state.contains(&atom);
        if has == on {
            return;
        }
        if on {
            c.net_state.push(atom);
        } else {
            c.net_state.retain(|&a| a != atom);
        }
        let _ =
            self.conn.change_property32(PropMode::REPLACE, win, self.atoms._NET_WM_STATE, AtomEnum::ATOM, &c.net_state);
    }

    /// `_NET_FRAME_EXTENTS`: mlcde draws no decorations, only the X border.
    fn set_frame_extents(&self, win: Window, bw: u32) {
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            win,
            self.atoms._NET_FRAME_EXTENTS,
            AtomEnum::CARDINAL,
            &[bw, bw, bw, bw],
        );
    }

    /// The client asked for `_NET_WM_DESKTOP = 0xFFFFFFFF` (all desktops).
    fn sticky_desktop(&self, win: Window) -> bool {
        self.prop32(win, self.atoms._NET_WM_DESKTOP, 1).first() == Some(&0xFFFF_FFFF)
    }

    /// Sticky windows show on every workspace (classic: they follow their
    /// monitor's workspace; tectonic: they are pinned to the screen).
    pub fn set_sticky(&mut self, win: Window, on: bool) {
        if !self.clients.contains_key(&win) {
            return;
        }
        self.set_net_state(win, self.atoms._NET_WM_STATE_STICKY, on);
        if self.tectonic() {
            self.set_pinned(win, on);
        }
        if let Some(c) = self.clients.get(&win) {
            self.save_state(c);
        }
        self.dirty_layout = true;
    }

    pub fn is_sticky(&self, win: Window) -> bool {
        self.clients.get(&win).is_some_and(|c| c.net_state.contains(&self.atoms._NET_WM_STATE_STICKY))
    }

    /// `_NET_WM_STATE_MAXIMIZED_VERT/HORZ`: a floating window fills its
    /// monitor's work area in that direction; a tiled one keeps its tile.
    fn set_maximized(&mut self, win: Window, atom: Atom, on: bool) {
        self.set_net_state(win, atom, on);
        let vert = atom == self.atoms._NET_WM_STATE_MAXIMIZED_VERT;
        let Some(c) = self.clients.get(&win) else { return };
        let other =
            if vert { self.atoms._NET_WM_STATE_MAXIMIZED_HORZ } else { self.atoms._NET_WM_STATE_MAXIMIZED_VERT };
        let other_on = c.net_state.contains(&other);
        let area = self.work_area(self.monitor_for_rect(&c.float_geom));
        let bw2 = 2 * self.cfg.border_width as i32;
        let Some(c) = self.clients.get_mut(&win) else { return };
        if on {
            let base = *c.pre_max.get_or_insert(c.float_geom);
            let g = &mut c.float_geom;
            if vert {
                (g.y, g.h) = (area.y, area.h - bw2);
                if !other_on {
                    (g.x, g.w) = (base.x, base.w);
                }
            } else {
                (g.x, g.w) = (area.x, area.w - bw2);
                if !other_on {
                    (g.y, g.h) = (base.y, base.h);
                }
            }
        } else if let Some(base) = c.pre_max {
            let g = &mut c.float_geom;
            if vert {
                (g.y, g.h) = (base.y, base.h);
            } else {
                (g.x, g.w) = (base.x, base.w);
            }
            if !other_on {
                c.pre_max = None;
            }
        }
        self.dirty_layout = true;
    }

    /// Writes `_NET_WORKAREA` (the first monitor's work area, for every
    /// desktop), `_NET_DESKTOP_GEOMETRY` and `_NET_DESKTOP_VIEWPORT` when they change.
    pub fn update_workarea(&mut self) {
        if self.monitors.is_empty() {
            return;
        }
        let a = self.work_area(0);
        let n = self.workspaces.len().max(1);
        let key =
            vec![a.x as u32, a.y as u32, a.w as u32, a.h as u32, n as u32, self.screen_w as u32, self.screen_h as u32];
        if key == self.last_workarea {
            return;
        }
        let area: Vec<u32> = (0..n).flat_map(|_| key[..4].iter().copied()).collect();
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms._NET_WORKAREA,
            AtomEnum::CARDINAL,
            &area,
        );
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms._NET_DESKTOP_GEOMETRY,
            AtomEnum::CARDINAL,
            &[self.screen_w as u32, self.screen_h as u32],
        );
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms._NET_DESKTOP_VIEWPORT,
            AtomEnum::CARDINAL,
            &vec![0; 2 * n],
        );
        self.last_workarea = key;
    }

    /// The one place urgency changes, whether it comes from WM_HINTS or
    /// `_NET_WM_STATE_DEMANDS_ATTENTION`: border colour, bar, the
    /// `urgent` hook, and the state property. The focused window is never urgent.
    pub fn set_urgent(&mut self, win: Window, urgent: bool) {
        let urgent = urgent && self.focused != Some(win);
        let Some(c) = self.clients.get_mut(&win) else { return };
        let changed = c.urgent != urgent;
        c.urgent = urgent;
        self.set_net_state(win, self.atoms._NET_WM_STATE_DEMANDS_ATTENTION, urgent);
        if !changed {
            return;
        }
        if self.focused != Some(win) {
            let col = if urgent { self.cfg.colors.border_urgent } else { self.cfg.colors.border_normal };
            let _ = self
                .conn
                .change_window_attributes(win, &ChangeWindowAttributesAux::new().border_pixel(col | 0xff00_0000));
        }
        self.dirty_bar = true;
        if urgent {
            self.emit("urgent", vec![Arg::Client(win)]);
        }
    }

    // ------------------------------------------------------------------
    // Geometry

    pub fn configure(&mut self, win: Window, r: Rect, bw: u16) {
        let Some(c) = self.clients.get_mut(&win) else { return };
        // ConfigureWindow positions are INT16 on the wire: anything beyond would wrap around
        // and teleport the window on-screen. This far out is off-screen on any real monitor.
        let (x, y) = (r.x.clamp(-OFFSCREEN, OFFSCREEN), r.y.clamp(-OFFSCREEN, OFFSCREEN));
        let inner = Rect::new(x, y, (r.w - 2 * bw as i32).max(1), (r.h - 2 * bw as i32).max(1));
        if c.geom == inner && c.border == bw {
            return;
        }
        let border_changed = c.border != bw;
        c.geom = inner;
        c.border = bw;
        if border_changed {
            self.set_frame_extents(win, bw as u32);
        }
        let aux = ConfigureWindowAux::new()
            .x(inner.x)
            .y(inner.y)
            .width(inner.w as u32)
            .height(inner.h as u32)
            .border_width(bw as u32);
        let _ = self.conn.configure_window(win, &aux);
    }

    fn send_configure_notify(&self, c: &Client) {
        let ev = ConfigureNotifyEvent {
            response_type: CONFIGURE_NOTIFY_EVENT,
            sequence: 0,
            event: c.win,
            window: c.win,
            above_sibling: NONE,
            x: c.geom.x as i16,
            y: c.geom.y as i16,
            width: c.geom.w as u16,
            height: c.geom.h as u16,
            border_width: c.border,
            override_redirect: false,
        };
        let _ = self.conn.send_event(false, c.win, EventMask::STRUCTURE_NOTIFY, ev);
    }

    /// Applies computed tiling rects for a monitor plus positions floating,
    /// fullscreen and hidden clients, and restacks.
    pub fn apply_arrangement(&mut self, rects_per_monitor: Vec<Arrangement>) {
        let bw = self.cfg.border_width;
        let mut stack: Vec<Window> = vec![];
        let mut floats: Vec<Window> = vec![];
        let mut fulls: Vec<Window> = vec![];
        for (mi, area, wins, rects) in rects_per_monitor {
            let ws = self.monitors[mi].ws;
            let single = wins.len() == 1;
            let gap_in = if self.cfg.smart_gaps && single { 0 } else { self.cfg.gap_inner };
            let gap_out = if self.cfg.smart_gaps && single { 0 } else { self.cfg.gap_outer };
            let area = area.inset(gap_out);
            let rects_none = rects.is_none();
            if let Some(rects) = rects {
                let monocle = rects.len() > 1 && rects.windows(2).all(|p| p[0] == p[1]);
                for (i, &w) in wins.iter().enumerate() {
                    let r = rects.get(i).copied().unwrap_or(area);
                    let r = crate::layout::apply_inner_gap(r, area, gap_in);
                    let b = if self.cfg.smart_borders && (single || monocle) { 0 } else { bw };
                    self.configure(w, r, b);
                    stack.push(w);
                }
                if monocle {
                    // focused client on top
                    if let Some(f) = self.focused.filter(|f| wins.contains(f)) {
                        stack.retain(|&w| w != f);
                        stack.push(f);
                    }
                }
            }
            let mut local_floats: Vec<Window> = if rects_none { wins.clone() } else { vec![] };
            let mut local_fulls: Vec<Window> = vec![];
            for &w in self.workspaces[ws].clients.iter().filter(|w| !wins.contains(w)) {
                let Some(c) = self.clients.get(&w) else { continue };
                if c.fullscreen {
                    local_fulls.push(w);
                } else {
                    local_floats.push(w);
                }
            }
            let mrect = self.monitors[mi].rect;
            for &w in &local_fulls {
                self.configure(w, mrect, 0);
            }
            for &w in &local_floats {
                let Some(fg) = self.clients.get(&w).map(|c| c.float_geom) else { continue };
                let fg = Rect::new(fg.x, fg.y, fg.w + 2 * bw as i32, fg.h + 2 * bw as i32);
                self.configure(w, fg, bw);
            }
            floats.extend(local_floats);
            fulls.extend(local_fulls);
        }
        // Hide clients on invisible workspaces by moving them off-screen.
        let hidden: Vec<Window> =
            self.clients.values().filter(|c| self.ws_monitor(c.ws).is_none()).map(|c| c.win).collect();
        for w in hidden {
            let Some(c) = self.clients.get_mut(&w) else { continue };
            c.geom.x = -(c.geom.w + 2 * c.border as i32) - 64;
            let _ = self.conn.configure_window(w, &ConfigureWindowAux::new().x(c.geom.x));
        }

        // Remember where visible windows are, for the zoom view's exposé.
        let visible: Vec<(Window, usize)> =
            self.clients.values().filter_map(|c| self.ws_monitor(c.ws).map(|m| (c.win, m))).collect();
        for (w, m) in visible {
            let mr = self.monitors[m].rect;
            let Some(c) = self.clients.get_mut(&w) else { continue };
            let b = 2 * c.border as i32;
            if !c.fullscreen {
                c.shown = Some(Rect::new(c.geom.x - mr.x, c.geom.y - mr.y, c.geom.w + b, c.geom.h + b));
            }
        }

        // Stacking: tiled < bars < floating (focused last) < fullscreen < popups < zoom view < menu
        // (see fullscreen.rs for which fullscreen windows are in front)
        if let Some(f) = self.focused
            && floats.contains(&f)
        {
            floats.retain(|&w| w != f);
            floats.push(f);
        }
        let bars: Vec<Window> = self.monitors.iter().map(|m| m.bar).filter(|&b| b != NONE).collect();
        let menu = self
            .notify_windows()
            .into_iter()
            .chain(self.zoom.as_ref().map(|z| z.win))
            .chain(self.menu.as_ref().map(|m| m.win))
            .chain(self.picker.as_ref().map(|p| p.win));
        let (back, top) = self.stack_fullscreen(fulls, &mut floats);
        let order: Vec<Window> = back.into_iter().chain(stack).chain(bars).chain(floats).chain(top).collect();
        for w in self.apply_above_below(order).into_iter().chain(menu) {
            let _ = self.conn.configure_window(w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        }
        self.update_hidden();
        self.update_workarea();
    }

    /// Marks windows that are out of sight as hidden (and the others as not):
    /// classic, those on workspaces no monitor shows; tectonic, those that are
    /// off every monitor by more than HIDE_MARGIN once the camera has landed.
    pub fn update_hidden(&mut self) {
        if self.animating() {
            return;
        }
        let tectonic = self.tectonic();
        let changes: Vec<(Window, bool)> = self
            .clients
            .values()
            .filter_map(|c| {
                let hidden = if tectonic {
                    let r = self.world_screen_rect(c);
                    let r =
                        Rect::new(r.x - HIDE_MARGIN, r.y - HIDE_MARGIN, r.w + 2 * HIDE_MARGIN, r.h + 2 * HIDE_MARGIN);
                    !c.fullscreen && !c.pinned && !self.monitors.iter().any(|m| m.rect.intersect_area(&r) > 0)
                } else {
                    self.ws_monitor(c.ws).is_none()
                };
                (hidden != c.hidden).then_some((c.win, hidden))
            })
            .collect();
        for (w, hidden) in changes {
            self.set_hidden(w, hidden);
        }
    }

    fn set_hidden(&mut self, win: Window, hidden: bool) {
        let Some(c) = self.clients.get_mut(&win) else { return };
        c.hidden = hidden;
        self.set_net_state(win, self.atoms._NET_WM_STATE_HIDDEN, hidden);
        // WM_STATE: 1 = Normal, 3 = Iconic
        let state = if hidden { 3 } else { 1 };
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            win,
            self.atoms.WM_STATE,
            self.atoms.WM_STATE,
            &[state, NONE],
        );
    }

    /// Moves `_NET_WM_STATE_BELOW` windows to the bottom of a bottom-to-top
    /// stacking order and `_NET_WM_STATE_ABOVE` ones to the top.
    pub fn apply_above_below(&self, order: Vec<Window>) -> Vec<Window> {
        let has = |w: &Window, a: Atom| self.clients.get(w).is_some_and(|c| c.net_state.contains(&a));
        let (above, below) = (self.atoms._NET_WM_STATE_ABOVE, self.atoms._NET_WM_STATE_BELOW);
        let (low, rest): (Vec<Window>, Vec<Window>) = order.into_iter().partition(|w| has(w, below));
        let (high, mid): (Vec<Window>, Vec<Window>) = rest.into_iter().partition(|w| has(w, above));
        low.into_iter().chain(mid).chain(high).collect()
    }

    pub fn map_pending(&mut self) {
        for w in std::mem::take(&mut self.pending_map) {
            let _ = self.conn.map_window(w);
        }
        if let Some(w) = self.pending_focus.take()
            && self.is_visible(w)
        {
            if self.may_focus_new(w) {
                self.focus(Some(w));
            } else {
                self.set_urgent(w, true);
            }
        }
    }

    // ------------------------------------------------------------------
    // Timers

    pub fn add_timer(&mut self, delay: f64, repeat: bool, action: TimerAction) -> u64 {
        let id = self.next_timer;
        self.next_timer += 1;
        let d = Duration::from_secs_f64(delay.max(0.0));
        self.timers.push(Timer {
            id,
            next: Instant::now() + d,
            interval: repeat.then_some(d.max(Duration::from_millis(10))),
            action,
        });
        id
    }

    pub fn next_timeout(&self) -> Option<Duration> {
        if self.animating() {
            return Some(Duration::from_millis(8));
        }
        let t = self
            .timers
            .iter()
            .map(|t| t.next)
            .chain(self.zoom_deadline())
            .chain(self.picker_grab_deadline())
            .chain(self.error.as_ref().map(|(_, at)| *at + Duration::from_secs(8)))
            .chain(self.notice.as_ref().map(|(_, at)| *at + NOTICE_TIME))
            .chain(self.procs.next_timeout().map(|d| Instant::now() + d))
            .chain(self.notify_deadline())
            .chain(self.winshot_deadline())
            .chain(self.shot_delay_deadline())
            .chain(self.comp_deadline())
            .min()?;
        Some(t.saturating_duration_since(Instant::now()))
    }

    /// Queues the callbacks of `de.spawn_read` commands that finished.
    pub fn procs_poll(&mut self) {
        if self.procs.is_empty() {
            return;
        }
        for (f, out, status) in self.procs.poll() {
            self.signals.push_back(Signal::Call(f, vec![Arg::Str(out), Arg::Int(status)]));
        }
    }

    pub fn fire_timers(&mut self) {
        self.tick_animation();
        self.notify_expire();
        self.winshot_tick();
        self.shot_countdown();
        self.picker_retry_grab();
        let now = Instant::now();
        let mut i = 0;
        while i < self.timers.len() {
            if self.timers[i].next <= now {
                let sig = match &self.timers[i].action {
                    TimerAction::Call(f) => Signal::Call(f.clone(), vec![]),
                    TimerAction::Widget(n) => Signal::WidgetUpdate(n.clone()),
                };
                self.signals.push_back(sig);
                if let Some(iv) = self.timers[i].interval {
                    // game mode: bar widgets update less often (#41)
                    let slow = matches!(self.timers[i].action, TimerAction::Widget(_)) && self.game.active.is_some();
                    self.timers[i].next = now + if slow { iv * crate::gamemode::SLOWDOWN } else { iv };
                    i += 1;
                } else {
                    self.timers.remove(i);
                }
            } else {
                i += 1;
            }
        }
        if self.error.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(8)) {
            self.error = None;
            self.dirty_bar = true;
        }
        if self.notice.as_ref().is_some_and(|(_, at)| at.elapsed() >= NOTICE_TIME) {
            self.notice = None;
            self.dirty_bar = true;
        }
        if !self.clip.is_idle() {
            self.clip_expire();
        }
        if let Some(e) = self.telemetry.take_error() {
            self.report_error(e);
        }
    }

    // ------------------------------------------------------------------
    // Events

    pub fn handle_event(&mut self, ev: Event) {
        if self.tray_event(&ev) {
            return;
        }
        match ev {
            Event::MapRequest(e) => {
                if let Ok(Ok(a)) = self.conn.get_window_attributes(e.window).map(|c| c.reply())
                    && !a.override_redirect
                {
                    self.manage(e.window);
                }
            }
            Event::ConfigureRequest(e) => self.on_configure_request(e),
            // mlcde never unmaps clients itself (hidden windows are parked
            // offscreen, see apply_arrangement / #8), so every UnmapNotify
            // means the client withdrew the window. If that ever changes,
            // count the unmaps we cause and skip them here.
            Event::UnmapNotify(e) => {
                if self.clients.contains_key(&e.window) {
                    self.withdraw(e.window);
                }
                self.unmanage(e.window)
            }
            Event::DestroyNotify(e) => self.unmanage(e.window),
            Event::EnterNotify(e) => {
                // A window mapped or unmapped under a pointer that didn't move
                // (the compositor's overlay coming and going, a layout change)
                // also sends EnterNotify. If focus moved some other way (keys,
                // Lua) since the pointer was last seen here, such a crossing
                // must not take it back: starting the compositor refocused
                // whatever was under the pointer (seen with #40).
                let at = (e.root_x, e.root_y);
                let moved = self.enter_at.replace(at) != Some(at);
                // While the camera or plates glide, the pointer "crosses" windows without
                // the user moving it: those crossings must not steal focus.
                if self.drag.is_some()
                    || self.menu.is_some()
                    || self.zoom.is_some()
                    || !self.cfg.focus_follows_mouse
                    || self.animating()
                    || !moved
                {
                    return;
                }
                if e.mode != NotifyMode::NORMAL || e.detail == NotifyDetail::INFERIOR {
                    return;
                }
                if self.clients.contains_key(&e.event) && self.focused != Some(e.event) {
                    self.focus_by_pointer = true;
                    self.focus(Some(e.event));
                    self.focus_by_pointer = false;
                } else if e.event == self.root {
                    let mi = self.monitor_at(e.root_x as i32, e.root_y as i32);
                    if mi != self.mon {
                        self.mon = mi;
                        self.focused_none_on_monitor();
                    }
                }
            }
            Event::MotionNotify(e) => {
                if self.menu.as_ref().is_some_and(|m| m.win == e.event) {
                    self.menu_motion(e.event_x as i32, e.event_y as i32);
                } else if self.picker.as_ref().is_some_and(|p| p.win == e.event) {
                    self.picker_motion(e.root_x as i32, e.root_y as i32);
                } else if self.zoom.as_ref().is_some_and(|z| z.win == e.event) {
                    self.zoom_motion(e.event_x as i32, e.event_y as i32);
                } else if self.drag.is_some() {
                    self.on_drag_motion(e.root_x as i32, e.root_y as i32);
                } else if e.event == self.root && self.menu.is_none() {
                    let mi = self.monitor_at(e.root_x as i32, e.root_y as i32);
                    if mi != self.mon {
                        self.mon = mi;
                        self.focused_none_on_monitor();
                    }
                }
            }
            Event::ButtonPress(e) => self.on_button_press(e),
            Event::ButtonRelease(e) => {
                if self.picker.as_ref().is_some_and(|p| p.win == e.event) {
                    self.picker_release(e.root_x as i32, e.root_y as i32, e.detail);
                    return;
                }
                if self.zoom.as_ref().is_some_and(|z| z.win == e.event) {
                    self.zoom_release(e.event_x as i32, e.event_y as i32, e.detail);
                    return;
                }
                if let Some(d) = self.drag.take() {
                    let _ = self.conn.ungrab_pointer(CURRENT_TIME);
                    if self.tectonic() || d.kind == DragKind::Pan {
                        self.finish_world_drag(d);
                        return;
                    }
                    self.telemetry.tax(if d.kind == DragKind::Move { "move" } else { "resize" });
                    // dropped on another monitor -> move to its workspace
                    if let Some(c) = self.clients.get(&d.win) {
                        let mi = self.monitor_for_rect(&c.float_geom);
                        let ws = self.monitors[mi].ws;
                        if ws != c.ws {
                            self.move_to_ws(d.win, ws);
                            self.mon = mi;
                            self.focus(Some(d.win));
                        }
                    }
                }
            }
            Event::KeyPress(e) => {
                if self.picker.is_some() {
                    let sym = self.keymap.keysym(e.detail, 0);
                    self.picker_key(sym);
                    return;
                }
                if self.menu.is_some() {
                    self.menu_key(e.detail, e.state);
                    return;
                }
                if self.zoom.is_some() {
                    self.zoom_key(e.detail, e.state);
                    return;
                }
                let state = keys::clean_state(e.state, self.numlock);
                let sym = self.keymap.keysym(e.detail, 0);
                if let Some(k) = self.keys.iter().find(|k| k.mods == state && k.sym == sym) {
                    self.input_at = Some(Instant::now());
                    self.signals.push_back(Signal::Call(k.func.clone(), vec![]));
                }
            }
            Event::PropertyNotify(e) if e.window == self.root && e.atom == self.atoms._XROOTPMAP_ID => {
                self.wallpaper_changed();
            }
            Event::PropertyNotify(e) => {
                if !self.clip_property(&e) {
                    self.on_property(e);
                }
            }
            Event::SelectionRequest(e) => self.on_selection_request(e),
            Event::SelectionClear(e) => self.on_selection_clear(e),
            Event::ClientMessage(e) => self.on_client_message(e),
            Event::DamageNotify(e) => {
                self.winshot_damage(e.damage);
            }
            Event::Expose(e) => {
                if let Some(p) = self.picker.as_mut().filter(|p| p.win == e.window) {
                    if e.count == 0 {
                        p.forget_drawn();
                        self.draw_picker();
                    }
                } else if self.notify_expose(e.window) {
                } else if self.menu.as_ref().is_some_and(|m| m.win == e.window) {
                    self.draw_menu();
                } else if self.zoom.as_ref().is_some_and(|o| o.win == e.window) {
                    if e.count == 0 {
                        self.dirty_zoom = true;
                    }
                } else if e.count == 0 {
                    self.dirty_bar = true;
                }
            }
            Event::MappingNotify(e) => {
                if e.request != Mapping::POINTER {
                    self.refresh_keymap();
                }
            }
            Event::FocusIn(e) => {
                // Keep focus where we want it if a client steals it.
                if let Some(f) = self.focused
                    && e.event != f
                    && self.clients.contains_key(&e.event)
                {
                    let _ = self.conn.set_input_focus(InputFocus::POINTER_ROOT, f, CURRENT_TIME);
                }
            }
            Event::RandrScreenChangeNotify(_) | Event::ConfigureNotify(_) => {
                if let Event::ConfigureNotify(c) = &ev
                    && c.window != self.root
                {
                    return;
                }
                self.update_monitors();
                self.emit("monitors", vec![Arg::Int(self.monitors.len() as i64)]);
            }
            Event::RandrNotify(e) if e.sub_code == randr::Notify::OUTPUT_CHANGE => {
                let oc = e.u.as_oc();
                let connected = oc.connection == randr::Connection::CONNECTED;
                let was = self.output_conn.insert(oc.output, connected);
                if was != Some(connected)
                    && let Ok(Ok(info)) =
                        self.conn.randr_get_output_info(oc.output, oc.config_timestamp).map(|c| c.reply())
                {
                    let name = String::from_utf8_lossy(&info.name).to_string();
                    if connected {
                        self.apply_output_rules(Some(&name));
                    }
                    let state = if connected { "connected" } else { "disconnected" };
                    self.emit("output", vec![Arg::Str(name), Arg::Str(state.into())]);
                }
            }
            Event::XinputHierarchy(e) => {
                use x11rb::protocol::xinput::HierarchyMask;
                for i in &e.infos {
                    if i.flags.contains(HierarchyMask::DEVICE_ENABLED)
                        && let Some((name, kind)) = self.xi.device_name(&self.conn, i.deviceid)
                        && !name.contains("XTEST")
                    {
                        self.emit(
                            "input_device",
                            vec![Arg::Str(name), Arg::Int(i.deviceid as i64), Arg::Str(kind.into())],
                        );
                    }
                }
            }
            Event::XinputGesturePinchBegin(e)
            | Event::XinputGesturePinchUpdate(e)
            | Event::XinputGesturePinchEnd(e) => {
                let phase = match e.event_type {
                    x11rb::protocol::xinput::GESTURE_PINCH_BEGIN_EVENT => 0,
                    x11rb::protocol::xinput::GESTURE_PINCH_UPDATE_EVENT => 1,
                    _ => 2,
                };
                let f = |v: i32| v as f64 / 65536.0;
                self.zoom_pinch(phase, f(e.scale), (f(e.root_x) as i32, f(e.root_y) as i32));
            }
            // BadWindow etc. are mostly races with dying clients: debug level
            // (kept in the crash ring buffer), visible with MLCDE_LOG=x11=debug.
            Event::Error(e) => crate::log::debug!(
                "x11",
                "{:?} (request {}.{}, value {:#x}, seq {})",
                e.error_kind,
                e.major_opcode,
                e.minor_opcode,
                e.bad_value,
                e.sequence
            ),
            _ => {}
        }
    }

    fn on_configure_request(&mut self, e: ConfigureRequestEvent) {
        if self.tectonic() && self.clients.contains_key(&e.window) {
            self.world_configure_request(&e);
            let c = &self.clients[&e.window];
            self.send_configure_notify(c);
            return;
        }
        let float_layout = self.clients.get(&e.window).is_some_and(|c| self.is_floating_layout(c.ws));
        if let Some(c) = self.clients.get_mut(&e.window) {
            let floating = c.floating || float_layout;
            if floating && !c.fullscreen {
                let m = e.value_mask;
                if m.contains(ConfigWindow::X) {
                    c.float_geom.x = e.x as i32;
                }
                if m.contains(ConfigWindow::Y) {
                    c.float_geom.y = e.y as i32;
                }
                if m.contains(ConfigWindow::WIDTH) {
                    c.float_geom.w = e.width as i32;
                }
                if m.contains(ConfigWindow::HEIGHT) {
                    c.float_geom.h = e.height as i32;
                }
                self.dirty_layout = true;
            }
            let c = &self.clients[&e.window];
            self.send_configure_notify(c);
            return;
        }
        let m = e.value_mask;
        let mut aux = ConfigureWindowAux::new();
        if m.contains(ConfigWindow::X) {
            aux = aux.x(e.x as i32);
        }
        if m.contains(ConfigWindow::Y) {
            aux = aux.y(e.y as i32);
        }
        if m.contains(ConfigWindow::WIDTH) {
            aux = aux.width(e.width as u32);
        }
        if m.contains(ConfigWindow::HEIGHT) {
            aux = aux.height(e.height as u32);
        }
        if m.contains(ConfigWindow::BORDER_WIDTH) {
            aux = aux.border_width(e.border_width as u32);
        }
        if m.contains(ConfigWindow::SIBLING) {
            aux = aux.sibling(e.sibling);
        }
        if m.contains(ConfigWindow::STACK_MODE) {
            aux = aux.stack_mode(e.stack_mode);
        }
        let _ = self.conn.configure_window(e.window, &aux);
    }

    fn on_button_press(&mut self, e: ButtonPressEvent) {
        if self.notify_click(e.event, e.detail) {
            return;
        }
        if self.picker.as_ref().is_some_and(|p| p.win == e.event) {
            self.picker_press(e.root_x as i32, e.root_y as i32, e.detail);
            return;
        }
        if let Some(m) = &self.menu {
            if m.win == e.event {
                self.menu_press(e.event_x as i32, e.event_y as i32, e.detail);
            }
            return;
        }
        // Bar click
        if let Some(mi) = self.monitors.iter().position(|m| m.bar == e.event) {
            self.mon = mi;
            self.input_at = Some(Instant::now());
            self.bar_click(mi, e.event_x as i32, e.detail);
            return;
        }
        if self.zoom.as_ref().is_some_and(|o| o.win == e.event) {
            self.zoom_press(e.event_x as i32, e.event_y as i32, e.detail, u16::from(e.state));
            return;
        }
        let state = keys::clean_state(e.state, self.numlock);
        let client = self.clients.contains_key(&e.event).then_some(e.event);
        let binding =
            self.buttons.iter().position(|b| b.mods == state && b.button == e.detail && b.on_root == client.is_none());
        let drags = binding.is_some_and(|i| !matches!(self.buttons[i].action, ButtonAction::Lua(_)));
        if let Some(w) = client {
            // A plain click on a half-visible window glides it into view; a Mod+drag doesn't.
            if !drags && binding.is_none() {
                self.focus_and_reveal(w);
                self.dirty_layout = true;
            } else if self.focused != Some(w) {
                self.focus(Some(w));
                self.dirty_layout = true;
            }
            let _ = self.conn.allow_events(Allow::REPLAY_POINTER, CURRENT_TIME);
        }
        let (x, y) = (e.root_x as i32, e.root_y as i32);
        if binding.is_none() && client.is_none() && e.event == self.root && e.child == NONE && self.tectonic() {
            // Empty desktop: drag it like a canvas, scroll to pan (Shift+scroll: sideways).
            let step = (self.work_area(self.mon).h / 8) as f64;
            match (e.detail, state & keys::SHIFT != 0) {
                (1, _) => self.start_pan(x, y),
                (4, false) => self.pan_by(0.0, -step),
                (5, false) => self.pan_by(0.0, step),
                (4, true) | (6, _) => self.pan_by(-step, 0.0),
                (5, true) | (7, _) => self.pan_by(step, 0.0),
                _ => {}
            }
            if e.detail != 1 {
                self.telemetry.tax("pan");
            }
            return;
        }
        let Some(b) = binding.map(|i| &self.buttons[i]) else { return };
        match (&b.action, client) {
            (ButtonAction::Lua(f), _) => {
                let arg = client.map(Arg::Client).unwrap_or(Arg::Nil);
                self.signals.push_back(Signal::Call(f.clone(), vec![arg]));
            }
            (ButtonAction::Move, Some(w)) => self.start_drag(w, DragKind::Move, x, y),
            (ButtonAction::Resize, Some(w)) => self.start_drag(w, DragKind::Resize, x, y),
            (ButtonAction::Pan, _) => self.start_pan(x, y),
            _ => {}
        }
    }

    pub fn start_drag(&mut self, win: Window, kind: DragKind, x: i32, y: i32) {
        if self.tectonic() && self.clients.get(&win).is_some_and(|c| !c.pinned) {
            self.start_world_drag(win, kind, x, y);
            return;
        }
        let Some(c) = self.clients.get_mut(&win) else { return };
        if c.fullscreen {
            return;
        }
        if !c.floating {
            c.float_geom = c.geom;
            c.floating = true;
            self.dirty_layout = true;
        }
        let geom = c.float_geom;
        if kind == DragKind::Resize {
            let _ = self.conn.warp_pointer(NONE, win, 0, 0, 0, 0, geom.w as i16, geom.h as i16);
        }
        let _ = self.conn.grab_pointer(
            false,
            self.root,
            EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            NONE,
            self.cursor,
            CURRENT_TIME,
        );
        let start = if kind == DragKind::Resize { (geom.x + geom.w, geom.y + geom.h) } else { (x, y) };
        self.drag = Some(Drag { win, kind, start, geom, cam: (0.0, 0.0) });
        self.focus(Some(win));
    }

    fn on_drag_motion(&mut self, x: i32, y: i32) {
        let Some(d) = &self.drag else { return };
        if d.kind == DragKind::Pan || (self.tectonic() && self.clients.get(&d.win).is_some_and(|c| !c.pinned)) {
            self.world_drag_motion(x, y);
            return;
        }
        let (dx, dy) = (x - d.start.0, y - d.start.1);
        let mut g = d.geom;
        match d.kind {
            DragKind::Move => {
                g.x += dx;
                g.y += dy;
            }
            DragKind::Resize => {
                g.w = (g.w + dx).max(20);
                g.h = (g.h + dy).max(20);
            }
            DragKind::Pan => {}
        }
        let win = d.win;
        let Some(c) = self.clients.get_mut(&win) else { return };
        c.float_geom = g;
        let bw = self.cfg.border_width;
        self.configure(win, Rect::new(g.x, g.y, g.w + 2 * bw as i32, g.h + 2 * bw as i32), bw);
        if let Some(c) = self.clients.get(&win) {
            self.save_state(c);
        }
    }

    fn on_property(&mut self, e: PropertyNotifyEvent) {
        if e.window == self.root {
            if e.atom == u32::from(AtomEnum::WM_NAME) {
                self.status_text = self.text_prop(self.root, self.atoms.WM_NAME);
                self.dirty_bar = true;
            }
            return;
        }
        if self.docks.contains_key(&e.window)
            && (e.atom == self.atoms._NET_WM_STRUT_PARTIAL || e.atom == self.atoms._NET_WM_STRUT)
        {
            let geom = self.docks[&e.window].geom;
            self.docks.remove(&e.window);
            self.manage_dock(e.window, geom);
            return;
        }
        if !self.clients.contains_key(&e.window) {
            return;
        }
        if e.atom == self.atoms._NET_WM_BYPASS_COMPOSITOR {
            let v = self.prop32(e.window, e.atom, 1).first().copied().unwrap_or(0);
            if let Some(c) = self.clients.get_mut(&e.window) {
                c.bypass = v;
            }
            return; // comp_update picks it up this turn
        }
        if e.state == Property::DELETE {
            return;
        }
        let a = &self.atoms;
        if e.atom == a._NET_WM_NAME || e.atom == u32::from(AtomEnum::WM_NAME) {
            let t = self.text_prop(e.window, self.atoms.WM_NAME);
            let Some(c) = self.clients.get_mut(&e.window) else { return };
            c.title = t;
            self.dirty_bar = true;
            self.emit("title", vec![Arg::Client(e.window)]);
        } else if e.atom == a.WM_HINTS {
            let wmh = self.prop32(e.window, self.atoms.WM_HINTS, 9);
            let urgent = !wmh.is_empty() && wmh[0] & 256 != 0;
            let never = wmh.len() >= 2 && wmh[0] & 1 != 0 && wmh[1] == 0;
            let Some(c) = self.clients.get_mut(&e.window) else { return };
            c.never_focus = never;
            // Only the flag being set raises urgency here; the client clearing
            // it doesn't cancel a _NET_WM_STATE_DEMANDS_ATTENTION request.
            if urgent {
                self.set_urgent(e.window, true);
            }
        }
    }

    fn on_client_message(&mut self, e: ClientMessageEvent) {
        let d = e.data.as_data32();
        let a = &self.atoms;
        if e.type_ == a._NET_WM_STATE {
            // data: [action (0 remove, 1 add, 2 toggle), first atom, second atom, source]
            let (fs, attention) = (a._NET_WM_STATE_FULLSCREEN, a._NET_WM_STATE_DEMANDS_ATTENTION);
            let (above, below, sticky) = (a._NET_WM_STATE_ABOVE, a._NET_WM_STATE_BELOW, a._NET_WM_STATE_STICKY);
            let (mv, mh) = (a._NET_WM_STATE_MAXIMIZED_VERT, a._NET_WM_STATE_MAXIMIZED_HORZ);
            let plain = [a._NET_WM_STATE_SKIP_TASKBAR, a._NET_WM_STATE_SKIP_PAGER];
            for atom in [d[1], d[2]] {
                if atom == NONE {
                    continue;
                }
                let Some(c) = self.clients.get(&e.window) else { return };
                let cur = if atom == fs {
                    c.fullscreen
                } else if atom == attention {
                    c.urgent
                } else {
                    c.net_state.contains(&atom)
                };
                let new = match d[0] {
                    0 => false,
                    1 => true,
                    2 => !cur,
                    _ => continue,
                };
                if atom == fs {
                    self.fullscreen_request(e.window, new, false);
                } else if atom == attention {
                    self.set_urgent(e.window, new);
                } else if atom == above || atom == below {
                    // the two exclude each other
                    if new {
                        self.set_net_state(e.window, if atom == above { below } else { above }, false);
                    }
                    self.set_net_state(e.window, atom, new);
                    self.dirty_layout = true;
                } else if atom == sticky {
                    self.set_sticky(e.window, new);
                } else if atom == mv || atom == mh {
                    self.set_maximized(e.window, atom, new);
                } else if plain.contains(&atom) {
                    self.set_net_state(e.window, atom, new);
                }
            }
        } else if e.type_ == a._NET_ACTIVE_WINDOW {
            // data[0] is the source: 2 = pager or user tool, 1 = application,
            // 0 = an old client (treated as an application).
            use crate::config::FocusStealing;
            let from_app = d[0] != 2;
            if from_app && self.focused != Some(e.window) && self.clients.contains_key(&e.window) {
                match self.cfg.focus_stealing {
                    FocusStealing::Allow => {}
                    FocusStealing::Urgent => {
                        crate::log::debug!("wm", "{:#x} asked for focus: marked urgent", e.window);
                        self.set_urgent(e.window, true);
                        return;
                    }
                    FocusStealing::Deny => return,
                }
            }
            if let Some(c) = self.clients.get(&e.window) {
                let ws = c.ws;
                if self.ws_monitor(ws).is_none() {
                    self.view(ws);
                }
                self.focus_and_reveal(e.window);
                self.dirty_layout = true;
            }
        } else if e.type_ == a._NET_CURRENT_DESKTOP {
            self.view(d[0] as usize);
        } else if e.type_ == a._NET_CLOSE_WINDOW {
            self.close(e.window);
        } else if e.type_ == a._NET_WM_DESKTOP {
            if d[0] == 0xFFFF_FFFF {
                self.set_sticky(e.window, true);
            } else {
                if self.is_sticky(e.window) {
                    self.set_sticky(e.window, false);
                }
                self.move_to_ws(e.window, d[0] as usize);
            }
        } else if e.type_ == a._NET_REQUEST_FRAME_EXTENTS {
            // asked before mapping, so the client can size itself
            self.set_frame_extents(e.window, self.cfg.border_width as u32);
        } else if e.type_ == a.WM_PROTOCOLS && d[0] == a._NET_WM_PING {
            // the pong: the client sends our ping back to the root window
            if let Some(c) = self.clients.get_mut(&d[2]) {
                c.ping_sent = None;
            }
        }
    }

    pub fn cleanup(&mut self) {
        self.comp_stop();
        // Whatever comes next shows every window: none of them is hidden then.
        let hidden: Vec<Window> = self.clients.values().filter(|c| c.hidden).map(|c| c.win).collect();
        for w in hidden {
            self.set_hidden(w, false);
        }
        self.telemetry.end();
        self.close_zoom_now();
        // Bring every client back on-screen so nothing is lost if another WM starts.
        let mut wins: Vec<Window> = self.clients.keys().copied().collect();
        if self.tectonic() {
            self.persist_world();
            wins.sort_unstable();
            let root = Rect::new(0, 0, self.screen_w, self.screen_h);
            for (i, w) in wins.iter().enumerate() {
                let g = self.clients[w].geom;
                if root.intersect_area(&g) == 0 {
                    let off = 32 * (i as i32 % 16);
                    let _ = self.conn.configure_window(*w, &ConfigureWindowAux::new().x(off).y(off));
                }
            }
            wins.clear();
        }
        for w in wins {
            let c = &self.clients[&w];
            if self.ws_monitor(c.ws).is_none() {
                let mut g = c.float_geom;
                if g.w <= 1 {
                    g = Rect::new(0, 0, c.geom.w, c.geom.h);
                }
                let _ = self.conn.configure_window(w, &ConfigureWindowAux::new().x(g.x).y(g.y));
            }
        }
        for m in &self.monitors {
            if m.bar != NONE {
                let _ = self.conn.destroy_window(m.bar);
            }
        }
        if let Some(m) = self.menu.take() {
            let _ = self.conn.destroy_window(m.win);
        }
        let _ = self.conn.ungrab_key(0, self.root, ModMask::ANY);
        let _ = self.conn.set_input_focus(InputFocus::POINTER_ROOT, self.root, CURRENT_TIME);
        let _ = self.conn.delete_property(self.root, self.atoms._NET_ACTIVE_WINDOW);
        let _ = self.conn.destroy_window(self.check_win);
        self.sync();
    }

    /// Waits until the server has processed everything we sent. Needed before
    /// exiting or exec'ing: a closed connection's unprocessed requests (like
    /// the state saved for a restart) can be dropped by the server.
    pub fn sync(&self) {
        let _ = self.conn.get_input_focus().map(|c| c.reply());
    }
}
