//! Built-in compositor (issue #27), default backend: OpenGL through GLX.
//!
//! Opt-in at runtime (`de.config{ compositor = { backend = "gl" } }`). On any
//! failure (no GLX, no texture_from_pixmap, another compositor running, ...)
//! it logs once and mlcde keeps running uncomposited, exactly as before.
//!
//! How it works:
//! - owns `_NET_WM_CM_S<n>`, redirects the root's children with
//!   `Redirect::MANUAL` and draws into the composite overlay window, which is
//!   made input-transparent with an empty XFixes input shape;
//! - window contents are bound as GL textures with `GLX_EXT_texture_from_pixmap`
//!   (no copies), rebound when XDamage reports a change;
//! - a 2D orthographic pass paints the root's children bottom to top (stacking
//!   order tracked from SubstructureNotify events), then swaps (VSync'd);
//! - a fullscreen window covering the whole screen suspends compositing (all
//!   windows unredirected), which gives games and video their direct path back.
//!
//! GLX needs an Xlib `Display`, so the compositor opens its own Xlib connection
//! (libX11/libGL are dlopen'ed, the binary gets no new link-time dependencies).
//! XIDs are server-global: pixmaps named on mlcde's x11rb connection are used by
//! GLX on the Xlib one. A round trip on the x11rb side orders the two.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_int, c_uint, c_ulong, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use glow::HasContext;
use x11_dl::glx::{GLXContext, GLXFBConfig, Glx};
use x11_dl::xlib::{self, Display, Xlib};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::shape::SK;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::{CURRENT_TIME, NONE};

use crate::wm::Core;

// GLX constants not in x11-dl (GLX 1.3 + EXT_texture_from_pixmap + ARB_create_context).
const GLX_DRAWABLE_TYPE: c_int = 0x8010;
const GLX_WINDOW_BIT: c_int = 1;
const GLX_PIXMAP_BIT: c_int = 2;
const GLX_RENDER_TYPE: c_int = 0x8011;
const GLX_RGBA_BIT: c_int = 1;
const GLX_RGBA_TYPE: c_int = 0x8014;
const GLX_DOUBLEBUFFER: c_int = 5;
const GLX_VISUAL_ID: c_int = 0x800B;
const GLX_BIND_TO_TEXTURE_RGB_EXT: c_int = 0x20D0;
const GLX_BIND_TO_TEXTURE_RGBA_EXT: c_int = 0x20D1;
const GLX_BIND_TO_TEXTURE_TARGETS_EXT: c_int = 0x20D3;
const GLX_Y_INVERTED_EXT: c_int = 0x20D4;
const GLX_TEXTURE_FORMAT_EXT: c_int = 0x20D5;
const GLX_TEXTURE_TARGET_EXT: c_int = 0x20D6;
const GLX_TEXTURE_FORMAT_RGB_EXT: c_int = 0x20D9;
const GLX_TEXTURE_FORMAT_RGBA_EXT: c_int = 0x20DA;
const GLX_TEXTURE_2D_BIT_EXT: c_int = 2;
const GLX_TEXTURE_2D_EXT: c_int = 0x20DC;
const GLX_FRONT_LEFT_EXT: c_int = 0x20DE;
const GLX_CONTEXT_MAJOR_VERSION_ARB: c_int = 0x2091;
const GLX_CONTEXT_MINOR_VERSION_ARB: c_int = 0x2092;
const GLX_CONTEXT_PROFILE_MASK_ARB: c_int = 0x9126;
const GLX_CONTEXT_CORE_PROFILE_BIT_ARB: c_int = 1;

type BindTexImage = unsafe extern "C" fn(*mut Display, c_ulong, c_int, *const c_int);
type ReleaseTexImage = unsafe extern "C" fn(*mut Display, c_ulong, c_int);
type CreateContextAttribs =
    unsafe extern "C" fn(*mut Display, GLXFBConfig, GLXContext, c_int, *const c_int) -> GLXContext;
type SwapIntervalExt = unsafe extern "C" fn(*mut Display, c_ulong, c_int);
type SwapIntervalMesa = unsafe extern "C" fn(c_uint) -> c_int;

/// libX11 and libGL, loaded on the first compositor start and never unloaded
/// (issue #36). Dropping x11-dl's handles would `dlclose` the vendor GL stack
/// on every stop; drivers (NVIDIA in particular) don't expect to be unloaded
/// and reloaded, and leave TLS destructors and helper threads pointing into
/// the freed mappings.
struct Libs {
    xlib: Xlib,
    glx: Glx,
}

// SAFETY: only function pointers and library handles, never mutated or
// unloaded after loading.
unsafe impl Send for Libs {}
unsafe impl Sync for Libs {}

static LIBS: std::sync::OnceLock<Result<Libs, String>> = std::sync::OnceLock::new();

