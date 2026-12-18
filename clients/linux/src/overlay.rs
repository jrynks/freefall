//! Phase 4: the click-through screen overlay. One override-redirect,
//! depth-32 ARGB window over the whole screen (the X root window, so every
//! monitor on X11 and XWayland), drawn with a small software rasterizer and
//! uploaded with `XPutImage`. An empty input shape makes every click pass
//! through to what is underneath; the window never takes focus.
//!
//! The session owns which drawings exist and when they expire (core
//! `session.rs`); this backend only paints the set it is handed. The
//! geometry below is pure, so it is tested on any OS; only `X11Overlay`
//! touches the server.

use freefall_client_core::backend::{InkItem, InkShape, Overlay};
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, ChangeGCAux, ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, ImageFormat, StackMode,
    Window,
};
use x11rb::rust_connection::RustConnection;

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("overlay: {err}")
}

/// The default drawing colour: FreeFall's canopy blue, fully opaque.
pub const DEFAULT_COLOR: [u8; 4] = [0x42, 0x85, 0xff, 0xff];
/// A highlight fill is a wash of its border colour, not a solid block.
const FILL_ALPHA: u8 = 56;
const LINE_WIDTH: f64 = 3.0;

/// `#RRGGBB`, `#RRGGBBAA`, or a name from the brain's palette. None falls
/// back to the default; an unknown string is the default too (the brain
/// validates colours before sending).
pub fn parse_color(name: Option<&str>) -> [u8; 4] {
    let named = |n: &str| -> Option<[u8; 4]> {
        Some(match n {
            "red" => [0xe5, 0x3e, 0x3e, 0xff],
            "orange" => [0xdd, 0x6b, 0x20, 0xff],
            "yellow" => [0xd6, 0x9e, 0x00, 0xff],
            "green" => [0x38, 0xa1, 0x4b, 0xff],
            "mint" => [0x38, 0xb2, 0xa1, 0xff],
            "teal" => [0x31, 0x97, 0x8e, 0xff],
            "cyan" => [0x0b, 0xc5, 0xea, 0xff],
            "blue" => [0x42, 0x85, 0xff, 0xff],
            "indigo" => [0x5a, 0x67, 0xd6, 0xff],
            "purple" => [0x80, 0x5a, 0xd6, 0xff],
            "pink" => [0xd6, 0x5a, 0xa8, 0xff],
            "brown" => [0x8b, 0x5e, 0x3c, 0xff],
            "gray" | "grey" => [0x9e, 0x9e, 0x9e, 0xff],
            "white" => [0xff, 0xff, 0xff, 0xff],
            "black" => [0x00, 0x00, 0x00, 0xff],
            _ => return None,
        })
    };
    match name.and_then(|n| {
        let n = n.trim();
        named(n).or_else(|| match n.strip_prefix('#') {
            Some(hex) if hex.len() == 6 => Some([
                u8::from_str_radix(&hex[0..2], 16).ok()?,
                u8::from_str_radix(&hex[2..4], 16).ok()?,
                u8::from_str_radix(&hex[4..6], 16).ok()?,
                0xff,
            ]),
            Some(hex) if hex.len() == 8 => Some([
                u8::from_str_radix(&hex[0..2], 16).ok()?,
                u8::from_str_radix(&hex[2..4], 16).ok()?,
                u8::from_str_radix(&hex[4..6], 16).ok()?,
                u8::from_str_radix(&hex[6..8], 16).ok()?,
            ]),
            _ => None,
        })
    }) {
        Some(c) => c,
        None => DEFAULT_COLOR,
    }
}

/// One ARGB canvas in the server's pixel layout, with alpha blending.
pub struct Argb {
    pub width: usize,
    pub height: usize,
    /// Packed pixels, one u32 per pixel in host order; `to_bytes` packs with
    /// the visual's masks when uploading.
    pub px: Vec<u32>,
    pub red_shift: u32,
    pub green_shift: u32,
    pub blue_shift: u32,
    pub alpha_shift: u32,
}

