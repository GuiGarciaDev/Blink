//! Smooth shapes and text shared by all of Blink's windows. Sizes are in 96-dpi units.
use std::cell::RefCell;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::HDC,
        },
    },
    core::{Result, w},
};
use windows_numerics::Vector2;

pub type Color = u32;
/// The "Graphite" palette: greys only, so red always means live. Every window takes its colours from here.
pub const BACK: Color = 0x161718;
pub const CARD: Color = 0x212224;
pub const INPUT: Color = 0x26282A;
pub const LINE: Color = 0x3B3D40;
/// Thin lines between rows.
pub const RULE: Color = 0x2A2B2E;
pub const TEXT: Color = 0xF4F4F5;
pub const MUTED: Color = 0x999BA0;
/// Less important than muted.
pub const FAINT: Color = 0x7F8186;
/// The main buttons and whatever is selected.
pub const ACCENT: Color = 0xECEDEF;
/// Text and drawings on top of the accent.
pub const INK: Color = 0x161718;
/// Ordinary buttons.
pub const PLAIN: Color = 0x313336;
/// A soft background for a selected row or a friend's initial.
pub const TINT: Color = 0x3F4247;
pub const RED: Color = 0xF5484C;
pub const DANGER: Color = 0xC83C46;
pub const GREEN: Color = 0x62CE8E;
pub const RADIUS: f32 = 5.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Look {
    Main,
    Plain,
    Danger,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn area(x: f32, y: f32, w: f32, h: f32) -> Area {
    Area { x, y, w, h }
}

impl Area {
    fn d2d(self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
    fn shrink(self, by: f32) -> Self {
        area(self.x + by, self.y + by, self.w - 2.0 * by, self.h - 2.0 * by)
    }
}

fn color(c: Color) -> D2D1_COLOR_F {
    let f = |s: u32| (c >> s & 255) as f32 / 255.0;
    D2D1_COLOR_F { r: f(16), g: f(8), b: f(0), a: 1.0 }
}

/// The same colour for the older Windows drawing functions.
pub fn gdi(c: Color) -> COLORREF {
    COLORREF((c & 255) << 16 | c & 0xFF00 | c >> 16)
}

fn lighter(c: Color, by: i32) -> Color {
    let f = |s: u32| (((c >> s & 255) as i32 + by).clamp(0, 255) as u32) << s;
    f(16) | f(8) | f(0)
}

#[derive(Clone)]
pub struct Pen {
    rt: ID2D1DCRenderTarget,
    fonts: IDWriteFactory,
}

thread_local!(static PEN: RefCell<Option<Pen>> = const { RefCell::new(None) });

fn pen() -> Result<Pen> {
    if let Some(p) = PEN.with_borrow(|p| p.clone()) {
        return Ok(p);
    }
    let p = unsafe {
        let f: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        // Software drawing: these windows are small and rarely change, and it leaves the GPU to the game.
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            ..Default::default()
        };
        Pen { rt: f.CreateDCRenderTarget(&props)?, fonts: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? }
    };
    PEN.set(Some(p.clone()));
    Ok(p)
}

/// Call before the app ends. Left to the very end, Windows has already unloaded the drawing
/// code by the time these are released, and the app crashes.
pub fn release() {
    PEN.set(None);
}

/// Draws into `r` (in pixels) of a window. `back` covers it first.
pub fn draw(dc: HDC, r: RECT, scale: f32, back: Color, f: impl FnOnce(&Pen)) {
    let go = || -> Result<()> {
        let p = pen()?;
        unsafe {
            p.rt.BindDC(dc, &r)?;
            p.rt.SetDpi(96.0 * scale, 96.0 * scale);
            p.rt.BeginDraw();
            p.rt.Clear(Some(&color(back)));
            f(&p);
            p.rt.EndDraw(None, None)
        }
    };
    if go().is_err() {
        // Start over with a fresh one next time.
        PEN.set(None);
    }
}

impl Pen {
    fn brush(&self, c: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe { self.rt.CreateSolidColorBrush(&color(c), None) }.ok()
    }

    pub fn fill(&self, a: Area, radius: f32, c: Color) {
        let Some(b) = self.brush(c) else { return };
        let r = D2D1_ROUNDED_RECT { rect: a.d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.rt.FillRoundedRectangle(&r, &b) };
    }

    pub fn outline(&self, a: Area, radius: f32, c: Color) {
        let Some(b) = self.brush(c) else { return };
        // Half a unit in, so the line is sharp.
        let r = D2D1_ROUNDED_RECT { rect: a.shrink(0.5).d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.rt.DrawRoundedRectangle(&r, &b, 1.0, None) };
    }

    /// Blink's icon, a screen that is broadcasting. Laid out on a 24 by 24 grid like the small sizes in `blink.ico`.
    pub fn logo(&self, a: Area, c: Color, ink: Color) {
        let k = a.w / 24.0;
        let part = |x: f32, y: f32, w: f32, h: f32| area(a.x + x * k, a.y + y * k, w * k, h * k);
        self.fill(a, 3.0 * k, c);
        self.fill(part(3.0, 3.0, 18.0, 13.0), 0.0, ink);
        self.fill(part(5.0, 5.0, 14.0, 9.0), 0.0, c);
        self.fill(part(10.0, 16.0, 4.0, 2.0), 0.0, ink);
        self.fill(part(6.0, 18.0, 12.0, 2.0), 0.0, ink);
        self.fill(part(10.2, 7.7, 3.6, 3.6), 1.8 * k, ink);
        // The waves: 48 degrees up and down from the middle, on both sides.
        let r = 4.86;
        let (dx, dy) = (r * 0.669, r * 0.743);
        let at = |x: f32, y: f32| Vector2 { x: a.x + x * k, y: a.y + y * k };
        for side in [1.0, -1.0] {
            let wave = || -> Result<()> {
                unsafe {
                    let g = self.rt.GetFactory()?.CreatePathGeometry()?;
                    let s = g.Open()?;
                    s.BeginFigure(at(12.0 + side * dx, 9.5 - side * dy), D2D1_FIGURE_BEGIN_HOLLOW);
                    s.AddArc(&D2D1_ARC_SEGMENT {
                        point: at(12.0 + side * dx, 9.5 + side * dy),
                        size: D2D_SIZE_F { width: r * k, height: r * k },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                        arcSize: D2D1_ARC_SIZE_SMALL,
                    });
                    s.EndFigure(D2D1_FIGURE_END_OPEN);
                    s.Close()?;
                    self.rt.DrawGeometry(&g, &self.rt.CreateSolidColorBrush(&color(ink), None)?, 1.8 * k, None);
                }
                Ok(())
            };
            let _ = wave();
        }
    }

    /// One line, vertically centred, shortened with dots if it doesn't fit.
    pub fn text(&self, s: &str, a: Area, size: f32, bold: bool, c: Color, align: DWRITE_TEXT_ALIGNMENT) {
        self.write(s, a, size, bold, c, align, false);
    }

    /// As many lines as needed, from the top.
    pub fn lines(&self, s: &str, a: Area, size: f32, c: Color) {
        self.write(s, a, size, false, c, DWRITE_TEXT_ALIGNMENT_LEADING, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn write(&self, s: &str, a: Area, size: f32, bold: bool, c: Color, align: DWRITE_TEXT_ALIGNMENT, wrap: bool) {
        let go = || -> Result<()> {
            unsafe {
                let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
                let f = self.fonts.CreateTextFormat(
                    w!("Bahnschrift"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""),
                )?;
                f.SetTextAlignment(align)?;
                f.SetParagraphAlignment(if wrap { DWRITE_PARAGRAPH_ALIGNMENT_NEAR } else { DWRITE_PARAGRAPH_ALIGNMENT_CENTER })?;
                f.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP })?;
                let dots = self.fonts.CreateEllipsisTrimmingSign(&f)?;
                f.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() }, &dots)?;
                let b = self.rt.CreateSolidColorBrush(&color(c), None)?;
                let s: Vec<u16> = s.encode_utf16().collect();
                if !s.is_empty() {
                    self.rt.DrawText(&s, &f, &a.d2d(), &b, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                }
            }
            Ok(())
        };
        let _ = go();
    }

    pub fn left(&self, s: &str, a: Area, size: f32, bold: bool, c: Color) {
        self.text(s, a, size, bold, c, DWRITE_TEXT_ALIGNMENT_LEADING);
    }

    pub fn right(&self, s: &str, a: Area, size: f32, bold: bool, c: Color) {
        self.text(s, a, size, bold, c, DWRITE_TEXT_ALIGNMENT_TRAILING);
    }

    pub fn centre(&self, s: &str, a: Area, size: f32, bold: bool, c: Color) {
        self.text(s, a, size, bold, c, DWRITE_TEXT_ALIGNMENT_CENTER);
    }
}

