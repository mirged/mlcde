//! Window thumbnails for the zoom view, without a compositor.
//!
//! While the zoom view is open the root's children are redirected with
//! XComposite (`Automatic`: the server still paints the screen itself), so
//! every mapped window, including those parked off-screen, keeps its
//! contents in a pixmap. A thumbnail is that pixmap scaled down on the server
//! with an XRender transform and read back with one small GetImage.

use std::collections::HashMap;
use std::time::Instant;

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::render::{self, ConnectionExt as _, PictOp, Pictformat};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

pub struct Thumb {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
    pub at: Instant,
}

#[derive(Default)]
pub struct Thumbs {
    pub available: bool,
    formats: HashMap<Visualid, Pictformat>,
    /// Format for pixmaps of the root depth (our scratch target).
    root_format: Pictformat,
    root_depth: u8,
    root_bpp32: bool,
    /// The compositor keeps every window redirected: don't touch redirection.
    pub external_redirect: bool,
}

/// 16.16 fixed point, as XRender transforms want it.
fn fixed(v: f64) -> render::Fixed {
    (v * 65536.0).round() as i32
}

impl Thumbs {
    pub fn probe(conn: &RustConnection, screen: &Screen) -> Thumbs {
        let mut t = Thumbs { root_depth: screen.root_depth, ..Default::default() };
        let have = |name: &'static str| conn.extension_information(name).ok().flatten().is_some();
        if !have(composite::X11_EXTENSION_NAME) || !have(render::X11_EXTENSION_NAME) {
            return t;
        }
        let comp_ok = conn
            .composite_query_version(0, 4)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.major_version > 0 || r.minor_version >= 2);
        let render_ok = conn
            .render_query_version(0, 11)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.major_version > 0 || r.minor_version >= 6);
        let Some(formats) = conn.render_query_pict_formats().ok().and_then(|c| c.reply().ok()) else { return t };
        if !comp_ok || !render_ok {
            return t;
        }
        for s in &formats.screens {
            for d in &s.depths {
                for v in &d.visuals {
                    t.formats.insert(v.visual, v.format);
                }
            }
        }
        let Some(&rf) = t.formats.get(&screen.root_visual) else { return t };
        t.root_format = rf;
        t.root_bpp32 =
            conn.setup().pixmap_formats.iter().any(|f| f.depth == screen.root_depth && f.bits_per_pixel == 32);
        t.available = t.root_bpp32;
        t
    }

    /// The RENDER format of root-depth pixmaps, if RENDER is usable.
    pub fn root_picture_format(&self) -> Option<Pictformat> {
        (self.root_format != 0).then_some(self.root_format)
    }

    pub fn redirect(&self, conn: &RustConnection, root: Window, on: bool) {
        if !self.available || self.external_redirect {
            return;
        }
        let _ = if on {
            conn.composite_redirect_subwindows(root, composite::Redirect::AUTOMATIC)
        } else {
            conn.composite_unredirect_subwindows(root, composite::Redirect::AUTOMATIC)
        };
    }

    /// Captures `win` (whose outer size, borders included, is `ow`×`oh`)
    /// scaled to `tw`×`th`. Returns None if the window has no contents yet
    /// (unmapped, or all black because it hasn't repainted since redirection).
    pub fn capture(
        &self,
        conn: &RustConnection,
        root: Window,
        win: Window,
        (ow, oh): (i32, i32),
        (tw, th): (usize, usize),
    ) -> Option<Thumb> {
        if !self.available || tw == 0 || th == 0 || ow <= 0 || oh <= 0 {
            return None;
        }
        let tw = tw.min(ow as usize).min(2048);
        let th = th.min(oh as usize).min(2048);
        let attrs = conn.get_window_attributes(win).ok()?.reply().ok()?;
        if attrs.map_state != MapState::VIEWABLE {
            return None;
        }
        let fmt = *self.formats.get(&attrs.visual)?;
        let (wpix, src, dpix, dst) =
            (conn.generate_id().ok()?, conn.generate_id().ok()?, conn.generate_id().ok()?, conn.generate_id().ok()?);
        let _ = conn.composite_name_window_pixmap(win, wpix);
        let _ = conn.render_create_picture(src, wpix, fmt, &Default::default());
        let (sx, sy) = (ow as f64 / tw as f64, oh as f64 / th as f64);
        let t = render::Transform {
            matrix11: fixed(sx),
            matrix12: 0,
            matrix13: 0,
            matrix21: 0,
            matrix22: fixed(sy),
            matrix23: 0,
            matrix31: 0,
            matrix32: 0,
            matrix33: fixed(1.0),
        };
        let _ = conn.render_set_picture_transform(src, t);
        let filter: &[u8] = if sx > 1.5 || sy > 1.5 { b"good" } else { b"bilinear" };
        let _ = conn.render_set_picture_filter(src, filter, &[]);
        let _ = conn.create_pixmap(self.root_depth, dpix, root, tw as u16, th as u16);
        let _ = conn.render_create_picture(dst, dpix, self.root_format, &Default::default());
        let _ = conn.render_composite(PictOp::SRC, src, x11rb::NONE, dst, 0, 0, 0, 0, 0, 0, tw as u16, th as u16);
        let img = conn.get_image(ImageFormat::Z_PIXMAP, dpix, 0, 0, tw as u16, th as u16, !0).ok()?.reply();
        let _ = conn.render_free_picture(src);
        let _ = conn.render_free_picture(dst);
        let _ = conn.free_pixmap(wpix);
        let _ = conn.free_pixmap(dpix);
        let img = img.ok()?;
        if img.data.len() < tw * th * 4 {
            return None;
        }
        let px: Vec<u32> = img
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .take(tw * th)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], 0]))
            .collect();
        if px.iter().all(|&p| p == 0) {
            return None;
        }
        Some(Thumb { w: tw, h: th, px, at: Instant::now() })
    }
}
