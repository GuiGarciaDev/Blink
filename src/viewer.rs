//! The window that shows a friend's screen: GPU decode straight to the display.
use crate::{audio::PlayCtl, gpu::*, log, mixer, share::{Frame, Signal, now_us}, win::*};
use anyhow::{Context, Result};
use std::{
    cell::Cell,
    mem::ManuallyDrop,
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::Receiver},
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Direct3D11::*, Dxgi::{Common::*, *}, Gdi::*},
        Media::MediaFoundation::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{Interface, w},
};

struct Decoder {
    mft: IMFTransform,
    size: (u32, u32),
}

impl Decoder {
    fn new(g: &Gpu) -> Result<Self> {
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            mft.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, g.manager.as_raw() as usize)?;
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            mft.SetInputType(0, &t, 0)?;
            let mut d = Self { mft, size: (0, 0) };
            d.pick_output()?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            Ok(d)
        }
    }

    fn pick_output(&mut self) -> Result<()> {
        unsafe {
            let mut i = 0;
            loop {
                let t = self.mft.GetOutputAvailableType(0, i)?;
                i += 1;
                if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    self.mft.SetOutputType(0, &t, 0)?;
                    // The visible area; the decoder pads the height to a multiple of 16.
                    let mut area = MFVideoArea::default();
                    let b = std::slice::from_raw_parts_mut(&mut area as *mut _ as *mut u8, size_of::<MFVideoArea>());
                    self.size = if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, b, None).is_ok() {
                        (area.Area.cx as u32, area.Area.cy as u32)
                    } else {
                        let s = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
                        ((s >> 32) as u32, s as u32)
                    };
                    return Ok(());
                }
            }
        }
    }

    /// Feeds one frame in; returns the newest picture that came out.
    fn decode(&mut self, f: &Frame) -> Result<Option<IMFSample>> {
        unsafe {
            let buf = MFCreateMemoryBuffer(f.data.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(f.data.as_ptr(), p, f.data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(f.data.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(f.seq as i64 * 166_667)?;
            self.mft.ProcessInput(0, &s, 0)?;
            let mut newest = None;
            loop {
                let mut out = [MFT_OUTPUT_DATA_BUFFER::default()];
                let mut status = 0;
                let r = self.mft.ProcessOutput(0, &mut out, &mut status);
                let sample = ManuallyDrop::take(&mut out[0].pSample);
                drop(ManuallyDrop::take(&mut out[0].pEvents));
                match r {
                    Ok(()) => newest = sample.or(newest),
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(newest),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.pick_output()?,
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
}

struct Screen {
    swap: IDXGISwapChain1,
    blit: Option<Blitter>,
    size: (u32, u32),
}

impl Screen {
    fn new(g: &Gpu, hwnd: HWND) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory2 = g.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
            let size = client_size(hwnd);
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: size.0,
                Height: size.1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            let swap = factory.CreateSwapChainForHwnd(&g.device, hwnd, &desc, None, None)?;
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;
            Ok(Self { swap, blit: None, size })
        }
    }

    fn show(&mut self, g: &Gpu, hwnd: HWND, sample: &IMFSample, content: (u32, u32)) -> Result<()> {
        unsafe {
            let size = client_size(hwnd);
            if size != self.size {
                self.swap.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
                self.size = size;
            }
            let buf: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut raw = std::ptr::null_mut();
            buf.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let tex = ID3D11Texture2D::from_raw(raw);
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            if self.blit.as_ref().is_none_or(|b| b.size_in != (d.Width, d.Height) || b.size_out != size) {
                self.blit = Some(Blitter::new(g, (d.Width, d.Height), size, false)?);
            }
            let src = RECT { left: 0, top: 0, right: content.0 as i32, bottom: content.1 as i32 };
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            self.blit.as_ref().unwrap().blit(g, &tex, buf.GetSubresourceIndex()?, src, &back)?;
            self.swap.Present(0, DXGI_PRESENT(0)).ok()?;
            Ok(())
        }
    }
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    ((r.right as u32).max(8), (r.bottom as u32).max(8))
}

thread_local! {
    static OPEN: Cell<bool> = const { Cell::new(false) };
    static WINDOWED: Cell<Option<RECT>> = const { Cell::new(None) };
}

fn toggle_fullscreen(hwnd: HWND) {
    unsafe {
        if let Some(r) = WINDOWED.take() {
            SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED | SWP_NOZORDER);
        } else {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            WINDOWED.set(Some(r));
            let m = monitor_rect(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST));
            SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
            let _ = SetWindowPos(hwnd, None, m.left, m.top, m.right - m.left, m.bottom - m.top, SWP_FRAMECHANGED | SWP_NOZORDER);
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CLOSE => OPEN.set(false),
            WM_LBUTTONDBLCLK => toggle_fullscreen(hwnd),
            WM_KEYDOWN if wp.0 as u16 == VK_F11.0 => toggle_fullscreen(hwnd),
            WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
                let full = WINDOWED.with(|w| { let r = w.take(); w.set(r); r.is_some() });
                if full { toggle_fullscreen(hwnd) } else { OPEN.set(false) }
            }
            WM_KEYDOWN if wp.0 as u16 == VK_M.0 => mixer::toggle_mute(),
            WM_KEYDOWN if wp.0 as u16 == VK_UP.0 => mixer::nudge(10),
            WM_KEYDOWN if wp.0 as u16 == VK_DOWN.0 => mixer::nudge(-10),
            WM_MOUSEWHEEL => mixer::nudge(if (wp.0 >> 16) as i16 > 0 { 5 } else { -5 }),
            WM_MOUSEMOVE => mixer::mouse_at((lp.0 & 0xffff) as i16 as i32, (lp.0 >> 16 & 0xffff) as i16 as i32),
            // It would be left behind.
            WM_MOVE | WM_SIZE => mixer::hide(),
            WM_ERASEBKGND => return LRESULT(1),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

pub struct Options {
    pub title: String,
    pub asked_at: Instant,
    pub stop: Arc<AtomicBool>,
    pub signal: Arc<Signal>,
    pub play: Arc<PlayCtl>,
    /// Told whenever the user changes the volume.
    pub on_volume: Box<dyn Fn(u32) + Send>,
    /// Shown without taking keyboard focus (used by automated tests).
    pub background: bool,
}

/// Runs on its own thread until the window is closed or `stop` is set.
pub fn run(o: Options, frames: Receiver<Frame>, need_key: impl Fn()) -> Result<()> {
    unsafe {
        let list = adapters()?;
        let gpu = Gpu::new(list.first().context("no graphics card")?)?;
        let mut dec = Decoder::new(&gpu)?;
        let inst = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: w!("BlinkViewer"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let m = monitor_rect(MonitorFromPoint(cursor(), MONITOR_DEFAULTTOPRIMARY));
        let (mw, mh) = (m.right - m.left, m.bottom - m.top);
        let (ww, wh) = (mw * 2 / 3, mh * 2 / 3);
        OPEN.set(true);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("BlinkViewer"), &wide(&o.title), WS_OVERLAPPEDWINDOW,
            m.left + (mw - ww) / 2, m.top + (mh - wh) / 2, ww, wh, None, None, Some(inst.into()), None,
        )?;
        dark_title(hwnd);
        mixer::create(hwnd, o.play.volume.load(Ordering::Relaxed))?;
        let mut screen = Screen::new(&gpu, hwnd)?;
        log!("viewer: window ready {:?} after watch", o.asked_at.elapsed());

        let (mut shown, mut broken, mut last) = (0u32, false, None);
        let mut stats = Stats::default();
        let mut volume = mixer::levels();
        while OPEN.get() && !o.stop.load(Ordering::Relaxed) {
            MsgWaitForMultipleObjectsEx(Some(&[o.signal.handle()]), 500, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let now = mixer::levels();
            if now != volume {
                volume = now;
                o.play.volume.store(volume.1, Ordering::Relaxed);
                (o.on_volume)(volume.0);
            }
            let mut newest = None;
            while let Ok(f) = frames.try_recv() {
                stats.arrived(&f);
                if broken && !f.key {
                    continue;
                }
                match dec.decode(&f) {
                    Ok(Some(s)) => {
                        newest = Some((s, f.captured_us));
                        broken = false;
                    }
                    Ok(None) => broken = false,
                    Err(e) => {
                        log!("viewer: decode problem, asking for a fresh picture: {e}");
                        broken = true;
                        let _ = dec.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                        need_key();
                    }
                }
            }
            let fresh = newest.is_some();
            if let Some((s, t)) = newest {
                last = Some((s, t));
            }
            let resized = client_size(hwnd) != screen.size;
            if let Some((s, t)) = last.as_ref().filter(|_| fresh || resized) {
                screen.show(&gpu, hwnd, s, dec.size)?;
                if shown == 0 {
                    log!("viewer: FIRST PICTURE {:?} after watch", o.asked_at.elapsed());
                    let _ = ShowWindow(hwnd, if o.background { SW_SHOWNOACTIVATE } else { SW_SHOW });
                    if !o.background {
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
                shown += 1;
                if fresh {
                    stats.shown(*t);
                }
            }
        }
        stats.flush();
        let _ = DestroyWindow(hwnd);
        mixer::close();
        Ok(())
    }
}

/// Where pictures get lost on the way: at the friend's PC, on the connection, or here.
#[derive(Default)]
struct Stats {
    /// When each picture was captured, on the friend's clock.
    captured: Vec<u64>,
    /// Arrival time minus capture time. The clocks differ, so only changes mean anything.
    trip: Vec<i64>,
    bytes: usize,
    delay: Vec<u64>,
    since: Option<Instant>,
}
impl Stats {
    fn arrived(&mut self, f: &Frame) {
        self.captured.push(f.captured_us);
        self.trip.push(now_us() as i64 - f.captured_us as i64);
        self.bytes += f.data.len();
        if self.since.get_or_insert_with(Instant::now).elapsed().as_secs() >= 5 {
            self.flush();
        }
    }
    fn shown(&mut self, captured_us: u64) {
        self.delay.push(now_us().saturating_sub(captured_us));
    }
    fn flush(&mut self) {
        let Some(t) = self.since.take() else { return };
        let secs = t.elapsed().as_secs_f64();
        let mut gaps: Vec<u64> = self.captured.windows(2).map(|w| w[1].saturating_sub(w[0])).collect();
        gaps.sort_unstable();
        self.trip.sort_unstable();
        self.delay.sort_unstable();
        let at = |v: &[u64], p: usize| v.get(v.len().saturating_sub(1) * p / 100).copied().unwrap_or(0) as f64 / 1000.0;
        let late = |p: usize| self.trip.get((self.trip.len() - 1) * p / 100).map_or(0, |x| x - self.trip[0]) as f64 / 1000.0;
        log!(
            "viewer: {:.0} fps, capture-to-display delay {:.1} ms typical, {:.1} ms p95",
            self.delay.len() as f64 / secs, at(&self.delay, 50), at(&self.delay, 95),
        );
        log!(
            "viewer: {:.0} pictures/s arrived at {:.1} Mbps; captured {:.0} ms apart typical, {:.0} p95, {:.0} max; connection hiccups {:.0} ms typical, {:.0} p95, {:.0} max",
            self.captured.len() as f64 / secs, self.bytes as f64 * 8.0 / 1e6 / secs,
            at(&gaps, 50), at(&gaps, 95), at(&gaps, 100), late(50), late(95), late(100),
        );
        *self = Self::default();
    }
}
