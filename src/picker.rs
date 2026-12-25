//! The "what do you want to share?" menu, driven by single key presses.
use crate::{share::Source, skin::{self, gdi}, ui::{UiMsg, post}, win::*};
use std::cell::RefCell;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::Threading::GetCurrentProcessId,
        UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{BOOL, w},
};

const COLS: usize = 3;
const MAX: usize = 9;

struct Item {
    source: Source,
    title: String,
    note: &'static str,
    snapshot: Option<HBITMAP>,
    thumb: isize,
}

struct View {
    items: Vec<Item>,
    selected: usize,
    sound: bool,
    scale: f32,
    big: HFONT,
    small: HFONT,
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            for i in &self.items {
                if let Some(b) = i.snapshot {
                    let _ = DeleteObject(b.into());
                }
                if i.thumb != 0 {
                    let _ = DwmUnregisterThumbnail(i.thumb);
                }
            }
            let _ = DeleteObject(self.big.into());
            let _ = DeleteObject(self.small.into());
        }
    }
}

thread_local!(static VIEW: RefCell<Option<View>> = const { RefCell::new(None) });

const TILE: (i32, i32) = (280, 158);
const GAP: i32 = 16;
const LABEL: i32 = 30;
const TOP: i32 = 52;

impl View {
    fn px(&self, v: i32) -> i32 {
        (v as f32 * self.scale) as i32
    }
    /// Picture area of tile `i`.
    fn tile(&self, i: usize) -> RECT {
        let x = GAP + (i % COLS) as i32 * (TILE.0 + GAP);
        let y = TOP + (i / COLS) as i32 * (TILE.1 + LABEL + GAP);
        RECT { left: self.px(x), top: self.px(y), right: self.px(x + TILE.0), bottom: self.px(y + TILE.1) }
    }
    fn size(&self) -> (i32, i32) {
        let cols = self.items.len().clamp(1, COLS) as i32;
        let rows = self.items.len().div_ceil(COLS).max(1) as i32;
        (self.px(GAP + cols * (TILE.0 + GAP)), self.px(TOP + rows * (TILE.1 + LABEL + GAP)))
    }
}

fn window_title(h: HWND) -> String {
    let mut b = [0u16; 200];
    let n = unsafe { GetWindowTextW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

fn shareable(h: HWND) -> bool {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        IsWindowVisible(h).as_bool()
            && !IsIconic(h).as_bool()
            && cloaked == 0
            && pid != GetCurrentProcessId()
            && ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
            && GetWindow(h, GW_OWNER).is_err()
            && h != GetShellWindow()
            && GetWindowTextLengthW(h) > 0
    }
}

extern "system" fn each_window(h: HWND, lp: LPARAM) -> BOOL {
    let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
    if shareable(h) {
        v.push(h);
    }
    true.into()
}

extern "system" fn each_monitor(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
    unsafe { (*(lp.0 as *mut Vec<HMONITOR>)).push(m) };
    true.into()
}

pub fn monitors() -> Vec<HMONITOR> {
    let mut v: Vec<HMONITOR> = vec![];
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each_monitor), LPARAM(&mut v as *mut _ as isize)) };
    v
}

fn snapshot(m: HMONITOR, w: i32, h: i32) -> Option<HBITMAP> {
    unsafe {
        let r = monitor_rect(m);
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bmp.into());
        SetStretchBltMode(dc, COLORONCOLOR);
        let ok = StretchBlt(dc, 0, 0, w, h, Some(screen), r.left, r.top, r.right - r.left, r.bottom - r.top, SRCCOPY);
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        if ok.as_bool() {
            Some(bmp)
        } else {
            let _ = DeleteObject(bmp.into());
            None
        }
    }
}