fn libs() -> Result<&'static Libs, String> {
    LIBS.get_or_init(|| {
        let xlib = Xlib::open().map_err(|e| gl_err(&format!("libX11: {e}")))?;
        let glx = Glx::open().map_err(|e| gl_err(&format!("libGL: {e}")))?;
        Ok(Libs { xlib, glx })
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// Last error code seen on the Xlib connection (0 = none). Xlib's default
/// handler would exit the process; ours just records the error.
static XERR: AtomicU8 = AtomicU8::new(0);

unsafe extern "C" fn on_xerror(_: *mut Display, e: *mut xlib::XErrorEvent) -> c_int {
    // SAFETY: Xlib passes a valid event for the duration of the call.
    XERR.store(unsafe { (*e).error_code }, Ordering::Relaxed);
    0
}

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub vsync: bool,
    pub unredirect_fullscreen: bool,
    /// Corner radius of windows (0: square).
    pub radius: u16,
    pub shadows: bool,
}

/// A texture-from-pixmap binding for one window's current contents.
struct Bound {
    xpixmap: Pixmap,
    glxpixmap: c_ulong,
    tex: glow::Texture,
    y_inverted: bool,
    rgba: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Managed,
    Popup,
    Other,
}

struct CWin {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bw: i32,
    mapped: bool,
    input_only: bool,
    /// Managed windows and mlcde's own popups are rounded and cast a shadow;
    /// the bar, tooltips and applications' menus are left as they are.
    kind: Kind,
    depth: u8,
    damage: Option<u32>,
    damaged: bool,
    bound: Option<Bound>,
}

impl CWin {
    fn outer(&self) -> (i32, i32, i32, i32) {
        (self.x, self.y, self.w + 2 * self.bw, self.h + 2 * self.bw)
    }
}

/// An FBConfig that can bind pixmaps of one depth as textures.
#[derive(Clone, Copy)]
struct PixFormat {
    config: GLXFBConfig,
    rgba: bool,
    y_inverted: bool,
}

struct Program {
    prog: glow::Program,
    rect: Option<glow::UniformLocation>,
    screen: Option<glow::UniformLocation>,
    flip: Option<glow::UniformLocation>,
    opaque: Option<glow::UniformLocation>,
    alpha: Option<glow::UniformLocation>,
    size: Option<glow::UniformLocation>,
    radius: Option<glow::UniformLocation>,
    border: Option<glow::UniformLocation>,
    shadow: Option<glow::UniformLocation>,
}

pub struct Compositor {
    xlib: &'static Xlib,
    glx: &'static Glx,
    dpy: *mut Display,
    ctx: GLXContext,
    gl: glow::Context,
    prog: Program,
    vao: Option<glow::VertexArray>,
    vbo: glow::Buffer,
    bind_tex: BindTexImage,
    release_tex: ReleaseTexImage,
    formats: HashMap<u8, PixFormat>,
    pub overlay: Window,
    root: Window,
    cm_atom: Atom,
    owner: Window,
    size: (i32, i32),
    radius: f32,
    shadows: bool,
    /// Windows that fill a monitor are neither rounded nor shadowed.
    monitors: Vec<(i32, i32, i32, i32)>,
    wins: HashMap<Window, CWin>,
    /// Bottom to top.
    order: Vec<Window>,
    pub dirty: bool,
    pub renderer: String,
    pub frames: u64,
    /// The desktop picture (`_XROOTPMAP_ID`, set by mlcde's wallpaper or
    /// any other setter), bound as a texture; re-read when the property changes.
    wallpaper: Option<(Bound, i32, i32)>,
    wallpaper_dirty: bool,
    rootpmap_atom: Atom,
}

fn cerr(e: x11rb::errors::ConnectionError) -> String {
    e.to_string()
}

fn gl_err(what: &str) -> String {
    format!("compositor: {what}")
}

impl Compositor {
    /// Takes over compositing. On error nothing is left redirected.
    pub fn start(
        conn: &RustConnection,
        screen_num: usize,
        owner: Window,
        root_visual: Visualid,
        opts: &Options,
    ) -> Result<Compositor, String> {
        let root = conn.setup().roots[screen_num].root;
        let (sw, sh) = {
            let s = &conn.setup().roots[screen_num];
            (s.width_in_pixels as i32, s.height_in_pixels as i32)
        };
        // extensions
        conn.composite_query_version(0, 4).map_err(cerr)?.reply().map_err(|_| gl_err("no Composite extension"))?;
        conn.damage_query_version(1, 1).map_err(cerr)?.reply().map_err(|_| gl_err("no Damage extension"))?;
        conn.xfixes_query_version(5, 0).map_err(cerr)?.reply().map_err(|_| gl_err("no XFixes extension"))?;

        // another compositor?
        let name = format!("_NET_WM_CM_S{screen_num}");
        let cm_atom = conn.intern_atom(false, name.as_bytes()).map_err(cerr)?.reply().map_err(|e| e.to_string())?.atom;
        let cur = conn.get_selection_owner(cm_atom).map_err(cerr)?.reply().map_err(|e| e.to_string())?.owner;
        if cur != NONE {
            return Err(gl_err("another compositor is running (it owns _NET_WM_CM_S)"));
        }

        // GL first: nothing on the X side changes until GL is known to work.
        let mut gl = Gl::open(screen_num, root_visual)?;
        // (from here on, every error path calls gl.close())

        let redirected = conn.composite_redirect_subwindows(root, Redirect::MANUAL).map(|c| c.check());
        if !matches!(redirected, Ok(Ok(()))) {
            gl.close();
            return Err(gl_err("can't redirect windows (another compositor holds them)"));
        }
        let _ = conn.set_selection_owner(owner, cm_atom, CURRENT_TIME);
        let overlay = match conn.composite_get_overlay_window(root).map(|c| c.reply()) {
            Ok(Ok(r)) => r.overlay_win,
            _ => {
                let _ = conn.composite_unredirect_subwindows(root, Redirect::MANUAL);
                let _ = conn.set_selection_owner(NONE, cm_atom, CURRENT_TIME);
                gl.close();
                return Err(gl_err("no composite overlay window"));
            }
        };
        // clicks go through the overlay to the windows below
        let region = conn.generate_id().map_err(|e| e.to_string())?;
        let _ = conn.xfixes_create_region(region, &[]);
        let _ = conn.xfixes_set_window_shape_region(overlay, SK::INPUT, 0, 0, region);
        let _ = conn.xfixes_destroy_region(region);
        let _ = conn.get_input_focus().map(|c| c.reply()); // round trip: overlay exists for Xlib now

        let (prog, vbo) = match gl.attach(overlay, opts.vsync) {
            Ok(x) => x,
            Err(e) => {
                gl.close();
                let _ = conn.composite_release_overlay_window(root);
                let _ = conn.composite_unredirect_subwindows(root, Redirect::MANUAL);
                let _ = conn.set_selection_owner(NONE, cm_atom, CURRENT_TIME);
                return Err(e);
            }
        };

        let Gl { xlib, glx, dpy, ctx, gl, vao, bind_tex, release_tex, formats, .. } = gl;
        let gl = gl.expect("attach created the GL context");
        // SAFETY: the context is current.
        let renderer = unsafe { gl.get_parameter_string(glow::RENDERER) };
        let mut c = Compositor {
            xlib,
            glx,
            dpy,
            ctx,
            gl,
            prog,
            vao,
            vbo,
            bind_tex,
            release_tex,
            formats,
            overlay,
            root,
            cm_atom,
            owner,
            size: (sw, sh),
            radius: opts.radius as f32,
            shadows: opts.shadows,
            monitors: vec![],
            wins: HashMap::new(),
            order: vec![],
            dirty: true,
            renderer,
            frames: 0,
            wallpaper: None,
            wallpaper_dirty: true,
            rootpmap_atom: conn
                .intern_atom(false, b"_XROOTPMAP_ID")
                .ok()
                .and_then(|c| c.reply().ok())
                .map_or(NONE, |r| r.atom),
        };
        // existing windows, bottom to top
        c.read_monitors(conn);
        if let Ok(Ok(tree)) = conn.query_tree(root).map(|c| c.reply()) {
            for w in tree.children {
                if w != overlay {
                    c.add(conn, w);
                }
            }
        }
        Ok(c)
    }

    /// Gives compositing back to the X server.
    pub fn stop(mut self, conn: &RustConnection) {
        self.unbind_wallpaper();
        let wins: Vec<Window> = self.wins.keys().copied().collect();
        for w in wins {
            self.unbind(conn, w);
            if let Some(d) = self.wins.get(&w).and_then(|c| c.damage) {
                let _ = conn.damage_destroy(d);
            }
        }
        // SAFETY: dpy/ctx are ours; nothing is current on another thread.
        unsafe {
            self.gl.delete_buffer(self.vbo);
            if let Some(v) = self.vao {
                self.gl.delete_vertex_array(v);
            }
            self.gl.delete_program(self.prog.prog);
            (self.glx.glXMakeCurrent)(self.dpy, 0, std::ptr::null_mut());
            (self.glx.glXDestroyContext)(self.dpy, self.ctx);
            (self.xlib.XSync)(self.dpy, 0);
            (self.xlib.XCloseDisplay)(self.dpy);
        }
        let _ = conn.composite_release_overlay_window(self.root);
        let _ = conn.composite_unredirect_subwindows(self.root, Redirect::MANUAL);
        if conn
            .get_selection_owner(self.cm_atom)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.owner == self.owner)
        {
            let _ = conn.set_selection_owner(NONE, self.cm_atom, CURRENT_TIME);
        }
        let _ = conn.flush();
    }

    fn kind_of(&self, conn: &RustConnection, w: Window, override_redirect: bool) -> Kind {
        if !override_redirect {
            return Kind::Managed;
        }
        let class = conn
            .get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 16)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.value)
            .unwrap_or_default();
        if class.starts_with(b"mlcde-popup\0") { Kind::Popup } else { Kind::Other }
    }

    fn read_monitors(&mut self, conn: &RustConnection) {
        use x11rb::protocol::randr::ConnectionExt as _;
        let r = conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok());
        self.monitors = r
            .map(|r| r.monitors.iter().map(|m| (m.x as i32, m.y as i32, m.width as i32, m.height as i32)).collect())
            .filter(|v: &Vec<_>| !v.is_empty())
            .unwrap_or_else(|| vec![(0, 0, self.size.0, self.size.1)]);
    }

    /// Radius and shadow of a window, None if it is drawn as it is.
    fn dressed(&self, c: &CWin) -> Option<f32> {
        let r = c.outer();
        match c.kind {
            Kind::Popup => Some(crate::wallpaper::POPUP_RADIUS as f32),
            Kind::Managed if !self.monitors.contains(&r) => Some(self.radius),
            _ => None,
        }
    }

    fn add(&mut self, conn: &RustConnection, w: Window) {
        if self.wins.contains_key(&w) {
            return;
        }
        let attrs = conn.get_window_attributes(w).ok().and_then(|c| c.reply().ok());
        let geom = conn.get_geometry(w).ok().and_then(|c| c.reply().ok());
        let (Some(a), Some(g)) = (attrs, geom) else { return };
        let input_only = a.class == WindowClass::INPUT_ONLY;
        let damage = if input_only {
            None
        } else {
            let id = conn.generate_id().ok();
            if let Some(id) = id {
                let _ = conn.damage_create(id, w, damage::ReportLevel::NON_EMPTY);
            }
            id
        };
        self.wins.insert(
            w,
            CWin {
                x: g.x as i32,
                y: g.y as i32,
                w: g.width as i32,
                h: g.height as i32,
                bw: g.border_width as i32,
                mapped: a.map_state == MapState::VIEWABLE,
                input_only,
                kind: self.kind_of(conn, w, a.override_redirect),
                depth: g.depth,
                damage,
                damaged: true,
                bound: None,
            },
        );
        self.order.push(w);
        self.dirty = true;
    }

    fn remove(&mut self, conn: &RustConnection, w: Window) {
        self.unbind(conn, w);
        if self.wins.remove(&w).is_some() {
            self.order.retain(|&x| x != w);
            self.dirty = true;
        }
    }

    /// Drops the texture binding (the window was unmapped, resized or destroyed).
    fn unbind(&mut self, conn: &RustConnection, w: Window) {
        let Some(b) = self.wins.get_mut(&w).and_then(|c| c.bound.take()) else { return };
        // SAFETY: the GLX pixmap and texture were created by us on this context.
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(b.tex));
            (self.release_tex)(self.dpy, b.glxpixmap, GLX_FRONT_LEFT_EXT);
            (self.glx.glXDestroyPixmap)(self.dpy, b.glxpixmap);
            self.gl.delete_texture(b.tex);
            (self.xlib.XFlush)(self.dpy);
        }
        let _ = conn.free_pixmap(b.xpixmap);
    }

    fn restack(&mut self, w: Window, above: Window) {
        if !self.wins.contains_key(&w) {
            return;
        }
        restack(&mut self.order, w, above);
        self.dirty = true;
    }

    /// Follows the X events that change what is on screen.
    pub fn handle_event(&mut self, conn: &RustConnection, ev: &Event) {
        let root = self.root;
        match ev {
            Event::CreateNotify(e) if e.parent == root && e.window != self.overlay => self.add(conn, e.window),
            Event::DestroyNotify(e) if e.event == root => self.remove(conn, e.window),
            Event::ReparentNotify(e) if e.event == root => {
                if e.parent == root {
                    self.add(conn, e.window);
                } else {
                    self.remove(conn, e.window);
                }
            }
            Event::MapNotify(e) if e.event == root => {
                // (class and override-redirect may be set after creation)
                let kind = self.kind_of(conn, e.window, e.override_redirect);
                if let Some(c) = self.wins.get_mut(&e.window) {
                    c.kind = kind;
                    c.mapped = true;
                    c.damaged = true;
                    self.dirty = true;
                }
            }
            Event::UnmapNotify(e) if e.event == root => {
                if let Some(c) = self.wins.get_mut(&e.window) {
                    c.mapped = false;
                    self.dirty = true;
                }
                self.unbind(conn, e.window);
            }
            Event::ConfigureNotify(e) if e.event == root => {
                if e.window == root {
                    self.size = (e.width as i32, e.height as i32);
                    self.read_monitors(conn);
                    self.dirty = true;
                    return;
                }
                let resized = match self.wins.get_mut(&e.window) {
                    Some(c) => {
                        let resized = c.w != e.width as i32 || c.h != e.height as i32 || c.bw != e.border_width as i32;
                        (c.x, c.y, c.w, c.h, c.bw) =
                            (e.x as i32, e.y as i32, e.width as i32, e.height as i32, e.border_width as i32);
                        resized
                    }
                    None => return,
                };
                if resized {
                    self.unbind(conn, e.window);
                }
                self.restack(e.window, e.above_sibling);
            }
            Event::CirculateNotify(e) if e.event == root => {
                if self.wins.contains_key(&e.window) {
                    self.order.retain(|&x| x != e.window);
                    if e.place == Place::ON_TOP {
                        self.order.push(e.window);
                    } else {
                        self.order.insert(0, e.window);
                    }
                    self.dirty = true;
                }
            }
            Event::DamageNotify(e) => {
                if let Some(c) = self.wins.get_mut(&e.drawable) {
                    c.damaged = true;
                    self.dirty = true;
                }
            }
            Event::PropertyNotify(e) if e.window == root && e.atom == self.rootpmap_atom => {
                self.wallpaper_dirty = true;
                self.dirty = true;
            }
            _ => {}
        }
    }

    /// Binds the pixmap named by `_XROOTPMAP_ID` (not ours: never freed here).
    fn bind_wallpaper(&mut self, conn: &RustConnection) {
        self.unbind_wallpaper();
        let Some(pm) = conn
            .get_property(false, self.root, self.rootpmap_atom, AtomEnum::PIXMAP, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().and_then(|mut v| v.next()))
            .filter(|&p| p != NONE)
        else {
            return;
        };
        let Some(g) = conn.get_geometry(pm).ok().and_then(|c| c.reply().ok()) else { return };
        let Some(fmt) = self.formats.get(&g.depth).copied() else { return };
        let attrs = [
            GLX_TEXTURE_TARGET_EXT,
            GLX_TEXTURE_2D_EXT,
            GLX_TEXTURE_FORMAT_EXT,
            if fmt.rgba { GLX_TEXTURE_FORMAT_RGBA_EXT } else { GLX_TEXTURE_FORMAT_RGB_EXT },
            0,
        ];
        XERR.store(0, Ordering::Relaxed);
        // SAFETY: valid display/config; attrs is None-terminated.
        let glxpixmap = unsafe { (self.glx.glXCreatePixmap)(self.dpy, fmt.config, pm as c_ulong, attrs.as_ptr()) };
        unsafe { (self.xlib.XSync)(self.dpy, 0) };
        if glxpixmap == 0 || XERR.load(Ordering::Relaxed) != 0 {
            return; // e.g. freed by its owner in the meantime
        }
        // SAFETY: the context is current on this thread.
        let tex = unsafe {
            let Ok(tex) = self.gl.create_texture() else {
                (self.glx.glXDestroyPixmap)(self.dpy, glxpixmap);
                return;
            };
            self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            for (p, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                self.gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
            }
            (self.bind_tex)(self.dpy, glxpixmap, GLX_FRONT_LEFT_EXT, std::ptr::null());
            tex
        };
        let b = Bound { xpixmap: pm, glxpixmap, tex, y_inverted: fmt.y_inverted, rgba: fmt.rgba };
        self.wallpaper = Some((b, g.width as i32, g.height as i32));
    }

    fn unbind_wallpaper(&mut self) {
        let Some((b, _, _)) = self.wallpaper.take() else { return };
        // SAFETY: our own GLX pixmap and texture; the X pixmap isn't ours.
        unsafe {
            (self.release_tex)(self.dpy, b.glxpixmap, GLX_FRONT_LEFT_EXT);
            (self.glx.glXDestroyPixmap)(self.dpy, b.glxpixmap);
            self.gl.delete_texture(b.tex);
        }
    }

    /// Names the window's pixmap and binds it as a texture.
    fn bind(&mut self, conn: &RustConnection, w: Window) -> Option<()> {
        let c = self.wins.get(&w)?;
        let fmt = *self.formats.get(&c.depth)?;
        let xpixmap = conn.generate_id().ok()?;
        conn.composite_name_window_pixmap(w, xpixmap).ok()?;
        // order: the pixmap must exist before GLX (another connection) uses it
        conn.get_input_focus().ok()?.reply().ok()?;
        let attrs = [
            GLX_TEXTURE_TARGET_EXT,
            GLX_TEXTURE_2D_EXT,
            GLX_TEXTURE_FORMAT_EXT,
            if fmt.rgba { GLX_TEXTURE_FORMAT_RGBA_EXT } else { GLX_TEXTURE_FORMAT_RGB_EXT },
            0,
        ];
        XERR.store(0, Ordering::Relaxed);
        // SAFETY: valid display/config; attrs is None-terminated.
        let glxpixmap = unsafe { (self.glx.glXCreatePixmap)(self.dpy, fmt.config, xpixmap as c_ulong, attrs.as_ptr()) };
        unsafe { (self.xlib.XSync)(self.dpy, 0) };
        if glxpixmap == 0 || XERR.load(Ordering::Relaxed) != 0 {
            let _ = conn.free_pixmap(xpixmap);
            return None;
        }
        // SAFETY: context is current; the texture is bound before binding the pixmap.
        let tex = unsafe {
            let tex = self.gl.create_texture().ok()?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            for (p, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                self.gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
            }
            (self.bind_tex)(self.dpy, glxpixmap, GLX_FRONT_LEFT_EXT, std::ptr::null());
            tex
        };
        let c = self.wins.get_mut(&w)?;
        c.bound = Some(Bound { xpixmap, glxpixmap, tex, y_inverted: fmt.y_inverted, rgba: fmt.rgba });
        c.damaged = false;
        Some(())
    }

    /// Draws a frame if anything changed. `bg` is the desktop colour (0xRRGGBB).
    pub fn paint(&mut self, conn: &RustConnection, bg: u32) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let (sw, sh) = self.size;
        // acknowledge damage first, so changes made while we draw report again
        for c in self.wins.values() {
            if c.damaged
                && let Some(d) = c.damage
            {
                let _ = conn.damage_subtract(d, NONE, NONE);
            }
        }
        if self.wallpaper_dirty {
            self.wallpaper_dirty = false;
            self.bind_wallpaper(conn);
        }
        let order = self.order.clone();
        for &w in &order {
            let Some(c) = self.wins.get(&w) else { continue };
            if !c.mapped || c.input_only {
                continue;
            }
            let (x, y, ow, oh) = c.outer();
            if x >= sw || y >= sh || x + ow <= 0 || y + oh <= 0 || ow <= 0 || oh <= 0 {
                continue;
            }
            if let Some(b) = &c.bound {
                if !c.damaged {
                    continue;
                }
                // rebind so the texture picks up the new contents (required by
                // the TFP spec; zero-copy drivers make this cheap)
                // SAFETY: the pixmap/texture are live bindings we created.
                unsafe {
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(b.tex));
                    (self.release_tex)(self.dpy, b.glxpixmap, GLX_FRONT_LEFT_EXT);
                    (self.bind_tex)(self.dpy, b.glxpixmap, GLX_FRONT_LEFT_EXT, std::ptr::null());
                }
                self.wins.get_mut(&w).unwrap().damaged = false;
            } else if self.bind(conn, w).is_none() {
                continue;
            }
        }
        let gl = &self.gl;
        let p = &self.prog;
        // SAFETY: the context is current on this thread; all objects are ours.
        unsafe {
            gl.viewport(0, 0, sw, sh);
            let f = |s: u32| ((bg >> s) & 0xff) as f32 / 255.0;
            gl.clear_color(f(16), f(8), f(0), 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.use_program(Some(p.prog));
            if let Some(v) = self.vao {
                gl.bind_vertex_array(Some(v));
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 0, 0);
            gl.uniform_2_f32(p.screen.as_ref(), sw as f32, sh as f32);
            gl.uniform_1_f32(p.alpha.as_ref(), 1.0);
            gl.active_texture(glow::TEXTURE0);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            if let Some((b, ww, wh)) = &self.wallpaper {
                gl.bind_texture(glow::TEXTURE_2D, Some(b.tex));
                gl.uniform_4_f32(p.rect.as_ref(), 0.0, 0.0, *ww as f32, *wh as f32);
                gl.uniform_1_f32(p.flip.as_ref(), if b.y_inverted { 0.0 } else { 1.0 });
                gl.uniform_1_f32(p.opaque.as_ref(), 1.0);
                gl.uniform_1_f32(p.radius.as_ref(), 0.0);
                gl.uniform_1_f32(p.border.as_ref(), 0.0);
                gl.uniform_1_f32(p.shadow.as_ref(), 0.0);
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }
            for w in &order {
                let Some(c) = self.wins.get(w) else { continue };
                let Some(b) = c.bound.as_ref().filter(|_| c.mapped) else { continue };
                let (x, y, ow, oh) = c.outer();
                let dress = self.dressed(c);
                let rad = dress.unwrap_or(0.0).min(ow.min(oh) as f32 / 2.0);
                gl.uniform_2_f32(p.size.as_ref(), ow as f32, oh as f32);
                gl.uniform_1_f32(p.radius.as_ref(), rad);
                gl.bind_texture(glow::TEXTURE_2D, Some(b.tex));
                // (a window with an alpha channel may draw its own shadow)
                if self.shadows && dress.is_some() && c.depth != 32 {
                    let (s, dy) = (SHADOW, SHADOW / 4.0);
                    gl.uniform_1_f32(p.shadow.as_ref(), s);
                    gl.uniform_4_f32(
                        p.rect.as_ref(),
                        x as f32 - s,
                        y as f32 - s + dy,
                        ow as f32 + 2.0 * s,
                        oh as f32 + 2.0 * s,
                    );
                    gl.uniform_1_f32(p.flip.as_ref(), 0.0);
                    gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                }
                gl.uniform_1_f32(p.shadow.as_ref(), 0.0);
                gl.uniform_1_f32(p.border.as_ref(), if rad > 0.0 { c.bw as f32 } else { 0.0 });
                gl.uniform_4_f32(p.rect.as_ref(), x as f32, y as f32, ow as f32, oh as f32);
                gl.uniform_1_f32(p.flip.as_ref(), if b.y_inverted { 0.0 } else { 1.0 });
                gl.uniform_1_f32(p.opaque.as_ref(), if b.rgba && c.depth == 32 { 0.0 } else { 1.0 });
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }
            (self.glx.glXSwapBuffers)(self.dpy, self.overlay as c_ulong);
            (self.xlib.XFlush)(self.dpy);
        }
        self.frames += 1;
    }
}

