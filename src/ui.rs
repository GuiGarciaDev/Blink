//! Tray icon, global hotkeys, on-screen badges, and the glue between everything.
use crate::{audio::{self, PlayCtl}, chooser, code, code_ui::{self, Mode}, easy::Place, home::{self, Act}, keys::{self, Hotkey, Which}, log, net::*, picker, profile::Video, room::MAX_PEOPLE, share::{self, ShareCtl, Signal, Source}, skin::{ACCENT, BACK, RED, TEXT, gdi}, viewer, win::*};
use anyhow::Result;
use iroh::EndpointId;
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{Arc, atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering}, mpsc::{Sender, channel}},
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{HiDpi::GetDpiForWindow, Shell::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, PCWSTR, w},
};

pub enum UiMsg {
    ShareKey,
    WatchKey,
    TrayMenu,
    Menu(u32),
    /// The source, and whether to send its sound.
    Picked(Source, bool),
    ClosePicker,
    HideToast,
    /// Open the main window.
    Hello,
    CloseHome,
    /// New keys for the shortcut being changed, or none to cancel.
    NewKey(Option<Hotkey>),
    /// Whom to watch from now on, if anyone.
    Chosen(Option<EndpointId>),
    CloseChooser,
    /// How loud a friend should be from now on.
    Volume(EndpointId, u32),
    /// A button in the main window.
    Act(Act),
    ShareEnded(Option<String>),
    ViewerClosed(EndpointId, Option<String>),
    Net(Event),
    /// Test hooks.
    Join(String),
    CopyCode(String),
    CloseCode,
    /// Test hook: open the empty entry window.
    JoinWindow,
    Leave,
    Invite,
    /// The taskbar was restarted and forgot our icon.
    TaskbarBack,
    Quit,
}

const WM_WAKE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_HELLO: u32 = WM_APP + 3;
const HK_SHARE: i32 = 1;
const HK_WATCH: i32 = 2;
const HK: [i32; 2] = [HK_SHARE, HK_WATCH];
const M_SHARE: u32 = 10;
const M_INVITE: u32 = 11;
const M_JOIN: u32 = 12;
const M_QUIT: u32 = 13;
const M_LEAVE: u32 = 14;
const M_OPEN: u32 = 15;
const M_SETTINGS: u32 = 16;
const M_FRIEND: u32 = 100;
const M_REMOVE: u32 = 200;

static MAIN: AtomicIsize = AtomicIsize::new(0);
static QUEUE: std::sync::Mutex<VecDeque<UiMsg>> = std::sync::Mutex::new(VecDeque::new());

/// Safe from any thread. Work happens in the main loop, never inside a window callback.
pub fn post(m: UiMsg) {
    QUEUE.lock().unwrap().push_back(m);
    let h = MAIN.load(Ordering::Relaxed);
    if h != 0 {
        let _ = unsafe { PostMessageW(Some(HWND(h as _)), WM_WAKE, WPARAM(0), LPARAM(0)) };
    }
}

/// 0.3.0 -> 300
fn build_number() -> isize {
    env!("CARGO_PKG_VERSION").split('.').filter_map(|p| p.parse::<isize>().ok()).fold(0, |n, p| n * 10 + p)
}

/// The message Windows sends to every app when the taskbar starts.
fn taskbar_message() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

pub fn is_running() -> bool {
    unsafe { FindWindowW(w!("BlinkMain"), None) }.is_ok()
}

