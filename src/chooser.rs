//! The "who do you want to watch?" menu, for when more than one friend is live.
use crate::{skin::{self, *}, ui::{UiMsg, post}, win::*};
use iroh::EndpointId;
use std::cell::RefCell;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::w,
};

#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub name: String,
    pub note: String,
    /// Whom to watch, or nobody any more.
    pub id: Option<EndpointId>,
}

#[derive(Clone)]
struct State {
    items: Vec<Item>,
    selected: usize,
}

// Never held while calling Windows, which may call straight back into `wndproc`.
thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

const W: f32 = 340.0;
const TOP: f32 = 46.0;
const ROW: f32 = 48.0;
const FOOT: f32 = 34.0;
pub const CLASS: windows::core::PCWSTR = w!("BlinkChooser");

fn state() -> Option<State> {
    STATE.with_borrow(|s| s.clone())
}

pub fn is_open() -> bool {
    STATE.with_borrow(|s| s.is_some())
}

fn scale(h: HWND) -> f32 {
    unsafe { GetDpiForWindow(h) as f32 / 96.0 }
}

pub fn show(hwnd: HWND, items: Vec<Item>) {
    unsafe {
        let m = monitor_rect(MonitorFromPoint(cursor(), MONITOR_DEFAULTTOPRIMARY));
        // Move there first so Windows reports the right scale for that screen.
        let _ = SetWindowPos(hwnd, None, m.left + 10, m.top + 10, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
        let k = scale(hwnd);
        let (w, h) = ((W * k) as i32, ((TOP + items.len() as f32 * ROW + FOOT) * k) as i32);
        STATE.set(Some(State { items, selected: 0 }));
        let (x, y) = (m.left + (m.right - m.left - w) / 2, m.top + (m.bottom - m.top - h) / 2);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

pub fn hide(hwnd: HWND) {
    STATE.set(None);
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
}

fn paint(p: &Pen, s: &State) {
    p.left("Who do you want to watch?", area(18.0, 8.0, W - 36.0, 34.0), 16.0, true, TEXT);
    for (i, it) in s.items.iter().enumerate() {
        let r = area(10.0, TOP + i as f32 * ROW, W - 20.0, ROW - 4.0);
        let on = i == s.selected;
        p.fill(r, RADIUS, if on { 0x2C3558 } else { CARD });
        if on {
            p.outline(r, RADIUS, ACCENT);
        }
        p.centre(&(i + 1).to_string(), area(r.x, r.y, 40.0, r.h), 17.0, true, ACCENT);
        let (x, w) = (r.x + 42.0, r.w - 54.0);
        if it.note.is_empty() {
            p.left(&it.name, area(x, r.y, w, r.h), 14.0, true, TEXT);
        } else {
            p.left(&it.name, area(x, r.y + 4.0, w, 19.0), 14.0, true, TEXT);
            p.left(&it.note, area(x, r.y + 22.0, w, 17.0), 12.0, false, RED);
        }
    }
    let y = TOP + s.items.len() as f32 * ROW;
    p.left("Press a number, or Enter  ·  Esc to cancel", area(18.0, y, W - 36.0, FOOT - 4.0), 12.0, false, MUTED);
}

fn choose(i: usize) {
    if let Some(it) = state().and_then(|s| s.items.get(i).cloned()) {
        post(UiMsg::Chosen(it.id));
    }
}

fn select(hwnd: HWND, i: usize) {
    let changed = STATE.with_borrow_mut(|s| s.as_mut().is_some_and(|s| std::mem::replace(&mut s.selected, i) != i));
    if changed {
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
}

pub extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let row_at = || {
        let y = (lp.0 >> 16 & 0xffff) as i16 as f32 / scale(hwnd) - TOP;
        let n = state().map_or(0, |s| s.items.len());
        (y >= 0.0 && y < n as f32 * ROW).then_some((y / ROW) as usize)
    };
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
            WM_ACTIVATE if wp.0 as u32 & 0xffff == WA_INACTIVE => post(UiMsg::CloseChooser),
            WM_CLOSE => post(UiMsg::CloseChooser),
            WM_MOUSEMOVE => {
                if let Some(i) = row_at() {
                    select(hwnd, i);
                }
            }
            WM_LBUTTONUP => {
                if let Some(i) = row_at() {
                    choose(i);
                }
            }
            WM_KEYDOWN => {
                let Some(s) = state() else { return LRESULT(0) };
                let n = s.items.len().max(1);
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_ESCAPE => post(UiMsg::CloseChooser),
                    VK_RETURN | VK_SPACE => choose(s.selected),
                    VK_DOWN | VK_TAB => select(hwnd, (s.selected + 1) % n),
                    VK_UP => select(hwnd, (s.selected + n - 1) % n),
                    VIRTUAL_KEY(k @ 0x31..=0x39) => choose((k - 0x31) as usize),
                    VIRTUAL_KEY(k @ 0x61..=0x69) => choose((k - 0x61) as usize),
                    _ => {}
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}