impl Argb {
    pub fn new(width: usize, height: usize, red_mask: u32, green_mask: u32, blue_mask: u32) -> Argb {
        let shift = |m: u32| if m == 0 { 0 } else { m.trailing_zeros() };
        // The alpha byte is the first 8 bits none of the colour masks use:
        // the top byte when it is free (the standard ARGB layout), else the
        // lowest free one.
        let free = !(red_mask | green_mask | blue_mask) & 0xffff_ffff;
        let alpha_shift = if free & 0xff00_0000 != 0 {
            24
        } else if free != 0 {
            free.trailing_zeros()
        } else {
            24
        };
        Argb {
            width,
            height,
            px: vec![0; width * height],
            red_shift: shift(red_mask),
            green_shift: shift(green_mask),
            blue_shift: shift(blue_mask),
            alpha_shift,
        }
    }

    fn blend(&mut self, x: i64, y: i64, [r, g, b, a]: [u8; 4]) {
        if a == 0 || x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return;
        }
        let i = y as usize * self.width + x as usize;
        if a == 0xff {
            self.px[i] = ((r as u32) << self.red_shift)
                | ((g as u32) << self.green_shift)
                | ((b as u32) << self.blue_shift)
                | ((a as u32) << self.alpha_shift);
            return;
        }
        // X ARGB pixels are straight (not premultiplied) alpha, and the
        // overlay starts transparent, so the source colour wins and its
        // alpha composites over whatever is under.
        let sa = a as u32;
        let da = (self.px[i] >> self.alpha_shift) & 0xff;
        let out_a = sa + da * (255 - sa) / 255;
        self.px[i] = ((r as u32) << self.red_shift)
            | ((g as u32) << self.green_shift)
            | ((b as u32) << self.blue_shift)
            | (out_a << self.alpha_shift);
    }

    /// Little-endian bytes for `XPutImage` (ZPixmap, 32 bpp): every channel
    /// placed by its mask, in the server's byte order for depth 32.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.px.len() * 4);
        for &p in &self.px {
            let r = ((p >> self.red_shift) & 0xff) as u8;
            let g = ((p >> self.green_shift) & 0xff) as u8;
            let b = ((p >> self.blue_shift) & 0xff) as u8;
            let a = ((p >> self.alpha_shift) & 0xff) as u8;
            // Standard ARGB visual on a little-endian server is stored BGRA.
            out.extend_from_slice(&[b, g, r, a]);
        }
        out
    }

    /// A filled disc of radius `r` (>= 0.5) centred at a fractional point.
    fn disk(&mut self, cx: f64, cy: f64, r: f64, color: [u8; 4]) {
        let ri = r.ceil() as i64;
        let ci = cx.floor() as i64;
        let cj = cy.floor() as i64;
        // `j` walks the y axis around `cy` and `k` walks the x axis around
        // `cx`; they were swapped, which silently emptied every disc whose
        // centre sat far from the x=y diagonal (e.g. the status badge dot).
        for j in cj - ri..=cj + ri {
            for k in ci - ri..=ci + ri {
                let dx = k as f64 + 0.5 - cx;
                let dy = j as f64 + 0.5 - cy;
                if dx * dx + dy * dy <= r * r + r * 0.5 {
                    self.blend(k, j, color);
                }
            }
        }
    }

    /// A line of the given width, anti-aliased by supersampling stamps.
    pub fn line(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, width: f64, color: [u8; 4]) {
        let len = ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
        let steps = (len * 2.0).ceil().max(1.0) as usize;
        let r = (width / 2.0).max(0.5);
        for s in 0..=steps {
            let t = s as f64 / steps as f64;
            self.disk(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t, r, color);
        }
    }

    /// A circle outline of radius `r`.
    pub fn circle(&mut self, cx: f64, cy: f64, r: f64, width: f64, color: [u8; 4]) {
        let steps = ((2.0 * std::f64::consts::PI * r.max(1.0)) * 2.0).ceil() as usize;
        for s in 0..steps {
            let a = 2.0 * std::f64::consts::PI * s as f64 / steps as f64;
            self.disk(cx + r * a.cos(), cy + r * a.sin(), (width / 2.0).max(0.5), color);
        }
    }

    /// A rectangle outline.
    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64, width: f64, color: [u8; 4]) {
        let (x2, y2) = (x + w, y + h);
        self.line(x, y, x2, y, width, color);
        self.line(x2, y, x2, y2, width, color);
        self.line(x2, y2, x, y2, width, color);
        self.line(x, y2, x, y, width, color);
    }

    /// A rectangle wash: a translucent fill plus its outline.
    pub fn wash(&mut self, x: f64, y: f64, w: f64, h: f64, color: [u8; 4]) {
        let fill = [color[0], color[1], color[2], FILL_ALPHA];
        let x0 = x.floor().max(0.0) as usize;
        let y0 = y.floor().max(0.0) as usize;
        let x1 = (x + w).ceil().min(self.width as f64) as usize;
        let y1 = (y + h).ceil().min(self.height as f64) as usize;
        for j in y0..y1 {
            for k in x0..x1 {
                self.blend(k as i64, j as i64, fill);
            }
        }
        self.rect(x, y, w, h, LINE_WIDTH, color);
    }

    /// An arrow: a shaft that stops short of the head plus a chevron head.
    pub fn arrow(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, width: f64, color: [u8; 4]) {
        let dx = x2 - x1;
        let dy = y2 - y1;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1.0 {
            return;
        }
        let head = (width * 4.0 + 8.0).min(len * 0.4);
        let ux = dx / len;
        let uy = dy / len;
        // The shaft stops at the head so the chevron reads as an arrow.
        self.line(x1, y1, x2 - ux * head * 0.75, y2 - uy * head * 0.75, width, color);
        let ang = std::f64::consts::FRAC_PI_6; // 30 degrees
        for side in [1.0, -1.0] {
            let a = side * ang;
            let hx = x2 - head * (ux * a.cos() - uy * a.sin());
            let hy = y2 - head * (ux * a.sin() + uy * a.cos());
            self.line(x2, y2, hx, hy, width, color);
        }
    }
}