/// Handles Blink being opened while a copy is already running. True means this one should close.
pub fn already_running() -> bool {
    unsafe {
        let Ok(h) = FindWindowW(w!("BlinkMain"), None) else { return false };
        let ask = |greet: usize| {
            let mut answer = 0usize;
            SendMessageTimeoutW(h, WM_HELLO, WPARAM(greet), LPARAM(0), SMTO_ABORTIFHUNG, 1500, Some(&mut answer));
            answer as isize
        };
        if ask(0) == build_number() {
            // Let that copy bring its window to the front.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            ask(1);
            return true;
        }
        let q = w!("Another version of Blink is still open.\n\nClose it and use this one instead?");
        if MessageBoxW(None, q, w!("Blink"), MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND) != IDYES {
            return true;
        }
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        for _ in 0..50 {
            if !IsWindow(Some(h)).as_bool() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        // Let it finish saving and free its network port.
        std::thread::sleep(std::time::Duration::from_millis(500));
        false
    }
}

extern "system" fn mainproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if wp.0 as i32 == HK_SHARE => post(UiMsg::ShareKey),
        WM_HOTKEY if wp.0 as i32 == HK_WATCH => post(UiMsg::WatchKey),
        WM_TRAY if lp.0 as u32 == WM_LBUTTONUP => post(UiMsg::ShareKey),
        WM_TRAY if lp.0 as u32 == WM_RBUTTONUP => post(UiMsg::TrayMenu),
        WM_HELLO => {
            if wp.0 != 0 {
                post(UiMsg::Hello);
            }
            return LRESULT(build_number());
        }
        WM_TIMER => post(UiMsg::HideToast),
        WM_CLOSE | WM_ENDSESSION => post(UiMsg::Quit),
        _ if msg == taskbar_message() => post(UiMsg::TaskbarBack),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

/// A small label in the corner that never takes clicks and never shows up in the shared video.
struct Badge {
    hwnd: HWND,
    slot: i32,
}

thread_local!(static BADGES: RefCell<Vec<(isize, String, COLORREF)>> = const { RefCell::new(vec![]) });

impl Badge {
    fn new(inst: HINSTANCE, slot: i32) -> Result<Self> {
        unsafe {
            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
            let hwnd = CreateWindowExW(ex, w!("BlinkBadge"), w!(""), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None)?;
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA)?;
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            round_corners(hwnd);
            Ok(Self { hwnd, slot })
        }
    }

    fn show(&self, s: &str, dot: COLORREF) {
        BADGES.with_borrow_mut(|b| {
            b.retain(|x| x.0 != self.hwnd.0 as isize);
            b.push((self.hwnd.0 as isize, s.to_string(), dot));
        });
        unsafe {
            let k = GetDpiForWindow(self.hwnd) as i32;
            let px = |v: i32| v * k / 96;
            let f = font(px(15), true);
            let dc = GetDC(Some(self.hwnd));
            let w = text(dc, s, RECT::default(), f, COLORREF(0), DT_CALCRECT) .max(measure(dc, s, f)) + px(46);
            ReleaseDC(Some(self.hwnd), dc);
            let _ = DeleteObject(f.into());
            let m = monitor_rect(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY));
            let y = m.top + px(16) + self.slot * px(46);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), m.right - w - px(16), y, w, px(38), SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    fn hide(&self) {
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }
}

fn measure(dc: HDC, s: &str, f: HFONT) -> i32 {
    unsafe {
        let old = SelectObject(dc, f.into());
        let mut r = RECT::default();
        let mut w: Vec<u16> = s.encode_utf16().collect();
        DrawTextW(dc, &mut w, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(dc, old);
        r.right
    }
}

extern "system" fn badgeproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg != WM_PAINT {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        BADGES.with_borrow(|b| {
            let Some((_, s, dot)) = b.iter().find(|x| x.0 == hwnd.0 as isize) else { return };
            let k = GetDpiForWindow(hwnd) as i32;
            let px = |v: i32| v * k / 96;
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            fill(dc, r, gdi(BACK));
            let b = CreateSolidBrush(*dot);
            let old = SelectObject(dc, b.into());
            let c = r.bottom / 2;
            let _ = Ellipse(dc, px(14), c - px(5), px(24), c + px(5));
            SelectObject(dc, old);
            let _ = DeleteObject(b.into());
            let f = font(px(15), true);
            r.left = px(32);
            text(dc, s, r, f, gdi(TEXT), DT_LEFT | DT_VCENTER);
            let _ = DeleteObject(f.into());
        });
        let _ = EndPaint(hwnd, &ps);
        LRESULT(0)
    }
}

struct FriendView {
    id: EndpointId,
    name: String,
    online: bool,
    live: Option<String>,
    /// Higher means they started more recently.
    live_order: u32,
}

struct Watching {
    id: EndpointId,
    stop: Arc<AtomicBool>,
    signal: Arc<Signal>,
    play: Arc<PlayCtl>,
}

pub struct Settings {
    pub name: String,
    /// How to share when "sharp" and when "smooth".
    pub videos: [Video; 2],
    /// Frame rate before picture quality.
    pub smooth: bool,
    pub sound: bool,
    /// Tests only: with a shared window, send every app's sound as if sharing the screen.
    pub all_sound: bool,
    /// Wanted shortcuts: share, watch.
    pub keys: [Hotkey; 2],
    /// How loud each friend was last set.
    pub volumes: Vec<(EndpointId, u32)>,
    pub hotkeys: bool,
    pub private: bool,
    pub auto_watch: bool,
    pub background: bool,
    /// Started by Windows, so don't open the window.
    pub quiet: bool,
    /// Offer a desktop icon and the like when the window opens.
    pub offer: bool,
    /// Where those go. None in tests that aren't about them.
    pub place: Option<Place>,
}

