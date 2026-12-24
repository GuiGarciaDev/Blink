//! Small Windows helpers.
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{DataExchange::*, Memory::*, Ole::CF_UNICODETEXT},
        UI::WindowsAndMessaging::*,
    },
    core::{HSTRING, w},
};

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::win::write_log(format!($($t)*)) };
}

static LOG: std::sync::OnceLock<std::sync::Mutex<std::fs::File>> = std::sync::OnceLock::new();

pub fn open_log(dir: &std::path::Path) {
    let path = dir.join("log.txt");
    let _ = std::fs::write(&path, "");
    if let Ok(f) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = LOG.set(std::sync::Mutex::new(f));
    }
}

pub fn write_log(s: String) {
    use std::io::Write;
    let ms = crate::share::now_us() / 1000 % 100_000_000;
    if let Some(f) = LOG.get() {
        // One write per line, so lines can never end up inside each other.
        let _ = f.lock().unwrap().write_all(format!("[{ms}] {s}\n").as_bytes());
    }
}

pub fn wide(s: &str) -> HSTRING {
    HSTRING::from(s)
}

pub fn rgb(r: u32, g: u32, b: u32) -> COLORREF {
    COLORREF(r | g << 8 | b << 16)
}

pub fn cursor() -> POINT {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    p
}

pub fn monitor_rect(m: HMONITOR) -> RECT {
    let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(m, &mut i) };
    i.rcMonitor
}

pub fn dark_title(hwnd: HWND) {
    let on: i32 = 1;
    let _ = unsafe { DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as _, 4) };
}

pub fn round_corners(hwnd: HWND) {
    let v = DWMWCP_ROUND;
    let _ = unsafe { DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &v as *const _ as _, 4) };
}

pub fn font(px: i32, bold: bool) -> HFONT {
    unsafe {
        CreateFontW(
            -px, 0, 0, 0, if bold { 600 } else { 400 }, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"),
        )
    }
}

pub fn text(dc: HDC, s: &str, mut r: RECT, f: HFONT, color: COLORREF, fmt: DRAW_TEXT_FORMAT) -> i32 {
    // An empty list has no valid address, and Windows crashes on it.
    if s.is_empty() {
        return 0;
    }
    unsafe {
        let old = SelectObject(dc, f.into());
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        let mut w: Vec<u16> = s.encode_utf16().collect();
        DrawTextW(dc, &mut w, &mut r, fmt | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(dc, old);
        r.right - r.left
    }
}

pub fn fill(dc: HDC, r: RECT, c: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(c);
        FillRect(dc, &r, b);
        let _ = DeleteObject(b.into());
    }
}

pub fn clipboard_text(hwnd: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let r = GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|h| {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let max = GlobalSize(g) / 2;
            let all = std::slice::from_raw_parts(p, max);
            let s = String::from_utf16_lossy(&all[..all.iter().position(|c| *c == 0).unwrap_or(max)]);
            let _ = GlobalUnlock(g);
            Some(s)
        });
        let _ = CloseClipboard();
        r
    }
}

pub fn set_clipboard(hwnd: HWND, s: &str) -> windows::core::Result<()> {
    unsafe {
        let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
        OpenClipboard(Some(hwnd))?;
        let r = (|| {
            EmptyClipboard()?;
            let g = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2)?;
            std::ptr::copy_nonoverlapping(w.as_ptr(), GlobalLock(g) as *mut u16, w.len());
            let _ = GlobalUnlock(g);
            SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(g.0))).map(|_| ())
        })();
        let _ = CloseClipboard();
        r
    }
}
