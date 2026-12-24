//! Game sound: captured per app, so voice chat is never sent back to friends.
use crate::{log, pattern::Tones, share::{ShareCtl, Signal, Source, now_us}};
use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use opusic_c::{Application, Bitrate, Channels, Decoder, Encoder, SampleRate};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    mem::ManuallyDrop,
    sync::{Arc, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering}, mpsc::Receiver},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, S_OK},
        Media::Audio::*,
        System::{
            Com::{StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0}, *},
            Diagnostics::ToolHelp::*,
            Threading::{GetCurrentProcessId, WaitForSingleObject},
            Variant::VT_BLOB,
        },
        UI::WindowsAndMessaging::{EnumChildWindows, GetWindowThreadProcessId},
    },
    core::{BOOL, IUnknown, Interface, Ref, implement},
};

pub const RATE: usize = 48_000;
/// 10 ms of stereo sound.
const PACKET: usize = RATE / 100 * 2;
const KBPS: u32 = 160;

/// Friends already hear these through the call itself.
const VOICE_APPS: [&str; 6] =
    ["discord.exe", "discordptb.exe", "discordcanary.exe", "ts3client_win64.exe", "teamspeak.exe", "mumble.exe"];

#[derive(Clone)]
pub struct Sound {
    pub seq: u64,
    pub captured_us: u64,
    pub data: Bytes,
}

static SEQ: AtomicU64 = AtomicU64::new(1);

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 3, // 32-bit float
        nChannels: 2,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: RATE as u32 * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

const CONVERT: u32 = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

// ---------------------------------------------------------------- which apps to listen to

/// pid -> (parent, lowercase file name)
type Processes = HashMap<u32, (u32, String)>;

fn processes() -> Result<Processes> {
    let mut all = HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase();
            all.insert(e.th32ProcessID, (e.th32ParentProcessID, name));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    Ok(all)
}

fn ancestors(all: &Processes, pid: u32) -> Vec<u32> {
    let mut chain = vec![];
    let mut at = pid;
    while let Some((parent, _)) = all.get(&at) {
        if *parent == 0 || *parent == pid || chain.contains(parent) || chain.len() > 32 {
            break;
        }
        chain.push(*parent);
        at = *parent;
    }
    chain
}

/// Capturing a process also captures everything it started. So besides the voice apps and Blink,
/// anything that *started* one of them is off limits too (typically Explorer).
fn off_limits(all: &Processes, me: u32) -> HashSet<u32> {
    let mut out = HashSet::new();
    for (pid, (_, name)) in all {
        if *pid == me || VOICE_APPS.contains(&name.as_str()) {
            out.insert(*pid);
            out.extend(ancestors(all, *pid));
        } else if name == "explorer.exe" {
            out.insert(*pid);
        }
    }
    out
}

/// Keeps only allowed apps, and drops those already covered by a parent in the list.
fn choose(all: &Processes, playing: &HashSet<u32>, me: u32) -> HashSet<u32> {
    let no = off_limits(all, me);
    let ok: HashSet<u32> = playing.iter().filter(|p| **p != 0 && all.contains_key(p) && !no.contains(p)).copied().collect();
    ok.iter().filter(|p| !ancestors(all, **p).iter().any(|a| ok.contains(a))).copied().collect()
}

/// Every process with an open sound session on any output device.
fn playing() -> Result<HashSet<u32>> {
    let mut pids = HashSet::new();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..devices.GetCount()? {
            let Ok(m) = devices.Item(i)?.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
            let list = m.GetSessionEnumerator()?;
            for j in 0..list.GetCount()? {
                let Ok(s) = list.GetSession(j).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
                if s.IsSystemSoundsSession() != S_OK {
                    pids.insert(s.GetProcessId().unwrap_or(0));
                }
            }
        }
    }
    Ok(pids)
}

/// Store apps are drawn inside a shared host window; the real app owns a child window.
fn window_process(h: isize) -> u32 {
    extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let (host, found) = unsafe { &mut *(lp.0 as *mut (u32, u32)) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid != *host && pid != 0 {
            *found = pid;
        }
        (*found == 0).into()
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(HWND(h as _), Some(&mut pid)) };
    let host = processes().ok().and_then(|p| p.get(&pid).map(|x| x.1 == "applicationframehost.exe"));
    if host == Some(true) {
        let mut found = (pid, 0);
        let _ = unsafe { EnumChildWindows(Some(HWND(h as _)), Some(each), LPARAM(&mut found as *mut _ as isize)) };
        if found.1 != 0 {
            return found.1;
        }
    }
    pid
}

// ---------------------------------------------------------------- capturing

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Arc<Signal>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        self.0.set();
        Ok(())
    }
}