struct App {
    net: Net,
    set: Settings,
    main: HWND,
    /// The shortcuts we really got: share, watch.
    keys: [Option<Hotkey>; 2],
    settings_open: bool,
    /// The page about a desktop icon and the like.
    easy: Option<home::Easy>,
    changing: Option<Which>,
    note: Option<(String, bool)>,
    chooser: HWND,
    lives: u32,
    picker: HWND,
    home: HWND,
    /// Said once per run that closing the window doesn't quit.
    told_about_tray: bool,
    watchers: u32,
    live: Badge,
    toast: Badge,
    /// We created this room, so we can invite and remove people.
    mine: bool,
    friends: Vec<FriendView>,
    share: Option<Arc<ShareCtl>>,
    /// A warmed-up capture thread, while the menu is open.
    prepared: Option<Sender<share::Start>>,
    watching: Option<Watching>,
}

impl App {
    fn say(&self, s: &str) {
        log!("ui: {s}");
        self.toast.show(s, gdi(ACCENT));
        unsafe { SetTimer(Some(self.main), 1, 6000, None) };
    }

    /// Starts a capture thread that gets the GPU ready and then waits for a choice.
    fn prepare(&mut self, guess: Option<Source>) -> Sender<share::Start> {
        let (tx, rx) = channel();
        let (net, video) = (self.net.clone(), self.set.videos[self.set.smooth as usize]);
        std::thread::spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let r = share::run(rx, guess, video, |f| net.send(Cmd::Video(f)));
            post(UiMsg::ShareEnded(r.err().map(|e| format!("Sharing stopped: {e:#}"))));
        });
        tx
    }

    fn start_share(&mut self, s: Source, sound: bool) {
        self.stop_share();
        let ctl = ShareCtl::new();
        let title: String = if self.set.private { "test".into() } else { picker::title_of(s) };
        self.net.send(Cmd::ShareStart { title, ctl: ctl.clone() });
        let ready = match self.prepared.take() {
            Some(p) => p,
            None => self.prepare(None),
        };
        let _ = ready.send((s, ctl.clone()));
        if sound {
            let from = if self.set.all_sound { Source::Monitor(0) } else { s };
            let (net, c) = (self.net.clone(), ctl.clone());
            std::thread::spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if let Err(e) = audio::capture(from, c, |s| net.send(Cmd::Sound(s))) {
                    log!("sound: capture stopped: {e:#}");
                }
            });
        }
        self.share = Some(ctl);
        self.watchers = 0;
        self.live.show("LIVE  ·  nobody watching yet", gdi(RED));
    }

    fn close_picker(&mut self) {
        picker::hide(self.picker);
        self.prepared = None;
    }

    fn stop_share(&mut self) {
        if let Some(c) = self.share.take() {
            c.stop();
            self.net.send(Cmd::ShareStop);
            self.live.hide();
        }
    }

    fn watch(&mut self, id: EndpointId) {
        self.unwatch();
        let Some(f) = self.friends.iter().find(|f| f.id == id) else { return };
        let (tx, rx) = channel();
        let (stop, signal) = (Arc::new(AtomicBool::new(false)), Arc::new(Signal::new()));
        let s = signal.clone();
        let (sound_tx, sound_rx) = channel();
        *self.net.sink.lock().unwrap() = Some(Sink::new(
            id,
            Box::new(move |f| {
                let _ = tx.send(f);
                s.set();
            }),
            Box::new(move |p| drop(sound_tx.send(p))),
        ));
        let play = Arc::new(PlayCtl {
            stop: AtomicBool::new(false),
            volume: AtomicU32::new(self.set.volumes.iter().find(|v| v.0 == id).map_or(100, |v| v.1)),
            silent: self.set.background,
        });
        let p = play.clone();
        std::thread::spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if let Err(e) = audio::play(sound_rx, p) {
                log!("sound: playback stopped: {e:#}");
            }
        });
        // Ask right away: the first picture travels while the window is still being created.
        self.net.send(Cmd::Watch(id));
        let o = viewer::Options {
            title: format!("{} – Blink", f.name),
            asked_at: Instant::now(),
            stop: stop.clone(),
            signal: signal.clone(),
            play: play.clone(),
            on_volume: Box::new(move |v| post(UiMsg::Volume(id, v))),
            background: self.set.background,
        };
        let net = self.net.clone();
        std::thread::spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let r = viewer::run(o, rx, || net.send(Cmd::Internal(Internal::AskKey(id))));
            post(UiMsg::ViewerClosed(id, r.err().map(|e| format!("Can't show the video: {e:#}"))));
        });
        self.watching = Some(Watching { id, stop, signal, play });
    }

    fn unwatch(&mut self) {
        if let Some(w) = self.watching.take() {
            w.stop.store(true, Ordering::Relaxed);
            w.signal.set();
            w.play.stop.store(true, Ordering::Relaxed);
            *self.net.sink.lock().unwrap() = None;
            self.net.send(Cmd::Unwatch(w.id));
            self.net.send(Cmd::SaveVolumes(self.set.volumes.clone()));
        }
    }

    fn join_window(&self, text: &str) {
        let note = if text.is_empty() { "" } else { "Filled in from what you copied." };
        if let Err(e) = code_ui::open(Mode::Join, text, note) {
            self.say(&format!("Couldn't open the window: {e}"));
        }
    }

    fn remove(&self, id: EndpointId) {
        let Some(f) = self.friends.iter().find(|f| f.id == id) else { return };
        if self.confirm(&format!("Remove {} from the room?", f.name)) {
            self.net.send(Cmd::Remove(id));
        }
    }

    fn key_name(&self, w: Which) -> Option<String> {
        self.keys[w as usize].map(|k| k.name())
    }

    /// Claims the wanted shortcuts from Windows and says so if it had to settle for others.
    fn claim_keys(&mut self) {
        if self.set.hotkeys {
            self.keys = keys::claim(self.main, HK, self.set.keys);
        }
        let names = self.keys.map(|k| k.map(|k| k.name()));
        log!("ui: shortcuts: share {:?}, watch {:?}", names[0], names[1]);
        tray(self.main, NIM_MODIFY, names[0].as_deref());
        self.note = self.conflict().or(self.note.take());
    }

    /// Says so if a wanted shortcut belongs to another app.
    fn conflict(&self) -> Option<(String, bool)> {
        let (want, got) = self.set.keys.into_iter().zip(self.keys).find(|(want, got)| *got != Some(*want))?;
        let instead = got.map_or("Pick a different one.".into(), |k| format!("Using {} instead.", k.name()));
        self.set.hotkeys.then(|| (format!("Another app is using {}. {instead}", want.name()), true))
    }

    fn save_keys(&mut self, new: [Hotkey; 2]) {
        self.changing = None;
        self.set.keys = new;
        self.net.send(Cmd::SaveKeys(new));
        self.note = Some(("Saved.".into(), false));
        self.claim_keys();
    }

    fn new_key(&mut self, k: Option<Hotkey>) {
        let Some(which) = self.changing else { return };
        let Some(k) = k else {
            self.changing = None;
            self.note = None;
            return self.claim_keys();
        };
        let i = which as usize;
        let bad = if let Some(p) = k.problem() {
            Some(p.to_string())
        } else if k == self.set.keys[1 - i] {
            Some(format!("{} is already your other shortcut. Try a different one.", k.name()))
        } else if !k.register(self.main, HK[i]) {
            Some(format!("Another app is using {}. Try a different one.", k.name()))
        } else {
            None
        };
        if bad.is_some() {
            // Keep waiting for a better one.
            self.note = bad.map(|b| (b, true));
            return;
        }
        let mut new = self.set.keys;
        new[i] = k;
        self.save_keys(new);
    }

    fn leave_settings(&mut self) {
        self.new_key(None);
        self.settings_open = false;
    }

    /// `first` is the offer when Blink is opened for the first time.
    fn open_easy(&mut self, first: bool) {
        let Some(p) = &self.set.place else { return };
        self.easy = Some(home::Easy { on: p.on(), first, problem: None });
    }

    fn close_easy(&mut self) {
        if self.easy.take().is_some_and(|e| e.first) {
            self.net.send(Cmd::SaveOffered);
        }
    }

    /// Several friends are live: let the user choose.
    fn ask_whom(&self, ids: &[EndpointId]) {
        let find = |id: &EndpointId| self.friends.iter().find(|f| f.id == *id);
        let mut items: Vec<_> = ids.iter().filter_map(find).map(|f| {
            let title = f.live.as_deref().unwrap_or("");
            let note = if title.is_empty() { "Live".into() } else { format!("Live · {title}") };
            chooser::Item { name: f.name.clone(), note, id: Some(f.id) }
        }).collect();
        if let Some(f) = self.watching.as_ref().and_then(|w| find(&w.id)) {
            items.push(chooser::Item { name: format!("Stop watching {}", f.name), note: String::new(), id: None });
        }
        chooser::show(self.chooser, items);
    }

    /// What the main window should show right now.
    fn model(&self) -> home::Model {
        let watched = self.watching.as_ref().map(|w| w.id);
        home::Model {
            me: self.set.name.clone(),
            mine: self.mine,
            people: self.friends.iter().map(|f| home::Person {
                id: f.id, name: f.name.clone(), online: f.online, live: f.live.clone(), watched: watched == Some(f.id),
            }).collect(),
            live: self.share.as_ref().map(|_| self.watchers),
            sound: self.set.sound,
            share_key: self.key_name(Which::Share),
            watch_key: self.key_name(Which::Watch),
            easy: self.easy.clone(),
            settings: self.settings_open.then(|| home::Settings {
                keys: [Which::Share, Which::Watch].map(|w| self.key_name(w).unwrap_or("None".into())),
                changing: self.changing,
                note: self.note.clone(),
                defaults: self.set.keys == keys::DEFAULTS,
                smooth: self.set.smooth,
                sharing: self.share.is_some(),
            }),
        }
    }

    fn confirm(&self, q: &str) -> bool {
        unsafe { MessageBoxW(Some(self.main), &wide(q), w!("Blink"), MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND) == IDYES }
    }

    fn menu(&self) {
        unsafe {
            let Ok(m) = CreatePopupMenu() else { return };
            let add = |id: u32, s: &str, flags| {
                let _ = AppendMenuW(m, flags, id as usize, &HSTRING::from(s));
            };
            add(M_OPEN, "Open Blink", MF_STRING);
            let share = if self.share.is_some() { "Stop sharing" } else { "Share…" };
            add(M_SHARE, &format!("{share}\t{}", self.key_name(Which::Share).unwrap_or_default()), MF_STRING);
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
            let people = self.friends.len() + 1;
            add(0, &format!("Room: {people} of {MAX_PEOPLE} people"), MF_GRAYED);
            for (i, f) in self.friends.iter().enumerate() {
                let (s, fl) = match (&f.live, f.online) {
                    (Some(_), _) => (format!("● Watch {}", f.name), MF_STRING),
                    (None, true) => (format!("{}  (online)", f.name), MF_GRAYED),
                    (None, false) => (format!("{}  (offline)", f.name), MF_GRAYED),
                };
                add(M_FRIEND + i as u32, &s, fl);
            }
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
            let on = |yes| if yes { MF_STRING } else { MF_GRAYED };
            let invite = if !self.mine {
                "Only the room's creator can invite"
            } else if people >= MAX_PEOPLE {
                "The room is full"
            } else {
                "Invite a friend…"
            };
            add(M_INVITE, invite, on(self.mine && people < MAX_PEOPLE));
            if people == 1 {
                add(M_JOIN, "Join a room with a code…", MF_STRING);
            } else {
                if self.mine && let Ok(sub) = CreatePopupMenu() {
                    for (i, f) in self.friends.iter().enumerate() {
                        let _ = AppendMenuW(sub, MF_STRING, (M_REMOVE + i as u32) as usize, &HSTRING::from(&f.name));
                    }
                    let _ = AppendMenuW(m, MF_POPUP, sub.0 as usize, w!("Remove from the room"));
                }
                add(M_LEAVE, if self.mine { "Close this room" } else { "Leave this room" }, MF_STRING);
            }
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
            add(M_SETTINGS, "Settings…", MF_STRING);
            add(M_QUIT, &format!("Quit Blink {}", env!("CARGO_PKG_VERSION")), MF_STRING);
            let p = cursor();
            let _ = SetForegroundWindow(self.main);
            let c = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, self.main, None);
            let _ = DestroyMenu(m);
            if c.0 != 0 {
                post(UiMsg::Menu(c.0 as u32));
            }
        }
    }

    fn net_event(&mut self, e: Event) {
        match e {
            Event::Invite(code) => match std::env::var_os("BLINK_INVITE_FILE") {
                Some(p) => {
                    use std::io::Write;
                    let f = std::fs::OpenOptions::new().create(true).append(true).open(p);
                    let _ = f.and_then(|mut f| writeln!(f, "{code}"));
                    if std::env::var_os("BLINK_TEST_CAPTURE").is_some() {
                        let _ = code_ui::open(Mode::Invite, &code, "Copied. Paste it in a chat.");
                    }
                }
                None => {
                    let note = if set_clipboard(self.main, &code).is_ok() { "Copied. Paste it in a chat." } else { "" };
                    if code_ui::open(Mode::Invite, &code, note).is_err() {
                        self.say(&format!("Your invite code: {code}"));
                    }
                }
            },
            Event::Joined { name, mine: true } => {
                if code_ui::mode() == Some(Mode::Invite) {
                    code_ui::close();
                }
                self.say(&format!("{name} joined your room"));
            }
            Event::Joined { name, mine: false } => {
                code_ui::close();
                self.say(&format!("You joined {name}'s room"));
            }
            Event::Removed => self.say("You're no longer in that room"),
            Event::Room { mine, others } => {
                self.mine = mine;
                let mut old = std::mem::take(&mut self.friends);
                for (id, name) in others {
                    let known = old.iter().position(|f| f.id == id).map(|i| old.swap_remove(i));
                    let (online, live, live_order) = known.map_or((false, None, 0), |f| (f.online, f.live, f.live_order));
                    self.friends.push(FriendView { id, name, online, live, live_order });
                }
            }
            Event::Problem(s) if code_ui::mode() == Some(Mode::Join) => {
                log!("ui: {s}");
                code_ui::status(&s, true, false);
            }
            Event::Problem(s) => self.say(&s),
            Event::Online { id, name } => {
                if let Some(f) = self.friends.iter_mut().find(|f| f.id == id) {
                    f.online = true;
                    f.name = name;
                }
            }
            Event::Offline { id } => {
                self.ended(id);
                if let Some(f) = self.friends.iter_mut().find(|f| f.id == id) {
                    f.online = false;
                }
            }
            Event::Live { id, title } => {
                let Some(f) = self.friends.iter_mut().find(|f| f.id == id) else { return };
                let name = f.name.clone();
                // A second connection to the same friend repeats the news.
                if f.live.replace(title).is_some() {
                    return;
                }
                self.lives += 1;
                f.live_order = self.lives;
                let others = self.friends.iter().any(|f| f.id != id && f.live.is_some());
                if self.set.auto_watch {
                    self.watch(id);
                } else {
                    let how = self.key_name(Which::Watch).unwrap_or("right-click the Blink icon".into());
                    let (too, what) = if others { (" too", "choose") } else { ("", "watch") };
                    self.say(&format!("{name} is live{too}  ·  {how} to {what}"));
                }
            }
            Event::Ended { id } => self.ended(id),
            Event::Watchers(n) => {
                log!("share: {n} watching");
                self.watchers = n;
                if self.share.is_some() {
                    let s = if n == 0 { "nobody watching".into() } else { format!("{n} watching") };
                    self.live.show(&format!("LIVE  ·  {s}"), gdi(RED));
                }
            }
        }
    }

    fn ended(&mut self, id: EndpointId) {
        if let Some(f) = self.friends.iter_mut().find(|f| f.id == id) {
            f.live = None;
        }
        if self.watching.as_ref().is_some_and(|w| w.id == id) {
            self.unwatch();
        }
    }

    /// Returns false when it's time to quit.
    fn handle(&mut self, m: UiMsg) -> bool {
        match m {
            UiMsg::ShareKey => {
                if self.share.is_some() {
                    self.stop_share();
                } else if picker::is_open() {
                    self.close_picker();
                } else {
                    let t = Instant::now();
                    picker::show(self.picker, self.set.private, self.set.sound);
                    log!("ui: picker open in {:?}", t.elapsed());
                    self.prepared = Some(self.prepare(picker::first()));
                }
            }
            UiMsg::WatchKey => {
                if chooser::is_open() {
                    chooser::hide(self.chooser);
                    return true;
                }
                let live: Vec<_> = self.friends.iter().filter(|f| f.live.is_some()).map(|f| (f.id, f.live_order)).collect();
                match on_watch_key(self.watching.as_ref().map(|w| w.id), live) {
                    Next::Nobody => self.say("Nobody is live right now"),
                    Next::Watch(id) => self.watch(id),
                    Next::Stop => self.unwatch(),
                    Next::Ask(ids) => self.ask_whom(&ids),
                }
            }
            UiMsg::CloseChooser => chooser::hide(self.chooser),
            UiMsg::Chosen(who) => {
                chooser::hide(self.chooser);
                match who.map(|id| (id, self.friends.iter().find(|f| f.id == id))) {
                    None => self.unwatch(),
                    Some((id, Some(f))) if f.live.is_some() => self.watch(id),
                    Some((_, Some(f))) => self.say(&format!("{} just stopped sharing", f.name)),
                    Some((_, None)) => {}
                }
            }
            UiMsg::Volume(id, v) => {
                self.set.volumes.retain(|x| x.0 != id);
                self.set.volumes.push((id, v));
            }
            UiMsg::NewKey(k) => self.new_key(k),
            UiMsg::Menu(M_SETTINGS) => {
                self.close_easy();
                self.settings_open = true;
                self.note = self.conflict();
                post(UiMsg::Hello);
            }
            UiMsg::Picked(s, sound) => {
                picker::hide(self.picker);
                self.set.sound = sound;
                self.start_share(s, sound);
            }
            UiMsg::ClosePicker => self.close_picker(),
            UiMsg::Hello | UiMsg::Menu(M_OPEN) => {
                home::update(self.model());
                home::open(self.home);
            }
            UiMsg::CloseHome => {
                self.close_easy();
                self.leave_settings();
                let _ = unsafe { ShowWindow(self.home, SW_HIDE) };
                if !std::mem::replace(&mut self.told_about_tray, true) {
                    self.say("Blink is still running  ·  right-click the Blink icon near the clock");
                }
            }
            UiMsg::Act(a) => match a {
                Act::Share => post(UiMsg::ShareKey),
                Act::Sound => self.set.sound = !self.set.sound,
                Act::Watch(id) => self.watch(id),
                Act::Unwatch => self.unwatch(),
                Act::Invite => post(UiMsg::Menu(M_INVITE)),
                Act::Join => post(UiMsg::Menu(M_JOIN)),
                Act::Leave => post(UiMsg::Menu(M_LEAVE)),
                Act::Remove(id) => self.remove(id),
                Act::Settings => post(UiMsg::Menu(M_SETTINGS)),
                Act::Easy => self.open_easy(false),
                Act::Turn(way, on) => {
                    if let (Some(p), Some(e)) = (&self.set.place, &mut self.easy) {
                        e.problem = p.set(way, on).err().map(|e| {
                            log!("easy: {way:?}: {e:#}");
                            e.to_string()
                        });
                        e.on = p.on();
                    }
                }
                Act::Back if self.easy.is_some() => self.close_easy(),
                Act::Back => self.leave_settings(),
                Act::Change(w) if self.changing == Some(w) => self.new_key(None),
                Act::Change(w) => {
                    // Let go of ours, or pressing them would trigger them instead of arriving here.
                    keys::release(self.main, HK);
                    self.changing = Some(w);
                    self.note = None;
                }
                Act::Smooth(on) => {
                    self.set.smooth = on;
                    self.net.send(Cmd::SaveSmooth(on));
                }
                Act::ResetKeys => self.save_keys(keys::DEFAULTS),
            },
            UiMsg::HideToast => {
                self.toast.hide();
                let _ = unsafe { KillTimer(Some(self.main), 1) };
            }
            UiMsg::ShareEnded(problem) => {
                // Only the current share matters; cancelled menus and old shares end here too.
                if self.share.as_ref().is_some_and(|c| problem.is_some() || c.stopped()) {
                    self.stop_share();
                }
                if let Some(p) = problem {
                    self.say(&p);
                }
            }
            UiMsg::ViewerClosed(id, problem) => {
                if self.watching.as_ref().is_some_and(|w| w.id == id && !w.stop.load(Ordering::Relaxed)) {
                    self.unwatch();
                }
                if let Some(p) = problem {
                    self.say(&p);
                }
            }
            UiMsg::TaskbarBack => tray(self.main, NIM_ADD, self.key_name(Which::Share).as_deref()),
            UiMsg::Net(e) => self.net_event(e),
            UiMsg::TrayMenu => self.menu(),
            UiMsg::Menu(M_SHARE) => post(UiMsg::ShareKey),
            UiMsg::Menu(M_INVITE) | UiMsg::Invite => self.net.send(Cmd::NewInvite),
            UiMsg::Menu(M_JOIN) => {
                // Fill the code in if it happens to be the last thing copied.
                let copied = clipboard_text(self.main).and_then(|t| code::find(&t));
                self.join_window(&copied.map_or(String::new(), |c| code::pretty(&c)));
            }
            UiMsg::Menu(M_QUIT) | UiMsg::Quit => return false,
            UiMsg::Menu(M_LEAVE) => {
                let q = if self.mine { "Close this room and disconnect everyone in it?" } else { "Leave this room? You'll need a new invite to come back." };
                if self.confirm(q) {
                    self.net.send(Cmd::Leave);
                }
            }
            UiMsg::Menu(i) if i >= M_REMOVE => {
                if let Some(id) = self.friends.get((i - M_REMOVE) as usize).map(|f| f.id) {
                    self.remove(id);
                }
            }
            UiMsg::Leave => self.net.send(Cmd::Leave),
            UiMsg::Menu(i) => {
                if let Some(id) = self.friends.get((i - M_FRIEND) as usize).map(|f| f.id) {
                    self.watch(id);
                }
            }
            UiMsg::Join(c) => {
                code_ui::status("Looking for your friend…", false, true);
                self.net.send(Cmd::Join(c));
            }
            UiMsg::CopyCode(c) => match set_clipboard(self.main, &c) {
                Ok(()) => code_ui::status("Copied. Paste it in a chat.", false, false),
                Err(e) => code_ui::status(&format!("Couldn't copy: {e}"), true, false),
            },
            UiMsg::CloseCode => code_ui::close(),
            UiMsg::JoinWindow => self.join_window(""),
        }
        true
    }
}

