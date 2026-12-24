//! The small window for entering an invite code, or showing a new one.
use crate::{ui::{UiMsg, post}, win::*};
use std::cell::RefCell;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::DRAWITEMSTRUCT,
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{EnableWindow, SetFocus},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Join,
    Invite,
}

struct State {
    hwnd: HWND,
    edit: HWND,
    button: HWND,
    mode: Mode,
    status: String,
    bad: bool,
    scale: f32,
    fonts: [HFONT; 3],
    field: HBRUSH,
}

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

const SIZE: (i32, i32) = (420, 236);
const FIELD: (i32, i32, i32, i32) = (24, 84, 372, 50);
const OK: usize = 1;
const CANCEL: usize = 2;
const BACK: (u32, u32, u32) = (24, 25, 31);
const INPUT: (u32, u32, u32) = (38, 40, 50);

fn with<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with_borrow_mut(|s| s.as_mut().map(f))
}

pub fn mode() -> Option<Mode> {
    with(|s| s.mode)
}

/// Lets Tab, Enter and Esc work. True if the message was handled.
pub fn dialog_key(m: &MSG) -> bool {
    let Some(h) = with(|s| s.hwnd) else { return false };
    unsafe { IsDialogMessageW(h, m) }.as_bool()
}

pub fn open(mode: Mode, text: &str, status: &str) -> windows::core::Result<()> {
    close();
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: w!("BlinkCode"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let m = monitor_rect(MonitorFromPoint(cursor(), MONITOR_DEFAULTTOPRIMARY));
        let title = if mode == Mode::Join { w!("Join a room – Blink") } else { w!("Invite a friend – Blink") };
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let hwnd = CreateWindowExW(WS_EX_TOPMOST, w!("BlinkCode"), title, style, m.left + 10, m.top + 10, 10, 10, None, None, Some(inst), None)?;
        dark_title(hwnd);
        // The code is a secret, so keep it out of anything being shared.
        if std::env::var_os("BLINK_TEST_CAPTURE").is_none() {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let px = |v: i32| (v as f32 * scale) as i32;
        let fonts = [font(px(26), true), font(px(15), false), font(px(15), true)];
        let child = |class: PCWSTR, text: &str, style: u32, id: usize, r: (i32, i32, i32, i32), f: HFONT| {
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0), class, &wide(text), WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style),
                px(r.0), px(r.1), px(r.2), px(r.3), Some(hwnd), Some(HMENU(id as _)), Some(inst), None,
            )?;
            SendMessageW(h, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            windows::core::Result::Ok(h)
        };
        let read_only = if mode == Mode::Invite { ES_READONLY as u32 } else { 0 };
        let (x, y, w, h) = FIELD;
        let style = (ES_CENTER | ES_UPPERCASE | ES_AUTOHSCROLL) as u32 | read_only;
        let edit = child(w!("EDIT"), text, style, 10, (x + 8, y + 9, w - 16, h - 14), fonts[0])?;
        let draw = BS_OWNERDRAW as u32;
        let (ok, cancel) = if mode == Mode::Join { ("Join", "Cancel") } else { ("Copy", "Close") };
        let button = child(w!("BUTTON"), ok, draw, OK, (176, 184, 106, 34), fonts[2])?;
        child(w!("BUTTON"), cancel, draw, CANCEL, (290, 184, 106, 34), fonts[2])?;
        STATE.set(Some(State {
            hwnd, edit, button, mode, status: status.into(), bad: false, scale, fonts,
            field: CreateSolidBrush(rgb(INPUT.0, INPUT.1, INPUT.2)),
        }));
        let mut r = RECT { left: 0, top: 0, right: px(SIZE.0), bottom: px(SIZE.1) };
        AdjustWindowRect(&mut r, WS_POPUP | WS_CAPTION | WS_SYSMENU, false)?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let _ = SetWindowPos(
            hwnd, None, m.left + (m.right - m.left - w) / 2, m.top + (m.bottom - m.top - h) / 2, w, h,
            SWP_NOZORDER | SWP_SHOWWINDOW,
        );
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
        SendMessageW(edit, 0x00B1, Some(WPARAM(0)), Some(LPARAM(-1))); // EM_SETSEL: select all
        Ok(())
    }
}

pub fn close() {
    // Taken out first: destroying the window calls back into wndproc.
    let Some(s) = STATE.take() else { return };
    unsafe {
        let _ = DestroyWindow(s.hwnd);
        for f in s.fonts {
            let _ = DeleteObject(f.into());
        }
        let _ = DeleteObject(s.field.into());
    }
}

