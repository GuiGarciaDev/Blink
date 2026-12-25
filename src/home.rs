//! Blink's main window: share, watch, and see who is in the room.
//! Closing it only hides it; Blink keeps running in the tray.
use crate::{easy::{self, Way}, keys::{self, Hotkey, Which}, room::MAX_PEOPLE, skin::{self, *}, ui::{UiMsg, post}, win::*};
use iroh::EndpointId;
use std::cell::RefCell;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{
            Controls::DRAWITEMSTRUCT,
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
    core::{Result, w},
};

/// What a button does.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Share,
    Sound,
    Watch(EndpointId),
    Unwatch,
    Invite,
    Join,
    Leave,
    Remove(EndpointId),
    Settings,
    Back,
    /// Wait for new keys for this shortcut.
    Change(Which),
    ResetKeys,
    /// Frame rate before picture quality, or the other way around.
    Smooth(bool),
    /// Open the page about a desktop icon and the like.
    Easy,
    Turn(Way, bool),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Person {
    pub id: EndpointId,
    pub name: String,
    pub online: bool,
    pub live: Option<String>,
    pub watched: bool,
}

/// The settings page.
#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    /// Names of the shortcuts in use: share, watch.
    pub keys: [String; 2],
    /// Waiting for new keys for this one.
    pub changing: Option<Which>,
    /// Good or bad news, and whether it's bad.
    pub note: Option<(String, bool)>,
    pub defaults: bool,
    pub smooth: bool,
    /// Changes to the video only count from the next share.
    pub sharing: bool,
}

/// The page about opening Blink: desktop icon, Windows search, starting with Windows.
#[derive(Clone, PartialEq, Debug)]
pub struct Easy {
    /// In the order of `easy::ALL`.
    pub on: [bool; 3],
    /// Shown by itself the first time Blink is opened.
    pub first: bool,
    pub problem: Option<String>,
}

/// Everything the window shows.
#[derive(Clone, PartialEq, Debug)]
pub struct Model {
    pub me: String,
    /// We created the room.
    pub mine: bool,
    pub people: Vec<Person>,
    /// How many are watching us, if we're sharing.
    pub live: Option<u32>,
    pub sound: bool,
    pub share_key: Option<String>,
    pub watch_key: Option<String>,
    /// Shown instead of the room while open.
    pub settings: Option<Settings>,
    /// Shown instead of anything else while open.
    pub easy: Option<Easy>,
}

#[derive(Clone, PartialEq, Debug)]
struct Button {
    label: String,
    act: Act,
    look: Look,
    at: Area,
    behind: Color,
}

#[derive(Clone)]
struct State {
    hwnd: HWND,
    model: Model,
    /// Real Windows buttons, reused as the content changes.
    pool: Vec<HWND>,
    shown: Vec<Button>,
    hover: Option<usize>,
}

// Never held while calling Windows, which may call straight back into `wndproc`.
thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

fn state() -> Option<State> {
    STATE.with_borrow(|s| s.clone())
}

const W: f32 = 400.0;
const H: f32 = 424.0;
const PAD: f32 = 18.0;
const CARD_AT: Area = area(PAD, 60.0, W - 2.0 * PAD, 66.0);
const ROOM_Y: f32 = 142.0;
const ROW_Y: f32 = 170.0;
const ROW_H: f32 = 48.0;
const FOOT_Y: f32 = 380.0;
/// First row of the settings page.
const SET_Y: f32 = 88.0;
/// First row of the page about opening Blink.
const EASY_Y: f32 = 128.0;
/// The video part of the settings page.
const VIDEO_Y: f32 = 262.0;
const BUTTON_H: f32 = 26.0;
const GAP: f32 = 6.0;
const FIRST_ID: usize = 100;
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);
pub const CLASS: windows::core::PCWSTR = w!("BlinkHome");

/// Opens the page about opening Blink.
const EASY: &str = "Icons and startup";

fn width(label: &str) -> f32 {
    (label.chars().count() as f32 * 7.0 + 22.0).max(52.0)
}

fn row(i: usize) -> Area {
    area(PAD, ROW_Y + i as f32 * ROW_H, W - 2.0 * PAD, ROW_H)
}

