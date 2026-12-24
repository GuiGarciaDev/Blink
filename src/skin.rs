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

pub type Color = u32;
pub const BACK: Color = 0x18191F;
pub const CARD: Color = 0x22242D;
pub const INPUT: Color = 0x262832;
pub const LINE: Color = 0x3A3D4B;
pub const TEXT: Color = 0xF0F0F5;
pub const MUTED: Color = 0x9698A5;
pub const ACCENT: Color = 0x5882FF;
pub const RED: Color = 0xF04646;
pub const GREEN: Color = 0x5ACD8C;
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
            Look::Main if !t.off => 0x466EEB,
            Look::Danger if !t.off => 0xC83C46,
            _ => 0x323541,
        };
        let c = match (t.off, t.pressed, t.hover) {
            (true, ..) => base,
            (_, true, _) => lighter(base, -14),
            (_, _, true) => lighter(base, 18),
            _ => base,
        };
        p.fill(a, RADIUS, c);
        if t.focus {
            p.outline(a, RADIUS, 0xE6EBFF);
        } else if look == Look::Plain {
            p.outline(a, RADIUS, lighter(c, 14));
        }
        p.centre(label, a, 12.5, true, if t.off { 0x7E808D } else { 0xF5F5FA });
    });
}