/// `private` hides titles and screen contents, for testing on a real desktop.
fn collect(private: bool, scale: f32) -> Vec<Item> {
    let front = unsafe { GetForegroundWindow() };
    let mut wins: Vec<HWND> = vec![];
    let _ = unsafe { EnumWindows(Some(each_window), LPARAM(&mut wins as *mut _ as isize)) };
    let item = |source, title: String, note| Item {
        source,
        title: if private { "(hidden for test)".into() } else { title },
        note,
        snapshot: None,
        thumb: 0,
    };
    let mut out = vec![];
    // What you're using right now comes first, so hotkey + Enter shares it.
    if wins.contains(&front) {
        out.push(item(Source::Window(front.0 as isize), window_title(front), "current window"));
    }
    for (n, m) in monitors().into_iter().enumerate() {
        let mut i = item(Source::Monitor(m.0 as isize), format!("Screen {}", n + 1), "everything on it");
        i.title = format!("Screen {}", n + 1);
        if !private {
            i.snapshot = snapshot(m, (TILE.0 as f32 * scale) as i32, (TILE.1 as f32 * scale) as i32);
        }
        out.push(i);
    }
    out.extend(wins.into_iter().filter(|h| *h != front).map(|h| item(Source::Window(h.0 as isize), window_title(h), "")));
    out.truncate(MAX);
    out
}

/// The preselected item: the most likely choice.
pub fn first() -> Option<Source> {
    VIEW.with_borrow(|v| v.as_ref()?.items.first().map(|i| i.source))
}

pub fn is_open() -> bool {
    VIEW.with_borrow(|v| v.is_some())
}

pub fn title_of(s: Source) -> String {
    match s {
        Source::Monitor(_) => "their screen".into(),
        Source::Window(h) => window_title(HWND(h as _)),
    }
}

pub fn show(hwnd: HWND, private: bool, sound: bool) {
    unsafe {
        let m = monitor_rect(MonitorFromPoint(cursor(), MONITOR_DEFAULTTOPRIMARY));
        // Move there first so Windows reports the right scale for that screen.
        let _ = SetWindowPos(hwnd, None, m.left + 10, m.top + 10, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let mut v = View {
            items: collect(private, scale),
            selected: 0,
            sound,
            scale,
            big: font((17.0 * scale) as i32, true),
            small: font((14.0 * scale) as i32, false),
        };
        let (w, h) = v.size();
        for i in 0..v.items.len() {
            let Source::Window(src) = v.items[i].source else { continue };
            if private {
                continue;
            }
            if let Ok(t) = DwmRegisterThumbnail(hwnd, HWND(src as _)) {
                let mut r = v.tile(i);
                if let Ok(s) = DwmQueryThumbnailSourceSize(t) {
                    let f = crate::gpu::fit((s.cx, s.cy), ((r.right - r.left) as u32, (r.bottom - r.top) as u32));
                    r = RECT { left: r.left + f.left, top: r.top + f.top, right: r.left + f.right, bottom: r.top + f.bottom };
                }
                let p = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_VISIBLE | DWM_TNP_RECTDESTINATION,
                    rcDestination: r,
                    fVisible: true.into(),
                    ..Default::default()
                };
                let _ = DwmUpdateThumbnailProperties(t, &p);
                v.items[i].thumb = t;
            }
        }
        VIEW.set(Some(v));
        let (x, y) = (m.left + (m.right - m.left - w) / 2, m.top + (m.bottom - m.top - h) / 2);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = UpdateWindow(hwnd);
    }
}