fn buttons(m: &Model) -> Vec<Button> {
    let mut out = vec![];
    // Laid out from the right edge inwards. The first one is the most important.
    let mut line = |y: f32, right: f32, behind, list: &[(&str, Act, Look)]| {
        let mut x = right;
        for (label, act, look) in list {
            let w = width(label);
            x -= w;
            out.push(Button { label: label.to_string(), act: *act, look: *look, at: area(x, y, w, BUTTON_H), behind });
            x -= GAP;
        }
    };
    if let Some(e) = &m.easy {
        for (i, way) in easy::ALL.into_iter().enumerate() {
            let (label, look) = if e.on[i] { ("On", Look::Main) } else { ("Off", Look::Plain) };
            line(EASY_Y + i as f32 * ROW_H + (ROW_H - BUTTON_H) / 2.0, W - PAD, BACK, &[(label, Act::Turn(way, !e.on[i]), look)]);
        }
        if e.first {
            line(FOOT_Y, W - PAD, BACK, &[("Continue", Act::Back, Look::Main)]);
        } else {
            line(FOOT_Y, PAD + width("Back"), BACK, &[("Back", Act::Back, Look::Plain)]);
        }
        return out;
    }
    if let Some(s) = &m.settings {
        for (i, which) in [Which::Share, Which::Watch].into_iter().enumerate() {
            let (label, look) = if s.changing == Some(which) { ("Press the keys…", Look::Main) } else { (s.keys[i].as_str(), Look::Plain) };
            line(SET_Y + i as f32 * ROW_H + (ROW_H - BUTTON_H) / 2.0, W - PAD, BACK, &[(label, Act::Change(which), look)]);
        }
        let look = |on| if on { Look::Main } else { Look::Plain };
        let y = VIDEO_Y + 26.0 + (ROW_H - BUTTON_H) / 2.0;
        line(y, W - PAD, BACK, &[("Smooth", Act::Smooth(true), look(s.smooth)), ("Sharp", Act::Smooth(false), look(!s.smooth))]);
        line(FOOT_Y, PAD + width("Back"), BACK, &[("Back", Act::Back, Look::Plain)]);
        line(FOOT_Y, PAD + width("Back") + GAP + width(EASY), BACK, &[(EASY, Act::Easy, Look::Plain)]);
        if !s.defaults {
            line(SET_Y + 2.0 * ROW_H + 10.0, W - PAD, BACK, &[("Reset", Act::ResetKeys, Look::Plain)]);
        }
        return out;
    }
    let (y, right) = (CARD_AT.y + (CARD_AT.h - BUTTON_H) / 2.0, CARD_AT.x + CARD_AT.w - 14.0);
    if m.live.is_some() {
        line(y, right, CARD, &[("Stop", Act::Share, Look::Danger)]);
    } else {
        let sound = if m.sound { "Sound on" } else { "Sound off" };
        line(y, right, CARD, &[("Share", Act::Share, Look::Main), (sound, Act::Sound, Look::Plain)]);
    }
    for (i, p) in m.people.iter().enumerate() {
        let mut list = vec![];
        if p.watched {
            list.push(("Close", Act::Unwatch, Look::Plain));
        } else if p.live.is_some() {
            list.push(("Watch", Act::Watch(p.id), Look::Main));
        }
        if m.mine {
            list.push(("Remove", Act::Remove(p.id), Look::Plain));
        }
        line(row(i + 1).y + (ROW_H - BUTTON_H) / 2.0, W - PAD, BACK, &list);
    }
    let people = m.people.len() + 1;
    if m.mine && people < MAX_PEOPLE {
        line(row(people).y + (ROW_H - BUTTON_H) / 2.0, W - PAD, BACK, &[("Invite", Act::Invite, Look::Main)]);
    }
    let foot = match (people, m.mine) {
        (1, _) => ("Join with a code", Act::Join),
        (_, true) => ("Close room", Act::Leave),
        (_, false) => ("Leave room", Act::Leave),
    };
    line(FOOT_Y, PAD + width(foot.0), BACK, &[(foot.0, foot.1, Look::Plain)]);
    line(FOOT_Y, W - PAD, BACK, &[("Settings", Act::Settings, Look::Plain)]);
    out
}