/// Listens to one app and whatever it started.
struct Tap {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    queue: VecDeque<f32>,
}

impl Tap {
    fn open(pid: u32, ready: &Signal) -> Result<Self> {
        unsafe {
            let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: pid,
                        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                    },
                },
            };
            // Never dropped as a PROPVARIANT: the data belongs to `params`, not to COM.
            let prop = ManuallyDrop::new(PROPVARIANT {
                Anonymous: PROPVARIANT_0 {
                    Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                        vt: VT_BLOB,
                        wReserved1: 0,
                        wReserved2: 0,
                        wReserved3: 0,
                        Anonymous: PROPVARIANT_0_0_0 {
                            blob: BLOB {
                                cbSize: size_of_val(&params) as u32,
                                pBlobData: &mut params as *mut _ as *mut u8,
                            },
                        },
                    }),
                },
            });
            let done = Arc::new(Signal::new());
            let handler: IActivateAudioInterfaceCompletionHandler = Activated(done.clone()).into();
            let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*prop), &handler)?;
            if WaitForSingleObject(done.handle(), 3000).0 != 0 {
                // Windows may still read these later, so they must outlive this call.
                std::mem::forget(op);
                Box::leak(Box::new(params));
                bail!("Windows didn't answer");
            }
            let (mut hr, mut unk) = (S_OK, None::<IUnknown>);
            op.GetActivateResult(&mut hr, &mut unk)?;
            hr.ok()?;
            let client: IAudioClient = unk.context("no audio client")?.cast()?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK | CONVERT, 200_000, 0, &format(), None)?;
            client.SetEventHandle(ready.handle())?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self { client, capture, queue: VecDeque::new() })
        }
    }

    fn drain(&mut self) -> Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut p, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture.GetBuffer(&mut p, &mut n, &mut flags, None, None)?;
                let len = n as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    self.queue.extend(std::iter::repeat_n(0.0, len));
                } else {
                    self.queue.extend(std::slice::from_raw_parts(p as *const f32, len));
                }
                self.capture.ReleaseBuffer(n)?;
            }
        }
        // Never build up delay, whatever happens.
        let extra = self.queue.len().saturating_sub(PACKET * 8);
        self.queue.drain(..extra);
        Ok(())
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// Takes the next 10 ms from every app and adds them up. `None` until enough has arrived.
/// With several apps, one spare packet absorbs small differences in when each one delivers.
fn mix(queues: &mut [&mut VecDeque<f32>]) -> Option<Vec<f32>> {
    let need = if queues.len() > 1 { PACKET * 2 } else { PACKET };
    if queues.iter().map(|q| q.len()).max()? < need {
        return None;
    }
    let mut out = vec![0.0f32; PACKET];
    for q in queues {
        let n = q.len().min(PACKET);
        for (o, s) in out.iter_mut().zip(q.drain(..n)) {
            *o += s;
        }
    }
    out.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
    Some(out)
}