/// GLX/GL setup, before the result is moved into the [`Compositor`].
struct Gl {
    xlib: &'static Xlib,
    glx: &'static Glx,
    dpy: *mut Display,
    ctx: GLXContext,
    /// Created in `attach`, once the context is current (glow queries GL_VERSION).
    gl: Option<glow::Context>,
    /// GL 3.3 core (else a legacy context, GLSL 1.10).
    core: bool,
    vao: Option<glow::VertexArray>,
    bind_tex: BindTexImage,
    release_tex: ReleaseTexImage,
    formats: HashMap<u8, PixFormat>,
    swap_ext: Option<SwapIntervalExt>,
    swap_mesa: Option<SwapIntervalMesa>,
}

impl Gl {
    /// Tears down a setup that didn't make it to a running compositor.
    fn close(self) {
        // SAFETY: dpy/ctx are ours.
        unsafe {
            (self.glx.glXMakeCurrent)(self.dpy, 0, std::ptr::null_mut());
            (self.glx.glXDestroyContext)(self.dpy, self.ctx);
            (self.xlib.XCloseDisplay)(self.dpy);
        }
    }

    fn open(screen: usize, root_visual: Visualid) -> Result<Gl, String> {
        let libs = libs()?;
        let (xlib, glx) = (&libs.xlib, &libs.glx);
        // SAFETY: plain Xlib/GLX calls; every pointer is checked before use.
        unsafe {
            (xlib.XSetErrorHandler)(Some(on_xerror));
            let dpy = (xlib.XOpenDisplay)(std::ptr::null());
            if dpy.is_null() {
                return Err(gl_err("XOpenDisplay failed"));
            }
            let scr = screen as c_int;
            let close = |m: &str| {
                (xlib.XCloseDisplay)(dpy);
                Err(gl_err(m))
            };
            let (mut eb, mut ev) = (0, 0);
            if (glx.glXQueryExtension)(dpy, &mut eb, &mut ev) == 0 {
                return close("the X server has no GLX");
            }
            let exts = (glx.glXQueryExtensionsString)(dpy, scr);
            let exts = if exts.is_null() { String::new() } else { CStr::from_ptr(exts).to_string_lossy().into_owned() };
            if !exts.split(' ').any(|e| e == "GLX_EXT_texture_from_pixmap") {
                return close("GLX_EXT_texture_from_pixmap is not available");
            }
            let proc = |n: &str| {
                let c = CString::new(n).unwrap();
                (glx.glXGetProcAddress)(c.as_ptr() as *const u8)
            };
            let (Some(bind), Some(release)) = (proc("glXBindTexImageEXT"), proc("glXReleaseTexImageEXT")) else {
                return close("glXBindTexImageEXT missing");
            };
            let bind_tex: BindTexImage = std::mem::transmute(bind);
            let release_tex: ReleaseTexImage = std::mem::transmute(release);
            let has = |e: &str| exts.split(' ').any(|x| x == e);
            let swap_ext: Option<SwapIntervalExt> = if has("GLX_EXT_swap_control") {
                proc("glXSwapIntervalEXT").map(|f| std::mem::transmute(f))
            } else {
                None
            };
            let swap_mesa: Option<SwapIntervalMesa> = if has("GLX_MESA_swap_control") {
                proc("glXSwapIntervalMESA").map(|f| std::mem::transmute(f))
            } else {
                None
            };

            let mut n = 0;
            let cfgs = (glx.glXGetFBConfigs)(dpy, scr, &mut n);
            if cfgs.is_null() || n <= 0 {
                return close("no GLXFBConfigs");
            }
            let all: Vec<GLXFBConfig> = std::slice::from_raw_parts(cfgs, n as usize).to_vec();
            (xlib.XFree)(cfgs as *mut c_void);
            let attr = |c: GLXFBConfig, a: c_int| {
                let mut v = 0;
                (glx.glXGetFBConfigAttrib)(dpy, c, a, &mut v);
                v
            };
            let depth_of = |c: GLXFBConfig| {
                let vi = (glx.glXGetVisualFromFBConfig)(dpy, c);
                if vi.is_null() {
                    return 0;
                }
                let d = (*vi).depth;
                (xlib.XFree)(vi as *mut c_void);
                d
            };
            // the overlay's config: the root visual, double-buffered, RGBA
            let win_config = all.iter().copied().find(|&c| {
                attr(c, GLX_VISUAL_ID) as Visualid == root_visual
                    && attr(c, GLX_DOUBLEBUFFER) != 0
                    && attr(c, GLX_DRAWABLE_TYPE) & GLX_WINDOW_BIT != 0
                    && attr(c, GLX_RENDER_TYPE) & GLX_RGBA_BIT != 0
            });
            let Some(win_config) = win_config else {
                return close("no double-buffered GLX config for the root visual");
            };
            // pixmap configs for the depths windows use (24, 32)
            let mut formats = HashMap::new();
            for depth in [24u8, 32] {
                let want = if depth == 32 { GLX_BIND_TO_TEXTURE_RGBA_EXT } else { GLX_BIND_TO_TEXTURE_RGB_EXT };
                let f = all.iter().copied().find(|&c| {
                    attr(c, GLX_DRAWABLE_TYPE) & GLX_PIXMAP_BIT != 0
                        && attr(c, want) != 0
                        && attr(c, GLX_BIND_TO_TEXTURE_TARGETS_EXT) & GLX_TEXTURE_2D_BIT_EXT != 0
                        && depth_of(c) == depth as c_int
                });
                if let Some(c) = f {
                    formats.insert(
                        depth,
                        PixFormat { config: c, rgba: depth == 32, y_inverted: attr(c, GLX_Y_INVERTED_EXT) != 0 },
                    );
                }
            }
            if !formats.contains_key(&24) {
                return close("no GLX config can bind 24-bit pixmaps as textures");
            }

            // context: GL 3.3 core, else whatever legacy context GLX gives
            XERR.store(0, Ordering::Relaxed);
            let mut core = false;
            let mut ctx: GLXContext = std::ptr::null_mut();
            if has("GLX_ARB_create_context_profile")
                && let Some(f) = proc("glXCreateContextAttribsARB")
            {
                let create: CreateContextAttribs = std::mem::transmute(f);
                let a = [
                    GLX_CONTEXT_MAJOR_VERSION_ARB,
                    3,
                    GLX_CONTEXT_MINOR_VERSION_ARB,
                    3,
                    GLX_CONTEXT_PROFILE_MASK_ARB,
                    GLX_CONTEXT_CORE_PROFILE_BIT_ARB,
                    0,
                ];
                ctx = create(dpy, win_config, std::ptr::null_mut(), 1, a.as_ptr());
                (xlib.XSync)(dpy, 0);
                core = !ctx.is_null() && XERR.load(Ordering::Relaxed) == 0;
            }
            if !core {
                XERR.store(0, Ordering::Relaxed);
                ctx = (glx.glXCreateNewContext)(dpy, win_config, GLX_RGBA_TYPE, std::ptr::null_mut(), 1);
                (xlib.XSync)(dpy, 0);
            }
            if ctx.is_null() {
                return close("can't create a GL context");
            }
            // A context can't be made current without a drawable: the real one
            // (the overlay) comes in `attach`. GL objects are created there too.
            Ok(Gl {
                xlib,
                glx,
                dpy,
                ctx,
                gl: None,
                core,
                vao: None,
                bind_tex,
                release_tex,
                formats,
                swap_ext,
                swap_mesa,
            })
        }
    }