fn paint(p: &Pen, m: &Model, buttons: &[Button]) {
    // Where text on this line has to stop.
    let until = |a: Area| {
        let on_line = buttons.iter().filter(|b| b.at.y >= a.y && b.at.y < a.y + a.h);
        on_line.map(|b| b.at.x).fold(a.x + a.w, f32::min) - 10.0
    };
    p.logo(area(PAD, 18.0, 24.0, 24.0), if m.live.is_some() { RED } else { ACCENT }, if m.live.is_some() { TEXT } else { INK });
    p.left("BLINK", area(PAD + 33.0, 12.0, 120.0, 36.0), 22.0, true, TEXT);
    let online = m.people.iter().filter(|p| p.online).count();
    let status = match online {
        0 => "no friends online".to_string(),
        1 => "1 friend online".to_string(),
        n => format!("{n} friends online"),
    };
    p.right(&status, area(W - PAD - 200.0, 12.0, 200.0, 36.0), 12.5, false, if online > 0 { GREEN } else { MUTED });

    if let Some(e) = &m.easy {
        let (head, sub) = if e.first {
            ("Welcome to Blink", "Want an easier way to open it? Turn on what you like.")
        } else {
            ("Icons and startup", "Choose how you want to open Blink.")
        };
        p.left(head, area(PAD, 62.0, W - 2.0 * PAD, 24.0), 17.0, true, TEXT);
        p.left(sub, area(PAD, 88.0, W - 2.0 * PAD, 20.0), 12.5, false, MUTED);
        let rows = [
            ("Desktop icon", "Open Blink from your desktop"),
            ("Windows search", "Find it in Start and the search bar"),
            ("Start with Windows", "Waits near the clock, ready for your shortcuts"),
        ];
        for (i, (head, sub)) in rows.into_iter().enumerate() {
            let r = area(PAD, EASY_Y + i as f32 * ROW_H, W - 2.0 * PAD, ROW_H);
            p.fill(area(r.x, r.y, r.w, 1.0), 0.0, RULE);
            let w = until(r) - r.x;
            p.left(head, area(r.x, r.y + 6.0, w, 19.0), 14.0, true, TEXT);
            p.left(sub, area(r.x, r.y + 24.0, w, 17.0), 12.0, false, MUTED);
        }
        let y = EASY_Y + 3.0 * ROW_H;
        p.fill(area(PAD, y, W - 2.0 * PAD, 1.0), 0.0, RULE);
        let (note, c) = match &e.problem {
            Some(t) => (t.as_str(), RED),
            None if e.first => ("You can change these later in Settings.", MUTED),
            None => ("If you move Blink.exe, open it once from its new place and these will follow.", MUTED),
        };
        p.lines(note, area(PAD, y + 14.0, W - 2.0 * PAD, 40.0), 12.5, c);
        return;
    }
    if let Some(s) = &m.settings {
        p.left("SHORTCUTS", area(PAD, 60.0, 200.0, 22.0), 12.5, true, MUTED);
        let rows = [("Share your screen", "Opens the menu. Press again to stop"), ("Watch a friend", "Lets you choose if several are live")];
        for (i, (head, sub)) in rows.into_iter().enumerate() {
            let r = area(PAD, SET_Y + i as f32 * ROW_H, W - 2.0 * PAD, ROW_H);
            p.fill(area(r.x, r.y, r.w, 1.0), 0.0, RULE);
            let w = until(r) - r.x;
            p.left(head, area(r.x, r.y + 6.0, w, 19.0), 14.0, true, TEXT);
            p.left(sub, area(r.x, r.y + 24.0, w, 17.0), 12.0, false, MUTED);
        }
        let y = SET_Y + 2.0 * ROW_H;
        p.fill(area(PAD, y, W - 2.0 * PAD, 1.0), 0.0, RULE);
        let (note, c) = match (&s.note, s.changing) {
            (Some((n, bad)), _) => (n.as_str(), if *bad { RED } else { GREEN }),
            (None, Some(_)) => ("Press the new shortcut, or Esc to cancel. If nothing happens, another app is already using it.", TEXT),
            (None, None) => ("Shortcuts work in every app, even in a game. Click one to change it.", MUTED),
        };
        p.lines(note, area(PAD, y + 14.0, W - 2.0 * PAD - 80.0, 60.0), 12.5, c);
        p.left("VIDEO", area(PAD, VIDEO_Y, 200.0, 22.0), 12.5, true, MUTED);
        let r = area(PAD, VIDEO_Y + 26.0, W - 2.0 * PAD, ROW_H);
        p.fill(area(r.x, r.y, r.w, 1.0), 0.0, RULE);
        let w = until(r) - r.x;
        let (head, sub) = if s.smooth { ("Frame rate first", "Up to 720p, lighter to send") } else { ("Picture quality first", "Up to 1080p") };
        p.left(head, area(r.x, r.y + 6.0, w, 19.0), 14.0, true, TEXT);
        p.left(if s.sharing { "From your next share on" } else { sub }, area(r.x, r.y + 24.0, w, 17.0), 12.0, false, MUTED);
        p.lines("Is the live choppy? Limit the game's frame rate a little, so the graphics card has time for both.",
            area(PAD, r.y + ROW_H + 2.0, W - 2.0 * PAD, 36.0), 12.5, MUTED);
        p.right(&format!("Blink {}", env!("CARGO_PKG_VERSION")), area(W - PAD - 200.0, FOOT_Y, 200.0, BUTTON_H), 12.0, false, FAINT);
        return;
    }
    p.fill(CARD_AT, 7.0, CARD);
    p.outline(CARD_AT, 7.0, if m.live.is_some() { RED } else { LINE });
    let (head, sub) = match m.live {
        Some(0) => ("You're live", "Nobody watching yet".to_string()),
        Some(n) => ("You're live", format!("{n} watching")),
        None => ("Share your screen", m.share_key.as_ref().map_or("Pick a window or screen".into(), |k| format!("{k} from any app"))),
    };
    let x = CARD_AT.x + 14.0;
    let w = until(CARD_AT) - x;
    p.left(head, area(x, CARD_AT.y + 12.0, w, 22.0), 15.0, true, TEXT);
    p.left(&sub, area(x, CARD_AT.y + 34.0, w, 20.0), 12.5, false, MUTED);

    p.left("ROOM", area(PAD, ROOM_Y, 100.0, 22.0), 12.5, true, MUTED);
    p.left(&format!("{} of {MAX_PEOPLE}", m.people.len() + 1), area(PAD + 48.0, ROOM_Y, 100.0, 22.0), 12.5, false, MUTED);
    if let Some(k) = &m.watch_key {
        p.right(&format!("{k} to watch"), area(W - PAD - 220.0, ROOM_Y, 220.0, 22.0), 12.5, false, MUTED);
    }
    for i in 0..MAX_PEOPLE {
        let r = row(i);
        p.fill(area(r.x, r.y, r.w, 1.0), 0.0, RULE);
        let icon = area(r.x, r.y + 9.0, 30.0, 30.0);
        let x = icon.x + icon.w + 11.0;
        let w = until(r) - x;
        let who = if i == 0 { None } else { m.people.get(i - 1) };
        if i > 0 && who.is_none() {
            p.outline(icon, 6.0, LINE);
            p.left("Empty seat", area(x, r.y, w, r.h), 13.0, false, FAINT);
            continue;
        }
        let name = who.map_or(&m.me, |p| &p.name);
        let (note, c) = match who {
            None if m.mine && !m.people.is_empty() => ("You · room creator".to_string(), MUTED),
            None => ("You".to_string(), MUTED),
            Some(Person { live: Some(t), .. }) if t.is_empty() => ("Live".to_string(), RED),
            Some(Person { live: Some(t), .. }) => (format!("Live · {t}"), RED),
            Some(Person { online: true, .. }) => ("Online".to_string(), GREEN),
            Some(_) => ("Offline".to_string(), MUTED),
        };
        let on = who.is_none_or(|p| p.online);
        p.fill(icon, 6.0, if on { TINT } else { RULE });
        let letter: String = name.chars().take(1).flat_map(char::to_uppercase).collect();
        p.centre(&letter, icon, 14.0, true, if on { TEXT } else { MUTED });
        p.left(name, area(x, r.y + 6.0, w, 19.0), 14.0, true, if on { TEXT } else { MUTED });
        p.left(&note, area(x, r.y + 24.0, w, 17.0), 12.0, false, c);
    }
}