/// Shows progress or a problem under the field. `busy` blocks the button meanwhile.
pub fn status(text: &str, bad: bool, busy: bool) {
    let h = with(|s| {
        s.status = text.into();
        s.bad = bad;
        (s.hwnd, s.button, s.edit)
    });
    let Some((hwnd, button, edit)) = h else { return };
    unsafe {
        let _ = EnableWindow(button, !busy);
        let _ = InvalidateRect(Some(hwnd), None, false);
        if !busy {
            let _ = SetFocus(Some(edit));
        }
    }
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        with(|s| {
            let px = |v: i32| (v as f32 * s.scale) as i32;
            let area = |x, y, w, h| RECT { left: px(x), top: px(y), right: px(x + w), bottom: px(y + h) };
            fill(dc, area(0, 0, SIZE.0 + 2, SIZE.1 + 2), rgb(BACK.0, BACK.1, BACK.2));
            let (head, sub) = match s.mode {
                Mode::Join => ("Enter your friend's code", "It looks like K7QM-2XRD. Capitals don't matter."),
                Mode::Invite => ("Your invite code", "Send it or read it out. It lets in one friend, for 48 hours."),
            };
            text(dc, head, area(24, 18, 372, 26), s.fonts[2], rgb(240, 240, 245), DT_LEFT | DT_VCENTER);
            text(dc, sub, area(24, 44, 372, 24), s.fonts[1], rgb(150, 152, 165), DT_LEFT | DT_VCENTER);
            let (x, y, w, h) = FIELD;
            fill(dc, area(x - 1, y - 1, w + 2, h + 2), rgb(88, 130, 255));
            fill(dc, area(x, y, w, h), rgb(INPUT.0, INPUT.1, INPUT.2));
            let c = if s.bad { rgb(255, 120, 120) } else { rgb(150, 200, 160) };
            let mut wide: Vec<u16> = s.status.encode_utf16().collect();
            let mut r = area(24, 140, 372, 42);
            let old = SelectObject(dc, s.fonts[1].into());
            SetTextColor(dc, c);
            SetBkMode(dc, TRANSPARENT);
            // An empty list has no valid address, and Windows crashes on it.
            if !wide.is_empty() {
                DrawTextW(dc, &mut wide, &mut r, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);
            }
            SelectObject(dc, old);
        });
        let _ = EndPaint(hwnd, &ps);
    }
}

fn draw_button(d: &DRAWITEMSTRUCT) {
    let main = d.CtlID as usize == OK;
    let off = d.itemState.0 & 4 != 0; // ODS_DISABLED
    let focus = d.itemState.0 & 16 != 0; // ODS_FOCUS
    let back = match (main, off) {
        (true, false) => rgb(70, 110, 235),
        _ => rgb(50, 53, 65),
    };
    fill(d.hDC, d.rcItem, if focus { rgb(200, 210, 255) } else { back });
    let i = 2;
    let r = RECT { left: d.rcItem.left + i, top: d.rcItem.top + i, right: d.rcItem.right - i, bottom: d.rcItem.bottom - i };
    fill(d.hDC, r, back);
    let mut b = [0u16; 32];
    let n = unsafe { GetWindowTextW(d.hwndItem, &mut b) } as usize;
    let label = String::from_utf16_lossy(&b[..n]);
    if let Some(f) = with(|s| s.fonts[2]) {
        text(d.hDC, &label, d.rcItem, f, if off { rgb(130, 132, 145) } else { rgb(245, 245, 250) }, DT_CENTER | DT_VCENTER);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => paint(hwnd),
            WM_ERASEBKGND => return LRESULT(1),
            WM_CLOSE => post(UiMsg::CloseCode),
            WM_DRAWITEM => draw_button(&*(lp.0 as *const DRAWITEMSTRUCT)),
            // Read-only fields ask with the "static" message.
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let dc = HDC(wp.0 as _);
                SetTextColor(dc, rgb(245, 245, 250));
                SetBkColor(dc, rgb(INPUT.0, INPUT.1, INPUT.2));
                return LRESULT(with(|s| s.field.0 as isize).unwrap_or(0));
            }
            WM_COMMAND if wp.0 & 0xffff == CANCEL => post(UiMsg::CloseCode),
            WM_COMMAND if wp.0 & 0xffff == OK => {
                let Some((edit, mode)) = with(|s| (s.edit, s.mode)) else { return LRESULT(0) };
                let mut b = vec![0u16; 2000];
                let n = GetWindowTextW(edit, &mut b) as usize;
                let t = String::from_utf16_lossy(&b[..n]);
                post(if mode == Mode::Join { UiMsg::Join(t) } else { UiMsg::CopyCode(t) });
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}