    /// Makes the context current on the overlay and creates the GL objects.
    fn attach(&mut self, overlay: Window, vsync: bool) -> Result<(Program, glow::Buffer), String> {
        // SAFETY: dpy/ctx are valid; overlay exists (round trip done by caller).
        unsafe {
            XERR.store(0, Ordering::Relaxed);
            if (self.glx.glXMakeCurrent)(self.dpy, overlay as c_ulong, self.ctx) == 0 {
                return Err(gl_err("glXMakeCurrent failed"));
            }
            (self.xlib.XSync)(self.dpy, 0);
            if XERR.load(Ordering::Relaxed) != 0 {
                return Err(gl_err("the overlay window doesn't match the GL config"));
            }
            let interval = vsync as c_int;
            if let Some(f) = self.swap_ext {
                f(self.dpy, overlay as c_ulong, interval);
            } else if let Some(f) = self.swap_mesa {
                f(interval as c_uint);
            }
            let glx = &self.glx;
            self.gl = Some(glow::Context::from_loader_function_cstr(|s| {
                (glx.glXGetProcAddress)(s.as_ptr() as *const u8).map_or(std::ptr::null(), |f| f as *const c_void)
            }));
            let core = self.core;
            let gl = self.gl.as_ref().unwrap();
            let (vs, fs) = if core { (VS_330, FS_330) } else { (VS_110, FS_110) };
            let prog = gl.create_program().map_err(|e| gl_err(&e))?;
            for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
                let s = gl.create_shader(kind).map_err(|e| gl_err(&e))?;
                gl.shader_source(s, src);
                gl.compile_shader(s);
                if !gl.get_shader_compile_status(s) {
                    return Err(gl_err(&format!("shader: {}", gl.get_shader_info_log(s))));
                }
                gl.attach_shader(prog, s);
                gl.delete_shader(s);
            }
            gl.bind_attrib_location(prog, 0, "p");
            gl.link_program(prog);
            if !gl.get_program_link_status(prog) {
                return Err(gl_err(&format!("link: {}", gl.get_program_info_log(prog))));
            }
            gl.use_program(Some(prog));
            let u = |n: &str| gl.get_uniform_location(prog, n);
            if let Some(t) = u("tex") {
                gl.uniform_1_i32(Some(&t), 0);
            }
            let program = Program {
                prog,
                rect: u("rect"),
                screen: u("screen"),
                flip: u("flip"),
                opaque: u("opaque"),
                alpha: u("alpha"),
                size: u("size"),
                radius: u("radius"),
                border: u("border"),
                shadow: u("shadow"),
            };
            if core {
                let v = gl.create_vertex_array().map_err(|e| gl_err(&e))?;
                gl.bind_vertex_array(Some(v));
                self.vao = Some(v);
            }
            let vbo = gl.create_buffer().map_err(|e| gl_err(&e))?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let quad: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];
            let bytes: Vec<u8> = quad.iter().flat_map(|f| f.to_ne_bytes()).collect();
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
            Ok((program, vbo))
        }
    }
}