/// Paint one drawing (frame pixels) onto `argb`, scaled by `sx`/`sy`.
pub fn paint(argb: &mut Argb, item: &InkItem, _frame_size: [u32; 2], sx: f64, sy: f64) {
    let color = parse_color(item.color.as_deref());
    // `sx`/`sy` already carry the frame-to-window scale; dividing by the
    // frame size again landed shapes at the square of the offset whenever
    // the frame was smaller than the screen (e.g. --max-width).
    let map = |x: f64, y: f64| (x * sx, y * sy);
    // The outline width in window pixels: `width=` from the draw line, else
    // the default, scaled like every other distance.
    let lw = item.width.unwrap_or(LINE_WIDTH).max(1.0) * ((sx + sy) / 2.0);
    match &item.shape {
        InkShape::Circle { cx, cy, r } => {
            let (x, y) = map(*cx, *cy);
            let rr = r * sx;
            argb.circle(x, y, rr.max(1.0), lw, color);
        }
        InkShape::Ellipse { x, y, w, h } => {
            let (cx, cy) = map(*x + *w / 2.0, *y + *h / 2.0);
            let (a, b) = ((*w / 2.0) * sx, (*h / 2.0) * sy);
            // A parametric ellipse stamped with the same discs as a circle.
            let steps = (2.0 * std::f64::consts::PI * (a.max(b))).ceil().max(24.0) as usize;
            let mut px = cx + a;
            let mut py = cy;
            for s in 1..=steps {
                let t = 2.0 * std::f64::consts::PI * s as f64 / steps as f64;
                let nx = cx + a * t.cos();
                let ny = cy + b * t.sin();
                argb.line(px, py, nx, ny, lw, color);
                px = nx;
                py = ny;
            }
        }
        InkShape::Rect { x, y, w, h } => {
            let (x0, y0) = map(*x, *y);
            let (x1, y1) = map(*x + *w, *y + *h);
            argb.wash(x0, y0, x1 - x0, y1 - y0, color);
        }
        InkShape::Line { x1, y1, x2, y2 } => {
            let (ax, ay) = map(*x1, *y1);
            let (bx, by) = map(*x2, *y2);
            argb.line(ax, ay, bx, by, lw, color);
        }
        InkShape::Polyline { points } => {
            for w in points.windows(2) {
                let (ax, ay) = map(w[0][0], w[0][1]);
                let (bx, by) = map(w[1][0], w[1][1]);
                argb.line(ax, ay, bx, by, lw, color);
            }
        }
        InkShape::Arrow { x1, y1, x2, y2 } => {
            let (ax, ay) = map(*x1, *y1);
            let (bx, by) = map(*x2, *y2);
            argb.arrow(ax, ay, bx, by, lw, color);
        }
        InkShape::Text { .. } => {
            // Text goes through the server's font after the upload; nothing here.
        }
    }
}