/// Everything Windows tells an owner-drawn button about its state.
#[derive(Clone, Copy, Default)]
pub struct Touch {
    pub hover: bool,
    pub pressed: bool,
    pub off: bool,
    pub focus: bool,
}

impl Touch {
    /// From `DRAWITEMSTRUCT::itemState`.
    pub fn new(state: u32, hover: bool) -> Self {
        Self {
            hover,
            pressed: state & 0x1 != 0,
            off: state & 0x4 != 0,
            // Only when the keyboard is being used.
            focus: state & 0x10 != 0 && state & 0x200 == 0,
        }
    }
}

pub fn button(dc: HDC, r: RECT, scale: f32, behind: Color, label: &str, look: Look, t: Touch) {
    draw(dc, r, scale, behind, |p| {
        let a = area(0.0, 0.0, (r.right - r.left) as f32 / scale, (r.bottom - r.top) as f32 / scale);
        let base = match look {
            Look::Main if !t.off => ACCENT,
            Look::Danger if !t.off => DANGER,
            _ => PLAIN,
        };
        let c = match (t.off, t.pressed, t.hover) {
            (true, ..) => base,
            (_, true, _) => lighter(base, -14),
            (_, _, true) => lighter(base, 18),
            _ => base,
        };
        p.fill(a, RADIUS, c);
        if t.focus && base == ACCENT {
            // Inside, because a light ring around a light button can't be seen.
            p.outline(a.shrink(2.0), RADIUS - 2.0, INK);
        } else if t.focus {
            p.outline(a, RADIUS, TEXT);
        } else if look == Look::Plain {
            p.outline(a, RADIUS, lighter(c, 14));
        }
        p.centre(label, a, 12.5, true, if t.off { FAINT } else if base == ACCENT { INK } else { TEXT });
    });
}
