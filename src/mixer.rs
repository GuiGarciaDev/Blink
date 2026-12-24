//! The volume bar inside the viewer. Appears when the mouse moves or the volume changes.
use crate::{skin::{self, *}, win::*};
use std::{cell::RefCell, time::{Duration, Instant}};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{Result, w},
};

/// Percent. Above 100 makes a quiet game louder.
pub const MAX: u32 = 200;
const W: f32 = 330.0;
const H: f32 = 44.0;
const TRACK: Area = area(84.0, 20.0, 180.0, 4.0);
const STAY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct State {
    bar: HWND,
    owner: HWND,
    level: u32,
    muted: bool,
    dragging: bool,
    until: Instant,
    mouse: (i32, i32),
}

// Never held while calling Windows, which may call straight back into `wndproc`.
thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

fn state() -> Option<State> {
    STATE.with_borrow(|s| *s)
}

fn edit(f: impl FnOnce(&mut State)) {
    STATE.with_borrow_mut(|s| s.as_mut().map(f));
}

fn scale(h: HWND) -> f32 {
    unsafe { GetDpiForWindow(h) as f32 / 96.0 }
}

pub fn create(owner: HWND, level: u32) -> Result<()> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_HAND)?,
            lpszClassName: w!("BlinkMixer"),
            ..Default::default()
        });
        // Owned by the viewer, so it stays above it and goes away with it.
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let bar = CreateWindowExW(ex, w!("BlinkMixer"), w!("Volume"), WS_POPUP, 0, 0, 10, 10, Some(owner), None, Some(inst), None)?;
        round_corners(bar);
        let level = level.min(MAX);
        STATE.set(Some(State { bar, owner, level, muted: false, dragging: false, until: Instant::now(), mouse: (-1, -1) }));
        Ok(())
    }
}

/// Call when the viewer closes.
pub fn close() {
    STATE.set(None);
    skin::release();
}

/// The chosen level, and what should actually be heard.
pub fn levels() -> (u32, u32) {
    state().map_or((100, 100), |s| (s.level, if s.muted { 0 } else { s.level }))
}

pub fn show() {
    let Some(s) = state() else { return };
    edit(|s| s.until = Instant::now() + STAY);
    unsafe {
        let k = scale(s.owner);
        let (w, h) = ((W * k) as i32, (H * k) as i32);
        let mut r = RECT::default();
        let _ = GetClientRect(s.owner, &mut r);
        let mut at = POINT { x: (r.right - w) / 2, y: r.bottom - h - (18.0 * k) as i32 };
        let _ = ClientToScreen(s.owner, &mut at);
        let _ = SetWindowPos(s.bar, None, at.x, at.y, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(s.bar), None, false);
        SetTimer(Some(s.bar), 1, 200, None);
    }
}

pub fn hide() {
    let Some(s) = state() else { return };
    unsafe {
        let _ = KillTimer(Some(s.bar), 1);
        let _ = ShowWindow(s.bar, SW_HIDE);
    }
}

/// The mouse moved over the video. Windows also says so when only the picture changed.
pub fn mouse_at(x: i32, y: i32) {
    if state().is_some_and(|s| s.mouse != (x, y)) {
        edit(|s| s.mouse = (x, y));
        show();
    }
}

fn set(level: u32) {
    // 100% is easy to hit.
    let level = if level.abs_diff(100) <= 3 { 100 } else { level.min(MAX) };
    edit(|s| (s.level, s.muted) = (level, false));
    show();
}

pub fn nudge(by: i32) {
    if let Some(s) = state() {
        let to = (s.level as i32 + by).clamp(0, MAX as i32) as u32;
        edit(|s| (s.level, s.muted) = (to, false));
        show();
    }
}

pub fn toggle_mute() {
    edit(|s| s.muted = !s.muted);
    show();
}

fn paint(p: &Pen, s: &State) {
    let off = s.muted || s.level == 0;
    p.fill(area(8.0, 9.0, 60.0, 26.0), RADIUS, if s.muted { 0xC83C46 } else { 0x323541 });
    p.centre(if s.muted { "Muted" } else { "Mute" }, area(8.0, 9.0, 60.0, 26.0), 12.5, true, TEXT);
    let x = TRACK.w * s.level as f32 / MAX as f32;
    p.fill(TRACK, 2.0, LINE);
    p.fill(area(TRACK.x, TRACK.y, x, TRACK.h), 2.0, if off { MUTED } else { ACCENT });
    // Where normal volume is.
    p.fill(area(TRACK.x + TRACK.w / 2.0 - 0.5, TRACK.y - 5.0, 1.0, 14.0), 0.0, 0x5A5E70);
    p.fill(area(TRACK.x + x - 6.0, TRACK.y - 4.0, 12.0, 12.0), 4.0, if off { MUTED } else { TEXT });
    p.right(&format!("{}%", s.level), area(268.0, 0.0, 50.0, H), 13.0, true, if off { MUTED } else { TEXT });
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let x = || (lp.0 & 0xffff) as i16 as f32 / scale(hwnd);
    let drag = || set(((x() - TRACK.x) / TRACK.w * MAX as f32).round().clamp(0.0, MAX as f32) as u32);
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                if let Some(s) = state() {
                    skin::draw(dc, r, scale(hwnd), BACK, |p| paint(p, &s));
                }
                let _ = EndPaint(hwnd, &ps);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONDOWN if x() < TRACK.x - 10.0 => toggle_mute(),
            WM_LBUTTONDOWN => {
                edit(|s| s.dragging = true);
                SetCapture(hwnd);
                drag();
            }
            WM_MOUSEMOVE if state().is_some_and(|s| s.dragging) => drag(),
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if state().is_some_and(|s| s.dragging) {
                    edit(|s| s.dragging = false);
                    let _ = ReleaseCapture();
                }
            }
            WM_TIMER => {
                let Some(s) = state() else { return LRESULT(0) };
                if s.dragging || WindowFromPoint(cursor()) == hwnd {
                    edit(|s| s.until = Instant::now() + STAY);
                } else if Instant::now() > s.until {
                    hide();
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}