fn scale(h: HWND) -> f32 {
    unsafe { GetDpiForWindow(h) as f32 / 96.0 }
}

pub fn create(inst: HINSTANCE, model: Model) -> Result<HWND> {
    unsafe {
        let m = monitor_rect(MonitorFromPoint(cursor(), MONITOR_DEFAULTTOPRIMARY));
        // Created on the right screen first, so Windows reports that screen's scale.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), CLASS, w!("Blink"), STYLE, m.left + 10, m.top + 10, 10, 10, None, None, Some(inst), None,
        )?;
        dark_title(hwnd);
        let (w, h) = outer(scale(hwnd));
        let (x, y) = (m.left + (m.right - m.left - w) / 2, m.top + (m.bottom - m.top - h) / 2);
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        STATE.set(Some(State { hwnd, model, pool: vec![], shown: vec![], hover: None }));
        sync();
        Ok(hwnd)
    }
}

fn outer(scale: f32) -> (i32, i32) {
    let mut r = RECT { left: 0, top: 0, right: (W * scale) as i32, bottom: (H * scale) as i32 };
    let _ = unsafe { AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), (96.0 * scale) as u32) };
    (r.right - r.left, r.bottom - r.top)
}

pub fn open(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn update(model: Model) {
    let changed = STATE.with_borrow_mut(|s| {
        s.as_mut().is_some_and(|s| {
            let new = s.model != model;
            s.model = model;
            new
        })
    });
    if changed {
        sync();
    }
}

/// Lets Tab, Enter, Space and Esc work. True if the message was handled.
pub fn dialog_key(m: &MSG) -> bool {
    let look = |s: &State| (s.hwnd, s.model.settings.as_ref().is_some_and(|s| s.changing.is_some()));
    let Some((h, changing)) = STATE.with_borrow(|s| s.as_ref().map(look)) else { return false };
    let ours = m.hwnd == h || unsafe { IsChild(h, m.hwnd) }.as_bool();
    if changing && ours && (WM_KEYFIRST..=WM_KEYLAST).contains(&m.message) {
        let held_down = m.lParam.0 >> 30 & 1 != 0;
        let key = m.wParam.0 as u16;
        if matches!(m.message, WM_KEYDOWN | WM_SYSKEYDOWN) && !held_down && !keys::is_modifier(key) {
            post(if key == VK_ESCAPE.0 { UiMsg::NewKey(None) } else { UiMsg::NewKey(Some(Hotkey::pressed(key))) });
        }
        return true;
    }
    unsafe { IsWindowVisible(h).as_bool() && IsDialogMessageW(h, m).as_bool() }
}

/// Brings the Windows buttons in line with the model.
fn sync() {
    let Some(mut s) = state() else { return };
    let k = scale(s.hwnd);
    s.shown = buttons(&s.model);
    unsafe {
        while s.pool.len() < s.shown.len() {
            let id = HMENU((FIRST_ID + s.pool.len()) as _);
            let style = WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32);
            let Ok(b) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("BUTTON"), w!(""), style, 0, 0, 1, 1, Some(s.hwnd), Some(id), None, None)
            else { return };
            s.pool.push(b);
        }
        let (pool, shown) = (s.pool.clone(), s.shown.clone());
        STATE.set(Some(s.clone()));
        for (i, h) in pool.iter().enumerate() {
            let Some(b) = shown.get(i) else {
                if GetFocus() == *h {
                    let _ = SetFocus(Some(s.hwnd));
                }
                let _ = ShowWindow(*h, SW_HIDE);
                continue;
            };
            let px = |v: f32| (v * k).round() as i32;
            let _ = SetWindowTextW(*h, &wide(&b.label));
            let _ = SetWindowPos(*h, None, px(b.at.x), px(b.at.y), px(b.at.w), px(b.at.h), SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(*h), None, false);
        }
        let _ = InvalidateRect(Some(s.hwnd), None, false);
    }
}