/// Runs on its own thread for as long as the share lasts.
pub fn capture(source: Source, ctl: Arc<ShareCtl>, mut send: impl FnMut(Sound)) -> Result<()> {
    let mut enc = Encoder::new(Channels::Stereo, SampleRate::Hz48000, Application::LowDelay).map_err(|e| anyhow!("{e:?}"))?;
    let _ = enc.set_bitrate(Bitrate::Value(KBPS * 1000));
    let me = unsafe { GetCurrentProcessId() };
    let ready = Signal::new();
    let mut taps: HashMap<u32, Tap> = HashMap::new();
    let mut failed: HashSet<u32> = HashSet::new();
    let window = match source {
        Source::Window(h) => Some(window_process(h)),
        Source::Monitor(_) => None,
    };
    let mut scan = Instant::now() - Duration::from_secs(9);
    let mut quiet = 0u32;
    let mut packet = vec![0u8; 1100];
    while !ctl.stopped() {
        if scan.elapsed() > Duration::from_millis(500) {
            scan = Instant::now();
            let all = processes()?;
            // A shared window brings its own app's sound; a shared screen brings every app's.
            let want = match window {
                Some(pid) => choose(&all, &HashSet::from([pid]), me),
                None => choose(&all, &playing().unwrap_or_default(), me),
            };
            taps.retain(|pid, _| want.contains(pid));
            failed.retain(|pid| want.contains(pid));
            for pid in want {
                if taps.contains_key(&pid) || failed.contains(&pid) {
                    continue;
                }
                match Tap::open(pid, &ready) {
                    Ok(t) => drop(taps.insert(pid, t)),
                    Err(e) => {
                        log!("sound: can't listen to one app: {e:#}");
                        failed.insert(pid);
                    }
                }
            }
        }
        unsafe { WaitForSingleObject(ready.handle(), 100) };
        taps.retain(|_, t| t.drain().is_ok());
        let watched = ctl.watchers.load(Ordering::Relaxed) > 0;
        loop {
            let mut queues: Vec<_> = taps.values_mut().map(|t| &mut t.queue).collect();
            let Some(pcm) = mix(&mut queues) else { break };
            // Total silence isn't worth sending.
            quiet = if pcm.iter().all(|s| s.abs() < 1e-5) { quiet + 1 } else { 0 };
            if !watched || quiet > 20 {
                continue;
            }
            let n = enc.encode_float_to_slice(&pcm, &mut packet).map_err(|e| anyhow!("{e:?}"))?;
            send(Sound {
                seq: SEQ.fetch_add(1, Ordering::Relaxed),
                captured_us: now_us(),
                data: Bytes::copy_from_slice(&packet[..n]),
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- playing

/// The default speakers or headphones.
pub struct Output {
    client: IAudioClient,
    render: IAudioRenderClient,
    frames: u32,
    ready: Signal,
}

impl Output {
    pub fn open() -> Result<Self> {
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IAudioClient = en.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, CONVERT, 200_000, 0, &format(), None)?;
            let ready = Signal::new();
            client.SetEventHandle(ready.handle())?;
            let render = client.GetService()?;
            let frames = client.GetBufferSize()?;
            client.Start()?;
            Ok(Self { client, render, frames, ready })
        }
    }

    /// Waits until the device wants more, then lets `f` fill it. Returns samples still queued.
    pub fn fill(&self, f: impl FnOnce(&mut [f32])) -> Result<usize> {
        unsafe {
            WaitForSingleObject(self.ready.handle(), 100);
            let queued = self.client.GetCurrentPadding()?;
            let free = self.frames - queued;
            if free > 0 {
                let p = self.render.GetBuffer(free)? as *mut f32;
                let buf = std::slice::from_raw_parts_mut(p, free as usize * 2);
                buf.fill(0.0);
                f(buf);
                self.render.ReleaseBuffer(free, 0)?;
            }
            Ok(queued as usize * 2)
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// Evens out network timing: holds a little sound back, and more only if gaps actually happen.
struct Jitter {
    queue: VecDeque<f32>,
    target: usize,
    filling: bool,
}

impl Jitter {
    const MIN: usize = PACKET * 3;
    const MAX: usize = PACKET * 12;

    fn new() -> Self {
        Self { queue: VecDeque::new(), target: Self::MIN, filling: true }
    }

    fn push(&mut self, pcm: &[f32]) {
        self.queue.extend(pcm);
        // Too far behind the picture: catch up.
        if self.queue.len() > self.target + PACKET * 6 {
            let extra = self.queue.len() - self.target;
            self.queue.drain(..extra);
        }
    }

    fn pull(&mut self, out: &mut [f32], stream_alive: bool) {
        if self.filling && self.queue.len() < self.target {
            return;
        }
        self.filling = false;
        for o in out.iter_mut() {
            let Some(s) = self.queue.pop_front() else {
                self.filling = true;
                // A gap in the middle of sound means the network needs more slack.
                if stream_alive {
                    self.target = (self.target + PACKET).min(Self::MAX);
                }
                return;
            };
            *o = s;
        }
    }
}

pub struct PlayCtl {
    pub stop: AtomicBool,
    /// Percent.
    pub volume: AtomicU32,
    /// Decode and measure, but keep the speakers quiet (used by automated tests).
    pub silent: bool,
}

/// Runs on its own thread while a friend's screen is open.
pub fn play(rx: Receiver<Sound>, ctl: Arc<PlayCtl>) -> Result<()> {
    let mut dec = Decoder::new(Channels::Stereo, SampleRate::Hz48000).map_err(|e| anyhow!("{e:?}"))?;
    let mut j = Jitter::new();
    let mut next = 0u64;
    let mut last = Instant::now();
    let mut pcm = vec![0f32; PACKET];
    let mut report = Report::default();
    while !ctl.stop.load(Ordering::Relaxed) {
        // Reopening covers unplugged headphones and a changed default device.
        let out = match Output::open() {
            Ok(o) => o,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(500));
                while rx.try_recv().is_ok() {}
                continue;
            }
        };
        while !ctl.stop.load(Ordering::Relaxed) {
            while let Ok(s) = rx.try_recv() {
                if s.seq < next {
                    continue;
                }
                let lost = if next == 0 { 0 } else { s.seq - next };
                // Opus can hide a few missing packets. After a longer break, just carry on.
                for _ in 0..if lost <= 5 { lost } else { 0 } {
                    if dec.decode_float_to_slice(&[], &mut pcm, false).is_ok() {
                        j.push(&pcm);
                    }
                }
                next = s.seq + 1;
                last = Instant::now();
                if dec.decode_float_to_slice(&s.data, &mut pcm, false).is_ok() {
                    j.push(&pcm);
                    if ctl.silent {
                        report.add(&pcm, lost, s.captured_us, j.queue.len());
                    }
                }
            }
            let vol = ctl.volume.load(Ordering::Relaxed) as f32 / 100.0;
            let alive = last.elapsed() < Duration::from_millis(60);
            let r = out.fill(|buf| {
                j.pull(buf, alive);
                let v = if ctl.silent { 0.0 } else { vol };
                buf.iter_mut().for_each(|s| *s = (*s * v).clamp(-1.0, 1.0));
            });
            match r {
                Ok(q) => report.device = q,
                Err(_) => break,
            }
        }
    }
    report.flush();
    Ok(())
}

/// What a test run heard.
#[derive(Default)]
struct Report {
    tones: Tones,
    packets: u32,
    lost: u64,
    device: usize,
    delays: Vec<f64>,
    since: Option<Instant>,
}

impl Report {
    fn add(&mut self, pcm: &[f32], lost: u64, captured_us: u64, queued: usize) {
        self.tones.add(pcm);
        self.packets += 1;
        self.lost += lost;
        let waiting = (queued + self.device) as f64 / (RATE * 2) as f64 * 1000.0;
        self.delays.push(now_us().saturating_sub(captured_us) as f64 / 1000.0 + waiting);
        if self.since.get_or_insert_with(Instant::now).elapsed().as_secs() >= 5 {
            self.flush();
        }
    }
    fn flush(&mut self) {
        let Some(t) = self.since.take() else { return };
        self.delays.sort_by(f64::total_cmp);
        log!(
            "sound: {:.0} packets/s, {} lost, delay {:.0} ms, heard {}",
            self.packets as f64 / t.elapsed().as_secs_f64(), self.lost, self.delays[self.delays.len() / 2], self.tones.describe(),
        );
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Processes {
        // explorer(10) -> steam(20) -> game(21), discord(30) -> discord audio(31), browser(40) -> audio(41), blink(50)
        [(10, 1, "explorer.exe"), (20, 10, "steam.exe"), (21, 20, "game.exe"), (30, 10, "discord.exe"),
         (31, 30, "discord.exe"), (40, 10, "chrome.exe"), (41, 40, "chrome.exe"), (50, 10, "blink.exe")]
            .into_iter()
            .map(|(p, parent, n)| (p, (parent, n.to_string())))
            .collect()
    }

    #[test]
    fn screen_sound_never_includes_discord_or_blink() {
        let got = choose(&tree(), &HashSet::from([10, 21, 31, 41, 50]), 50);
        assert_eq!(got, HashSet::from([21, 41]));
    }

    #[test]
    fn an_app_is_not_captured_twice() {
        assert_eq!(choose(&tree(), &HashSet::from([20, 21]), 50), HashSet::from([20]));
    }

    #[test]
    fn a_launcher_that_started_discord_is_skipped() {
        let mut t = tree();
        t.insert(30, (20, "discord.exe".into()));
        assert_eq!(choose(&t, &HashSet::from([20, 21]), 50), HashSet::from([21]));
    }

    #[test]
    fn mixing_adds_apps_and_never_exceeds_full_volume() {
        let mut a: VecDeque<f32> = vec![0.75; PACKET * 2].into();
        let mut b: VecDeque<f32> = vec![0.75; PACKET / 2].into();
        let m = mix(&mut [&mut a, &mut b]).unwrap();
        assert_eq!((m[0], m[PACKET - 1]), (1.0, 0.75));
        assert!(mix(&mut [&mut a, &mut b]).is_none(), "keeps a spare packet");
    }

    #[test]
    fn playback_waits_then_grows_its_cushion_after_a_gap() {
        let mut j = Jitter::new();
        let mut out = vec![9.0; PACKET];
        j.push(&vec![1.0; PACKET]);
        j.pull(&mut out, true);
        assert_eq!(out[0], 9.0, "still filling");
        j.push(&vec![1.0; PACKET * 2]);
        for _ in 0..3 {
            j.pull(&mut out, true);
            assert_eq!(out[0], 1.0);
        }
        j.pull(&mut out, true);
        assert_eq!(j.target, Jitter::MIN + PACKET);
        j.push(&vec![1.0; PACKET * 40]);
        assert_eq!(j.queue.len(), j.target, "catches up when far behind");
    }
}