/// How far shadows reach, pixels.
const SHADOW: f32 = 28.0;

const VS_330: &str = "#version 330 core
layout(location = 0) in vec2 p;
uniform vec4 rect;
uniform vec2 screen;
uniform float flip;
out vec2 uv;
out vec2 pos;
void main() {
    vec2 px = rect.xy + p * rect.zw;
    gl_Position = vec4(px.x / screen.x * 2.0 - 1.0, 1.0 - px.y / screen.y * 2.0, 0.0, 1.0);
    uv = vec2(p.x, mix(p.y, 1.0 - p.y, flip));
    pos = p;
}";

const FS_330: &str = "#version 330 core
in vec2 uv;
in vec2 pos;
uniform sampler2D tex;
uniform float opaque;
uniform float alpha;
uniform vec2 size;
uniform float radius;
uniform float border;
uniform float shadow;
out vec4 color;
void main() {
    vec2 at = pos * (size + 2.0 * shadow);
    // signed distance to the rounded outline of the window
    vec2 q = abs(at - shadow - size * 0.5) - size * 0.5 + radius;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    if (shadow > 0.0) {
        float k = clamp(1.0 - max(d, 0.0) / shadow, 0.0, 1.0);
        color = vec4(0.0, 0.0, 0.0, 0.42 * k * k * k);
        return;
    }
    vec4 c = texture(tex, uv);
    if (radius > 0.0) {
        // the X border has square corners: draw it along the rounded edge
        float ring = clamp(d + border + 0.5, 0.0, 1.0) * step(0.5, border);
        c = mix(c, vec4(texture(tex, vec2(0.5, 0.5 * border / size.y)).rgb, 1.0), ring);
    }
    if (opaque > 0.5) c.a = 1.0;
    if (radius > 0.0) c *= clamp(0.5 - d, 0.0, 1.0);
    color = c * alpha;
}";