/// What the watch shortcut should do.
#[derive(PartialEq, Debug)]
enum Next<T> {
    Nobody,
    Watch(T),
    Stop,
    /// Newest first.
    Ask(Vec<T>),
}

/// `live` is everyone who is sharing, with a number that grows with each start.
fn on_watch_key<T: PartialEq + Copy>(watching: Option<T>, mut live: Vec<(T, u32)>) -> Next<T> {
    live.sort_by_key(|(_, order)| std::cmp::Reverse(*order));
    let others: Vec<T> = live.into_iter().map(|(id, _)| id).filter(|id| Some(*id) != watching).collect();
    match (watching, &others[..]) {
        (Some(_), []) => Next::Stop,
        (None, []) => Next::Nobody,
        (None, [one]) => Next::Watch(*one),
        _ => Next::Ask(others),
    }
}

fn tray(hwnd: HWND, what: NOTIFY_ICON_MESSAGE, key: Option<&str>) {
    unsafe {
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon(small_icon()),
            ..Default::default()
        };
        for (a, b) in d.szTip.iter_mut().zip(key.map_or("Blink".into(), |k| format!("Blink – {k} to share")).encode_utf16()) {
            *a = b;
        }
        let _ = Shell_NotifyIconW(what, &d);
    }
}

pub fn run(net: Net, set: Settings, started: Instant) -> Result<()> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = |name, proc: WNDPROC| {
            let c = WNDCLASSW {
                lpfnWndProc: proc,
                hInstance: inst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: name,
                ..Default::default()
            };
            RegisterClassW(&c);
        };
        class(w!("BlinkMain"), Some(mainproc));
        class(w!("BlinkBadge"), Some(badgeproc));
        class(picker::CLASS, Some(picker::wndproc));
        class(home::CLASS, Some(home::wndproc));
        class(chooser::CLASS, Some(chooser::wndproc));
        let main = CreateWindowExW(WINDOW_EX_STYLE(0), w!("BlinkMain"), w!("Blink"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None)?;
        let pick = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW, picker::CLASS, w!("Blink – choose what to share"), WS_POPUP,
            0, 0, 10, 10, None, None, Some(inst), None,
        )?;
        round_corners(pick);
        let choose = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW, chooser::CLASS, w!("Blink – who to watch"), WS_POPUP,
            0, 0, 10, 10, None, None, Some(inst), None,
        )?;
        round_corners(choose);
        if !set.private {
            let _ = SetWindowDisplayAffinity(pick, WDA_EXCLUDEFROMCAPTURE);
            let _ = SetWindowDisplayAffinity(choose, WDA_EXCLUDEFROMCAPTURE);
        }
        MAIN.store(main.0 as isize, Ordering::Relaxed);
        tray(main, NIM_ADD, None);
        let empty = home::Model {
            me: set.name.clone(), mine: true, people: vec![], live: None, sound: set.sound,
            share_key: None, watch_key: None, easy: None, settings: None,
        };
        let home = home::create(inst, empty)?;
        let mut app = App {
            home, told_about_tray: false, watchers: 0, net, main, keys: [None; 2], settings_open: false, easy: None, changing: None, note: None,
            chooser: choose, lives: 0, picker: pick, live: Badge::new(inst, 0)?, toast: Badge::new(inst, 1)?,
            mine: true, friends: vec![], share: None, prepared: None, watching: None, set,
        };
        app.claim_keys();
        if !app.set.background && !app.set.quiet {
            if app.set.offer {
                app.open_easy(true);
            }
            post(UiMsg::Hello);
        }
        log!("ui: ready {:?} after launch", started.elapsed());

        let mut msg = MSG::default();
        'main: loop {
            loop {
                let Some(m) = QUEUE.lock().unwrap().pop_front() else { break };
                if !app.handle(m) {
                    break 'main;
                }
            }
            home::update(app.model());
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                break;
            }
            if code_ui::dialog_key(&msg) || home::dialog_key(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        app.stop_share();
        app.unwatch();
        tray(main, NIM_DELETE, None);
        code_ui::close();
        let _ = DestroyWindow(app.home);
        crate::skin::release();
    }
    // Give the goodbye messages a moment to leave.
    std::thread::sleep(std::time::Duration::from_millis(150));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_key_only_asks_when_there_is_a_choice() {
        assert_eq!(on_watch_key::<u8>(None, vec![]), Next::Nobody);
        assert_eq!(on_watch_key(None, vec![(1, 5)]), Next::Watch(1));
        assert_eq!(on_watch_key(None, vec![(1, 5), (2, 9), (3, 7)]), Next::Ask(vec![2, 3, 1]));
        assert_eq!(on_watch_key(Some(1), vec![(1, 5)]), Next::Stop);
        assert_eq!(on_watch_key(Some(1), vec![(1, 5), (2, 3)]), Next::Ask(vec![2]));
    }
}