/// The real overlay: one ARGB override-redirect window over the root.
pub struct X11Overlay {
    conn: RustConnection,
    screen: usize,
    window: Window,
    gc: u32,
    width: u16,
    height: u16,
    red_mask: u32,
    green_mask: u32,
    blue_mask: u32,
    /// Text pixels per colour, so one alloc per colour instead of per draw.
    text_colors: Vec<([u8; 3], u32)>,
}

impl X11Overlay {
    /// The window, click-through and mapped, over the whole screen.
    pub fn connect() -> Result<X11Overlay, String> {
        let (conn, screen) = RustConnection::connect(None).map_err(e)?;
        let root_info = &conn.setup().roots[screen];
        let root = root_info.root;
        let (width, height) = (root_info.width_in_pixels, root_info.height_in_pixels);
        // A 32-bit TrueColor visual whose masks leave room for alpha.
        let (visual_id, red_mask, green_mask, blue_mask) = conn
            .setup()
            .roots[screen]
            .allowed_depths
            .iter()
            .find(|d| d.depth == 32)
            .and_then(|d| {
                d.visuals.iter().find(|v| {
                    v.red_mask == 0x00ff_0000 && v.green_mask == 0x0000_ff00 && v.blue_mask == 0x0000_00ff
                })
            })
            .map(|v| (v.visual_id, v.red_mask, v.green_mask, v.blue_mask))
            .ok_or("no 32-bit ARGB visual: the overlay needs one to stay click-through")?;
        // A window whose depth differs from its parent's must bring its own
        // colormap and set a border pixel, or Xorg answers CreateWindow with
        // BadMatch (dix/window.c: the CWColormap and CWBorderPixel rules).
        let colormap = conn.generate_id().map_err(e)?;
        conn.create_colormap(xproto::ColormapAlloc::NONE, colormap, root, visual_id)
            .map_err(e)?
            .check()
            .map_err(e)?;
        let window = conn.generate_id().map_err(e)?;
        conn.create_window(
            32,
            window,
            root,
            0,
            0,
            width,
            height,
            0,
            xproto::WindowClass::INPUT_OUTPUT,
            visual_id,
            &CreateWindowAux::new()
                .override_redirect(1u32)
                .background_pixel(0)
                .border_pixel(0)
                .colormap(colormap),
        )
        .map_err(e)?
        .check()
        .map_err(e)?;
        conn.map_window(window).map_err(e)?.check().map_err(e)?;
        // An empty input shape: every click and key passes through.
        conn.shape_rectangles(
            shape::SO::SET,
            shape::SK::INPUT,
            xproto::ClipOrdering::UNSORTED,
            window,
            0,
            0,
            &[],
        )
        .map_err(e)?
        .check()
        .map_err(e)?;
        conn.configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
            .map_err(e)?
            .check()
            .map_err(e)?;
        let gc = conn.generate_id().map_err(e)?;
        conn.create_gc(gc, window, &CreateGCAux::new())
            .map_err(e)?
            .check()
            .map_err(e)?;
        conn.flush().map_err(e)?;
        Ok(X11Overlay {
            conn,
            screen,
            window,
            gc,
            width,
            height,
            red_mask,
            green_mask,
            blue_mask,
            text_colors: Vec::new(),
        })
    }