const VS_110: &str = "#version 110
attribute vec2 p;
uniform vec4 rect;
uniform vec2 screen;
uniform float flip;
varying vec2 uv;
varying vec2 pos;
void main() {
    vec2 px = rect.xy + p * rect.zw;
    gl_Position = vec4(px.x / screen.x * 2.0 - 1.0, 1.0 - px.y / screen.y * 2.0, 0.0, 1.0);
    uv = vec2(p.x, mix(p.y, 1.0 - p.y, flip));
    pos = p;
}";

const FS_110: &str = "#version 110
varying vec2 uv;
varying vec2 pos;
uniform sampler2D tex;
uniform float opaque;
uniform float alpha;
uniform vec2 size;
uniform float radius;
uniform float border;
uniform float shadow;
void main() {
    vec2 at = pos * (size + 2.0 * shadow);
    // signed distance to the rounded outline of the window
    vec2 q = abs(at - shadow - size * 0.5) - size * 0.5 + radius;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    if (shadow > 0.0) {
        float k = clamp(1.0 - max(d, 0.0) / shadow, 0.0, 1.0);
        gl_FragColor = vec4(0.0, 0.0, 0.0, 0.42 * k * k * k);
        return;
    }
    vec4 c = texture2D(tex, uv);
    if (radius > 0.0) {
        // the X border has square corners: draw it along the rounded edge
        float ring = clamp(d + border + 0.5, 0.0, 1.0) * step(0.5, border);
        c = mix(c, vec4(texture2D(tex, vec2(0.5, 0.5 * border / size.y)).rgb, 1.0), ring);
    }
    if (opaque > 0.5) c.a = 1.0;
    if (radius > 0.0) c *= clamp(0.5 - d, 0.0, 1.0);
    gl_FragColor = c * alpha;
}";