pub fn hide(hwnd: HWND) {
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    drop(VIEW.take());
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        VIEW.with_borrow(|v| {
            let Some(v) = v else { return };
            let (w, h) = v.size();
            fill(dc, RECT { left: 0, top: 0, right: w, bottom: h }, gdi(skin::BACK));
            let head = RECT { left: v.px(GAP), top: 0, right: w - v.px(GAP), bottom: v.px(TOP) };
            text(dc, "Press a number to share", head, v.big, gdi(skin::TEXT), DT_LEFT | DT_VCENTER);
            let hint = if v.sound { "sound on  ·  S to turn off  ·  Esc to cancel" } else { "SOUND OFF  ·  S to turn on  ·  Esc to cancel" };
            text(dc, hint, head, v.small, gdi(skin::MUTED), DT_RIGHT | DT_VCENTER);
            for (i, it) in v.items.iter().enumerate() {
                let r = v.tile(i);
                if i == v.selected {
                    let b = v.px(3);
                    let o = RECT { left: r.left - b, top: r.top - b, right: r.right + b, bottom: r.bottom + b };
                    skin::draw(dc, o, v.scale, skin::BACK, |p| {
                        let (w, h) = ((o.right - o.left) as f32 / v.scale, (o.bottom - o.top) as f32 / v.scale);
                        p.fill(skin::area(0.0, 0.0, w, h), skin::RADIUS, skin::ACCENT);
                    });
                }
                fill(dc, r, gdi(0x0B0B0C));
                if let Some(bmp) = it.snapshot {
                    let mem = CreateCompatibleDC(Some(dc));
                    let old = SelectObject(mem, bmp.into());
                    let _ = BitBlt(dc, r.left, r.top, r.right - r.left, r.bottom - r.top, Some(mem), 0, 0, SRCCOPY);
                    SelectObject(mem, old);
                    let _ = DeleteDC(mem);
                }
                let mut l = RECT { left: r.left, top: r.bottom, right: r.right, bottom: r.bottom + v.px(LABEL) };
                text(dc, &(i + 1).to_string(), l, v.big, gdi(skin::ACCENT), DT_LEFT | DT_VCENTER);
                l.left += v.px(20);
                let name = if it.note.is_empty() { it.title.clone() } else { format!("{}  ({})", it.title, it.note) };
                text(dc, &name, l, v.small, gdi(skin::TEXT), DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);
            }
        });
        let _ = EndPaint(hwnd, &ps);
    }
}

fn choose(i: usize) {
    let s = VIEW.with_borrow(|v| v.as_ref().and_then(|v| v.items.get(i).map(|x| (x.source, v.sound))));
    if let Some((s, sound)) = s {
        post(UiMsg::Picked(s, sound));
    }
}

pub extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => paint(hwnd),
            WM_ERASEBKGND => return LRESULT(1),
            WM_ACTIVATE if wp.0 as u32 & 0xffff == WA_INACTIVE => post(UiMsg::ClosePicker),
            WM_CLOSE => post(UiMsg::ClosePicker),
            WM_KEYDOWN => {
                let k = wp.0 as u16;
                let (n, sel) = VIEW.with_borrow(|v| v.as_ref().map_or((0, 0), |v| (v.items.len(), v.selected)));
                let to = match VIRTUAL_KEY(k) {
                    VK_ESCAPE => {
                        post(UiMsg::ClosePicker);
                        sel
                    }
                    VK_RETURN | VK_SPACE => {
                        choose(sel);
                        sel
                    }
                    VK_RIGHT | VK_TAB => (sel + 1) % n.max(1),
                    VK_LEFT => (sel + n.max(1) - 1) % n.max(1),
                    VK_S => {
                        VIEW.with_borrow_mut(|v| v.as_mut().map(|v| v.sound = !v.sound));
                        let _ = InvalidateRect(Some(hwnd), None, false);
                        sel
                    }
                    VK_DOWN if sel + COLS < n => sel + COLS,
                    VK_UP if sel >= COLS => sel - COLS,
                    _ => {
                        let digit = match k {
                            0x31..=0x39 => Some(k - 0x31),
                            0x61..=0x69 => Some(k - 0x61),
                            _ => None,
                        };
                        if let Some(d) = digit {
                            choose(d as usize);
                        }
                        sel
                    }
                };
                if to != sel {
                    VIEW.with_borrow_mut(|v| v.as_mut().map(|v| v.selected = to));
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            WM_LBUTTONDOWN => {
                let (x, y) = ((lp.0 & 0xffff) as i16 as i32, (lp.0 >> 16 & 0xffff) as i16 as i32);
                let hit = VIEW.with_borrow(|v| {
                    let v = v.as_ref()?;
                    (0..v.items.len()).find(|i| {
                        let r = v.tile(*i);
                        x >= r.left && x < r.right && y >= r.top && y < r.bottom + v.px(LABEL)
                    })
                });
                if let Some(i) = hit {
                    choose(i);
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

pub const CLASS: windows::core::PCWSTR = w!("BlinkPicker");