    fn upload(&mut self, argb: &Argb) -> Result<(), String> {
        let bytes = argb.to_bytes();
        self.conn
            .put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                self.gc,
                self.width,
                self.height,
                0,
                0,
                0,
                32,
                &bytes,
            )
            .map_err(e)?
            .check()
            .map_err(e)?;
        Ok(())
    }

    fn text_pixel(&mut self, rgb: [u8; 3]) -> Result<u32, String> {
        if let Some((_, p)) = self.text_colors.iter().find(|(c, _)| *c == rgb) {
            return Ok(*p);
        }
        let cmap = self.conn.setup().roots[self.screen].default_colormap;
        let p = self
            .conn
            .alloc_color(
                cmap,
                (rgb[0] as u16) * 257,
                (rgb[1] as u16) * 257,
                (rgb[2] as u16) * 257,
            )
            .map_err(e)?
            .reply()
            .map_err(e)?
            .pixel;
        self.text_colors.push((rgb, p));
        Ok(p)
    }

    /// `text` items after the shape upload, with the server's fixed font.
    fn draw_text(&mut self, items: &[InkItem], frame_size: [u32; 2]) -> Result<(), String> {
        let (fw, fh) = (frame_size[0].max(1) as f64, frame_size[1].max(1) as f64);
        for item in items {
            let InkShape::Text { x, y, text } = &item.shape else { continue };
            let color = parse_color(item.color.as_deref());
            // A dark text on a light screen and back: pick the readable one.
            let rgb = [color[0], color[1], color[2]];
            let pixel = self.text_pixel(rgb)?;
            self.conn
                .change_gc(self.gc, &ChangeGCAux::new().foreground(pixel))
                .map_err(e)?
                .check()
                .map_err(e)?;
            let tx = (*x / fw * self.width as f64) as i16;
            let ty = (*y / fh * self.height as f64) as i16;
            self.conn
                .image_text8(self.window, self.gc, tx, ty, text.as_bytes())
                .map_err(e)?
                .check()
                .map_err(e)?;
        }
        Ok(())
    }
}