/// Moves `w` directly above `above` (to the bottom for NONE; to the top if
/// `above` is unknown), as a ConfigureNotify's `above_sibling` describes.
fn restack(order: &mut Vec<Window>, w: Window, above: Window) {
    order.retain(|&x| x != w);
    let at = if above == NONE { 0 } else { order.iter().position(|&x| x == above).map_or(order.len(), |i| i + 1) };
    order.insert(at, w);
}

/// A compositor running on its own thread, with its own X connections.
///
/// The thread owns everything: an x11rb connection that watches the root's
/// children (any number of clients may select SubstructureNotify on the root)
/// and an Xlib connection for GLX. So a VSync'd `glXSwapBuffers`, which can
/// block for a whole refresh, only ever stalls this thread, never the WM's
/// input and window handling. If the thread dies its connection closes and the
/// X server un-redirects every window by itself.
pub struct Handle {
    stop: Arc<AtomicBool>,
    /// Write end of a pipe the thread polls, to wake it up for `stop`.
    wake: c_int,
    thread: Option<std::thread::JoinHandle<()>>,
    pub renderer: String,
    frames: Arc<AtomicU64>,
}

impl Handle {
    pub fn spawn(opts: Options, bg: u32) -> Result<Handle, String> {
        let mut fds = [0 as c_int; 2];
        // SAFETY: fds has room for two descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(gl_err("pipe2 failed"));
        }
        let (rd, wr) = (fds[0], fds[1]);
        let stop = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(AtomicU64::new(0));
        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        let (stop2, frames2) = (stop.clone(), frames.clone());
        let thread = std::thread::Builder::new()
            .name("mlcde-compositor".into())
            .spawn(move || run_thread(opts, bg, rd, stop2, frames2, tx))
            .map_err(|e| gl_err(&format!("can't start a thread: {e}")))?;
        let close = |t: std::thread::JoinHandle<()>| {
            let _ = t.join();
            // SAFETY: our own descriptors.
            unsafe {
                libc::close(rd);
                libc::close(wr);
            }
        };
        match rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(Ok(renderer)) => Ok(Handle { stop, wake: wr, thread: Some(thread), renderer, frames }),
            Ok(Err(e)) => {
                close(thread);
                Err(e)
            }
            Err(_) => {
                // Hung in the driver: tell it to stop and don't wait for it.
                stop.store(true, Ordering::Relaxed);
                Err(gl_err("GL setup timed out"))
            }
        }
    }

    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // SAFETY: writing one byte to our own pipe.
        unsafe { libc::write(self.wake, [1u8].as_ptr() as *const c_void, 1) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // SAFETY: our own descriptor; the thread closed the read end.
        unsafe { libc::close(self.wake) };
    }
}