fn set_hover(to: Option<usize>) {
    let Some(s) = state() else { return };
    if s.hover == to {
        return;
    }
    STATE.with_borrow_mut(|x| x.as_mut().map(|x| x.hover = to));
    unsafe {
        for h in [s.hover, to].into_iter().flatten().filter_map(|i| s.pool.get(i)) {
            let _ = InvalidateRect(Some(*h), None, false);
        }
        // Windows doesn't say when the mouse leaves a child window, so look now and then until it has.
        if to.is_some() {
            SetTimer(Some(s.hwnd), 1, 80, None);
        } else {
            let _ = KillTimer(Some(s.hwnd), 1);
        }
    }
}

fn press(i: usize) {
    if let Some(act) = state().and_then(|s| s.shown.get(i).map(|b| b.act)) {
        post(UiMsg::Act(act));
    }
}

pub extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                if let Some(s) = state() {
                    skin::draw(dc, r, scale(hwnd), BACK, |p| paint(p, &s.model, &s.shown));
                }
                let _ = EndPaint(hwnd, &ps);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_DRAWITEM => {
                let d = &*(lp.0 as *const DRAWITEMSTRUCT);
                let i = (d.CtlID as usize).wrapping_sub(FIRST_ID);
                if let Some(s) = state() && let Some(b) = s.shown.get(i) {
                    let t = Touch::new(d.itemState.0, s.hover == Some(i));
                    skin::button(d.hDC, d.rcItem, scale(hwnd), b.behind, &b.label, b.look, t);
                }
                return LRESULT(1);
            }
            WM_SETCURSOR => {
                let over = HWND(wp.0 as _);
                set_hover(state().and_then(|s| s.pool.iter().position(|h| *h == over)));
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_TIMER => {
                let under = WindowFromPoint(cursor());
                set_hover(state().and_then(|s| s.pool.iter().position(|h| *h == under)));
            }
            WM_COMMAND => match wp.0 & 0xffff {
                // Enter goes to the focused button.
                1 => {
                    let f = GetFocus();
                    if let Some(i) = state().and_then(|s| s.pool.iter().position(|h| *h == f)) {
                        press(i);
                    }
                }
                // Esc: one step back.
                2 if state().is_some_and(|s| s.model.settings.is_some() || s.model.easy.is_some()) => post(UiMsg::Act(Act::Back)),
                2 => post(UiMsg::CloseHome),
                id if id >= FIRST_ID && wp.0 >> 16 == BN_CLICKED as usize => press(id - FIRST_ID),
                _ => {}
            },
            WM_ACTIVATE if wp.0 as u32 & 0xffff == WA_INACTIVE => {
                if state().is_some_and(|s| s.model.settings.is_some_and(|s| s.changing.is_some())) {
                    post(UiMsg::NewKey(None));
                }
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_CLOSE => post(UiMsg::CloseHome),
            WM_DPICHANGED => {
                let r = *(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                sync();
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(mine: bool, people: usize) -> Model {
        let person = |i| Person {
            id: iroh::SecretKey::generate().public(),
            name: format!("Friend {i}"),
            online: true,
            live: Some("A game".into()),
            watched: i == 0,
        };
        Model {
            me: "Me".into(), mine, people: (0..people).map(person).collect(), live: None, sound: true,
            share_key: Some("Ctrl+Shift+F9".into()), watch_key: None, settings: None, easy: None,
        }
    }

    #[test]
    fn buttons_fit_and_never_overlap() {
        for mine in [true, false] {
            for people in 0..MAX_PEOPLE {
                for live in [None, Some(2)] {
                    let all = buttons(&Model { live, ..model(mine, people) });
                    for (i, a) in all.iter().enumerate() {
                        let a = a.at;
                        assert!(a.x >= PAD && a.x + a.w <= W - PAD + 0.1 && a.y + a.h <= H, "{a:?}");
                        for b in &all[i + 1..] {
                            let b = b.at;
                            assert!(a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn settings_buttons_fit() {
        for changing in [None, Some(Which::Share), Some(Which::Watch)] {
            let s = Settings { keys: ["Ctrl+Shift+Alt+Page Down".into(), "F8".into()], changing, note: None, defaults: false, smooth: true, sharing: false };
            let all = buttons(&Model { settings: Some(s), ..model(true, 2) });
            assert_eq!(all.len(), 7);
            assert!(all.iter().all(|b| b.at.x >= PAD && b.at.x + b.at.w <= W - PAD + 0.1), "{all:?}");
        }
    }

    #[test]
    fn each_way_to_open_blink_can_be_turned_on_and_off() {
        for first in [true, false] {
            let e = Easy { on: [true, false, true], first, problem: None };
            let acts: Vec<_> = buttons(&Model { easy: Some(e), ..model(true, 2) }).iter().map(|b| b.act).collect();
            assert_eq!(acts, [Act::Turn(Way::Desktop, false), Act::Turn(Way::Search, true), Act::Turn(Way::Startup, false), Act::Back]);
        }
    }

    #[test]
    fn only_the_creator_can_invite_and_remove() {
        let has = |m: &Model, f: fn(&Act) -> bool| buttons(m).iter().any(|b| f(&b.act));
        let invite = |a: &Act| *a == Act::Invite;
        let remove = |a: &Act| matches!(a, Act::Remove(_));
        assert!(has(&model(true, 1), invite) && has(&model(true, 1), remove));
        assert!(!has(&model(false, 1), invite) && !has(&model(false, 1), remove));
        assert!(!has(&model(true, MAX_PEOPLE - 1), invite), "the room is full");
        assert!(has(&model(true, 0), |a| *a == Act::Join) && !has(&model(true, 1), |a| *a == Act::Join));
    }
}