impl Overlay for X11Overlay {
    fn render(&mut self, items: &[InkItem], frame_size: [u32; 2]) -> Result<(), String> {
        let mut argb = Argb::new(
            self.width as usize,
            self.height as usize,
            self.red_mask,
            self.green_mask,
            self.blue_mask,
        );
        let (fw, fh) = (frame_size[0].max(1) as f64, frame_size[1].max(1) as f64);
        let (sx, sy) = (self.width as f64 / fw, self.height as f64 / fh);
        for item in items {
            paint(&mut argb, item, frame_size, sx, sy);
        }
        self.upload(&argb)?;
        self.draw_text(items, frame_size)?;
        // A window another app raised over the overlay goes back under it.
        self.conn
            .configure_window(self.window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
            .map_err(e)?;
        self.conn.flush().map_err(e)?;
        Ok(())
    }

    fn clear(&mut self) -> Result<(), String> {
        let argb = Argb::new(
            self.width as usize,
            self.height as usize,
            self.red_mask,
            self.green_mask,
            self.blue_mask,
        );
        self.upload(&argb)?;
        self.conn.flush().map_err(e)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::backend::InkItem;

    fn argb() -> Argb {
        Argb::new(64, 64, 0x00ff_0000, 0x0000_ff00, 0x0000_00ff)
    }

    #[test]
    fn colors_parse_and_default() {
        assert_eq!(parse_color(None), DEFAULT_COLOR);
        assert_eq!(parse_color(Some("#102030")), [0x10, 0x20, 0x30, 0xff]);
        assert_eq!(parse_color(Some("#10203040")), [0x10, 0x20, 0x30, 0x40]);
        assert_eq!(parse_color(Some("red")), [0xe5, 0x3e, 0x3e, 0xff]);
        assert_eq!(parse_color(Some("nonsense")), DEFAULT_COLOR);
    }

    #[test]
    fn blending_is_source_over_and_clips() {
        let mut a = argb();
        a.blend(2, 3, [0xff, 0x00, 0x00, 0x80]);
        let p = a.px[3 * 64 + 2];
        assert_eq!((p >> 16) & 0xff, 0xff); // red channel set
        assert_eq!((p >> 24) & 0xff, 0x80); // alpha kept
        a.blend(-1, 0, [1, 2, 3, 255]); // outside: dropped
        a.blend(0, 999, [1, 2, 3, 255]);
        assert_eq!(a.px[0], 0);
    }

    #[test]
    fn lines_and_shapes_touch_the_pixels_they_cover() {
        let mut a = argb();
        a.line(4.0, 32.0, 60.0, 32.0, 3.0, [10, 20, 30, 255]);
        assert!(a.px.iter().any(|&p| (p >> 16) & 0xff == 10), "the line drew");
        let mut b = argb();
        b.circle(32.0, 32.0, 20.0, 3.0, [10, 20, 30, 255]);
        assert!(b.px.iter().any(|&p| p != 0), "the circle drew");
        assert_eq!(b.px[32 * 64 + 32], 0, "the middle stays empty");
        let mut c = argb();
        c.arrow(8.0, 8.0, 50.0, 50.0, 3.0, [10, 20, 30, 255]);
        assert!(c.px.iter().any(|&p| p != 0), "the arrow drew");
        let mut d = argb();
        d.wash(10.0, 10.0, 20.0, 12.0, [1, 2, 3, 255]);
        let fill = d.px[15 * 64 + 18];
        assert_eq!((fill >> 24) & 0xff, FILL_ALPHA as u32, "the wash is translucent");
    }

    #[test]
    fn paint_scales_frame_pixels_to_the_window() {
        let mut a = Argb::new(128, 80, 0x00ff_0000, 0x0000_ff00, 0x0000_00ff);
        // A frame of 64x40 on a 128x80 window: every coordinate doubles.
        let item = InkItem {
            shape: InkShape::Rect {
                x: 16.0,
                y: 10.0,
                w: 20.0,
                h: 10.0,
            },
            color: None,
            width: None,
        };
        // `render` passes the frame-to-window scale (128/64 = 2 here).
        paint(&mut a, &item, [64, 40], 2.0, 2.0);
        // The wash covers doubled coordinates (32, 20) to (72, 40).
        assert_eq!((a.px[30 * 128 + 50] >> 24) & 0xff, FILL_ALPHA as u32);
        assert_eq!(a.px[5 * 128 + 5], 0, "outside the rect stays clear");
    }

    #[test]
    fn a_circle_off_the_diagonal_still_draws() {
        // Regression: the disc loop bounds used to be swapped (x range on
        // the y axis and vice versa), which emptied any circle whose centre
        // sat far from x=y — e.g. the status badge dot at the top right.
        let mut a = Argb::new(64, 64, 0x00ff_0000, 0x0000_ff00, 0x0000_00ff);
        let item = InkItem {
            shape: InkShape::Circle {
                cx: 40.0,
                cy: 8.0,
                r: 6.0,
            },
            color: Some("#f2a93b".to_string()),
            width: None,
        };
        paint(&mut a, &item, [64, 64], 1.0, 1.0);
        // The ring must paint pixels around the centre, not vanish.
        let near_centre = a.px
            [8 * 64 + 40..8 * 64 + 41]
            .iter()
            .chain(a.px[2 * 64 + 34..2 * 64 + 46].iter())
            .chain(a.px[14 * 64 + 34..14 * 64 + 46].iter())
            .any(|&p| p & 0x00ff_ffff != 0);
        assert!(near_centre, "the circle outline drew off the diagonal");
    }

    #[test]
    fn ellipse_line_and_polyline_paint() {
        let mut a = argb();
        let item = InkItem {
            shape: InkShape::Ellipse {
                x: 10.0,
                y: 10.0,
                w: 40.0,
                h: 20.0,
            },
            color: None,
            width: None,
        };
        paint(&mut a, &item, [64, 64], 1.0, 1.0);
        assert!(a.px.iter().any(|&p| p != 0), "the ellipse drew");
        let mut b = argb();
        let item = InkItem {
            shape: InkShape::Line {
                x1: 4.0,
                y1: 30.0,
                x2: 60.0,
                y2: 30.0,
            },
            color: None,
            width: Some(2.0),
        };
        paint(&mut b, &item, [64, 64], 1.0, 1.0);
        assert!(b.px.iter().any(|&p| p != 0), "the line drew");
        let mut c = argb();
        let item = InkItem {
            shape: InkShape::Polyline {
                points: vec![[5.0, 5.0], [20.0, 30.0], [40.0, 10.0]],
            },
            color: Some("#FFD60A66".to_string()),
            width: Some(6.0),
        };
        paint(&mut c, &item, [64, 64], 1.0, 1.0);
        assert!(
            c.px.iter().any(|&p| (p >> 24) & 0xff > 0),
            "the marker ink drew"
        );
    }

    #[test]
    fn put_image_bytes_follow_the_visual_masks() {
        let mut a = argb();
        a.blend(0, 0, [0x11, 0x22, 0x33, 0x44]);
        let bytes = a.to_bytes();
        // BGRX on little-endian, alpha in the fourth byte.
        assert_eq!(&bytes[0..4], &[0x33, 0x22, 0x11, 0x44]);
    }
}