fn run_thread(
    opts: Options,
    bg: u32,
    wake: c_int,
    stop: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    tx: std::sync::mpsc::Sender<Result<String, String>>,
) {
    use std::os::fd::AsRawFd;
    // a stack overflow in here still reaches the crash handler
    let _alt = crate::log::alt_stack();
    let setup = || -> Result<(RustConnection, Compositor), String> {
        let (conn, screen_num) = RustConnection::connect(None).map_err(|e| gl_err(&e.to_string()))?;
        let screen = conn.setup().roots[screen_num].clone();
        // Watch the root's children before Compositor::start lists them, so no
        // window slips between the listing and the first event.
        conn.change_window_attributes(
            screen.root,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::SUBSTRUCTURE_NOTIFY | EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        )
        .map_err(cerr)?;
        let owner = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_window(
            0,
            owner,
            screen.root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().override_redirect(1),
        )
        .map_err(cerr)?;
        let c = Compositor::start(&conn, screen_num, owner, screen.root_visual, &opts)?;
        Ok((conn, c))
    };
    let (conn, mut c) = match setup() {
        Ok(x) => x,
        Err(e) => {
            let _ = tx.send(Err(e));
            // SAFETY: our own descriptor.
            unsafe { libc::close(wake) };
            return;
        }
    };
    let _ = tx.send(Ok(c.renderer.clone()));
    // GL setup (shader compiles) frees a lot of scratch memory: give it back.
    crate::draw::trim_heap();
    let xfd = conn.stream().as_raw_fd();
    while !stop.load(Ordering::Relaxed) {
        loop {
            match conn.poll_for_event() {
                Ok(Some(ev)) => c.handle_event(&conn, &ev),
                Ok(None) => break,
                Err(_) => {
                    stop.store(true, Ordering::Relaxed); // X connection gone
                    break;
                }
            }
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        c.paint(&conn, bg);
        frames.store(c.frames, Ordering::Relaxed);
        let _ = conn.flush();
        // paint() may have read events while waiting for replies
        if c.dirty {
            continue;
        }
        if let Ok(Some(ev)) = conn.poll_for_event() {
            c.handle_event(&conn, &ev);
            continue;
        }
        let mut fds = [
            libc::pollfd { fd: xfd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: fds is a valid array of two pollfds.
        unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
    }
    c.stop(&conn);
    // SAFETY: our own descriptor.
    unsafe { libc::close(wake) };
}

/// Compositor state kept by the WM across start/stop/suspend.
#[derive(Default)]
pub struct State {
    /// The compositor's process (#38): see `comp_proc`.
    pub active: Option<crate::comp_proc::Child>,
    /// Stopped because a fullscreen window covers the screen.
    pub suspended: bool,
    /// The last start error (logged once per configuration).
    pub error: Option<String>,
    /// Options (and desktop colour) the running compositor was started with.
    pub started_with: Option<(Options, u32)>,
}

impl Core {
    fn comp_options(&self) -> Options {
        let c = &self.cfg.compositor;
        Options {
            vsync: c.vsync,
            unredirect_fullscreen: c.unredirect_fullscreen,
            radius: c.corner_radius,
            shadows: c.shadows,
        }
    }

    /// Starts, stops or suspends the compositor to match the config and the
    /// screen. Called once per main-loop turn; never blocks on painting.
    pub fn comp_update(&mut self) {
        let want = self.cfg.compositor.backend == crate::config::Backend::Gl;
        let opts = self.comp_options();
        let bg = self.cfg.background.unwrap_or(0);
        let key = (opts.clone(), bg);
        let may_start = self.comp_supervise();
        // config changed under a running compositor: restart it
        if self.comp.active.is_some() && (!want || self.comp.started_with.as_ref() != Some(&key)) {
            self.comp_stop();
            self.comp.suspended = false;
        }
        if !want {
            self.comp.error = None;
            self.comp_sup.reset();
            self.comp.suspended = false;
            return;
        }
        // fullscreen or _NET_WM_BYPASS_COMPOSITOR: see `comp_bypassed`
        let cover = self.comp_bypassed(opts.unredirect_fullscreen);
        if self.comp.active.is_some() {
            if cover {
                crate::log::info!("compositor", "suspending: a fullscreen window covers a monitor");
                self.comp_stop();
                self.comp.suspended = true;
            }
            return;
        }
        if self.comp.suspended {
            if cover {
                return;
            }
            self.comp.suspended = false;
            crate::log::info!("compositor", "resuming: no fullscreen window any more");
        }
        if self.comp.error.is_some() || !may_start {
            return; // failed with this config already, or waiting to restart after a crash
        }
        match crate::comp_proc::Child::spawn(&opts, bg, self.shots.waker()) {
            Ok(h) => {
                crate::log::info!("compositor", "starting (pid {})", h.pid);
                self.comp.active = Some(h);
                self.comp.started_with = Some(key);
                self.thumbs.external_redirect = true;
                self.notes.dirty = true; // it rounds popups from now on
            }
            Err(e) => {
                self.report_error(format!("{e}; running without a compositor"));
                self.comp.error = Some(e);
            }
        }
    }

    pub fn comp_stop(&mut self) {
        if let Some(h) = self.comp.active.take() {
            h.stop();
            self.comp.started_with = None;
            self.thumbs.external_redirect = false;
            self.notes.dirty = true;
            crate::log::info!("compositor", "off");
        }
    }

    /// A short description for `de.compositor.info()`.
    pub fn comp_info(&self) -> (bool, Option<String>, u64, Option<String>) {
        match &self.comp.active {
            Some(h) => (true, h.renderer(), h.frames(), None),
            None => (false, None, 0, self.comp.error.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restack_follows_above_sibling() {
        let mut o = vec![1, 2, 3, 4];
        restack(&mut o, 1, 3); // 1 directly above 3
        assert_eq!(o, vec![2, 3, 1, 4]);
        restack(&mut o, 4, NONE); // to the bottom
        assert_eq!(o, vec![4, 2, 3, 1]);
        restack(&mut o, 2, 99); // unknown sibling: on top
        assert_eq!(o, vec![4, 3, 1, 2]);
        restack(&mut o, 3, 3); // above itself (already removed): on top
        assert_eq!(o, vec![4, 1, 2, 3]);
    }
}
