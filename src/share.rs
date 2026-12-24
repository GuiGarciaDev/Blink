//! Captures a screen or window and encodes it on the graphics card.
use crate::{gpu::*, log, rate::START_KBPS};
use anyhow::{Context, Result, bail};
use bytes::{Bytes, BytesMut};
use std::{
    cell::Cell,
    collections::VecDeque,
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering}, mpsc::Receiver},
    time::{Duration, Instant, SystemTime},
};
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{Capture::*, DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat}, SizeInt32},
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, RECT},
        Graphics::{Direct3D11::*, Dxgi::{Common::*, IDXGIDevice}, Gdi::HMONITOR},
        Media::{MediaFoundation::*, timeBeginPeriod, timeEndPeriod},
        System::{
            Threading::{CreateEventW, SetEvent, WaitForMultipleObjects},
            Variant::VARIANT,
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
            },
        },
    },
    core::{Interface, factory},
};

#[derive(Clone)]
pub struct Frame {
    pub seq: u64,
    pub key: bool,
    pub captured_us: u64,
    pub data: Bytes,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Monitor(isize),
    Window(isize),
}

/// A Win32 event other threads can use to wake a waiting thread.
pub struct Signal(isize);
impl Signal {
    pub fn new() -> Self {
        Self(unsafe { CreateEventW(None, false, false, None) }.map(|h| h.0 as isize).unwrap_or(0))
    }
    pub fn set(&self) {
        let _ = unsafe { SetEvent(self.handle()) };
    }
    pub fn handle(&self) -> HANDLE {
        HANDLE(self.0 as _)
    }
}
impl Drop for Signal {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle()) };
    }
}

/// Shared between the capture thread and everything that steers it.
pub struct ShareCtl {
    pub stop: AtomicBool,
    pub watchers: AtomicU32,
    pub force_key: AtomicBool,
    /// The bitrate the connection can take right now.
    pub kbps: AtomicU32,
    /// Hold new pictures back until earlier ones have left.
    pub pause: AtomicBool,
    signal: Signal,
}
impl ShareCtl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            stop: AtomicBool::new(false),
            watchers: AtomicU32::new(0),
            force_key: AtomicBool::new(false),
            kbps: AtomicU32::new(START_KBPS),
            pause: AtomicBool::new(false),
            signal: Signal::new(),
        })
    }
    pub fn wake(&self) {
        self.signal.set()
    }
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake();
    }
}

pub fn now_us() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0)
}

/// Frame numbers keep rising across shares, so a viewer never mixes up two of them.
static SEQ: AtomicU64 = AtomicU64::new(1);

/// Test hook: encode even with nobody watching.
pub static PRETEND_WATCHED: AtomicBool = AtomicBool::new(false);

/// Pictures being converted by a busy graphics card at the same time. Waiting for each one before
/// starting the next would lower the frame rate as soon as a game keeps the card busy.
const IN_PROGRESS: usize = 3;

/// A picture on its way to the encoder.
struct Prepared {
    slot: usize,
    mark: u64,
    captured_us: u64,
    /// Windows must not reuse the original until the card has read it.
    _source: Direct3D11CaptureFrame,
}

struct Encoder {
    prepared: VecDeque<Prepared>,
    mark: u64,
    signal: Arc<Signal>,
    mft: IMFTransform,
    codec: ICodecAPI,
    events: Arc<Mutex<VecDeque<i32>>>,
    can_take: u32,
    header: Vec<u8>,
    ring: Vec<ID3D11Texture2D>,
    next: usize,
    blit: Option<Blitter>,
    size: (u32, u32),
    times: VecDeque<u64>,
    started: Instant,
    fps: u32,
}

struct SendPtr<T>(T);
unsafe impl<T> Send for SendPtr<T> {}
impl<T> SendPtr<T> {
    fn get(&self) -> &T {
        &self.0
    }
}

impl Encoder {
    fn new(g: &Gpu, size: (u32, u32), fps: u32, kbps: u32, signal: Arc<Signal>) -> Result<Self> {
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.context("no attributes")?;
            let luid = std::slice::from_raw_parts(&g.luid as *const _ as *const u8, 8);
            attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, luid)?;
            let reg = |sub| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: sub };
            let (mut list, mut n) = (std::ptr::null_mut(), 0);
            MFTEnum2(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&reg(MFVideoFormat_NV12)),
                Some(&reg(MFVideoFormat_H264)),
                &attrs,
                &mut list,
                &mut n,
            )?;
            let mut found = vec![];
            for i in 0..n as usize {
                found.extend((*list.add(i)).take());
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(list as _));
            let act = found.first().context("this graphics card has no H.264 encoder")?;
            let mft: IMFTransform = act.ActivateObject()?;
            mft.GetAttributes()?.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, g.manager.as_raw() as usize)?;

            let codec: ICodecAPI = mft.cast()?;
            let set = |id, v: VARIANT| codec.SetValue(id, &v);
            // Not every driver knows every option, so none of these are required.
            let _ = set(&CODECAPI_AVEncCommonRateControlMode, (eAVEncCommonRateControlMode_CBR.0 as u32).into());
            let _ = set(&CODECAPI_AVEncCommonMeanBitRate, (kbps * 1000).into());
            let _ = set(&CODECAPI_AVLowLatencyMode, true.into());
            let _ = set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());
            // Keyframes are big, so they are sent on request instead of on a timer.
            let _ = set(&CODECAPI_AVEncMPVGOPSize, (fps * 3600).into());

            let pair = |a: u32, b: u32| (a as u64) << 32 | b as u64;
            let ty = |sub| -> Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                t.SetGUID(&MF_MT_SUBTYPE, sub)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0, size.1))?;
                t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                Ok(t)
            };
            let out = ty(&MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, kbps * 1000)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            mft.SetOutputType(0, &out, 0)?;
            mft.SetInputType(0, &ty(&MFVideoFormat_NV12)?, 0)?;

            let ring = (0..10)
                .map(|_| g.texture(size.0, size.1, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET | D3D11_BIND_VIDEO_ENCODER))
                .collect::<Result<Vec<_>>>()?;

            // The encoder reports progress through a blocking call, so a helper thread listens.
            let events: Arc<Mutex<VecDeque<i32>>> = Arc::default();
            let (q, wake, generator) = (events.clone(), signal.clone(), SendPtr(mft.cast::<IMFMediaEventGenerator>()?));
            std::thread::spawn(move || {
                while let Ok(e) = generator.get().GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) {
                    q.lock().unwrap().push_back(e.GetType().unwrap_or(0) as i32);
                    wake.set();
                }
            });
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                prepared: VecDeque::new(), mark: 0, signal, mft, codec, events, can_take: 0, header: vec![], ring, next: 0, blit: None, size,
                times: VecDeque::new(), started: Instant::now(), fps,
            })
        }
    }

    fn set_kbps(&self, kbps: u32) {
        let _ = unsafe { self.codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &(kbps * 1000).into()) };
    }

    fn has_room(&self) -> bool {
        self.prepared.len() < IN_PROGRESS
    }

    /// Asks the graphics card to scale and convert a picture, without waiting for it.
    fn prepare(&mut self, g: &Gpu, (frame, tex): &(Direct3D11CaptureFrame, ID3D11Texture2D), content: (u32, u32), captured_us: u64) -> Result<()> {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut d) };
        if self.blit.as_ref().is_none_or(|b| b.size_in != (d.Width, d.Height)) {
            self.blit = Some(Blitter::new(g, (d.Width, d.Height), self.size, true)?);
        }
        let slot = self.next;
        self.next = (self.next + 1) % self.ring.len();
        let src = RECT { left: 0, top: 0, right: content.0 as i32, bottom: content.1 as i32 };
        self.blit.as_ref().unwrap().blit(g, tex, 0, src, &self.ring[slot])?;
        self.mark += 1;
        g.mark(self.mark, self.signal.handle())?;
        self.prepared.push_back(Prepared { slot, mark: self.mark, captured_us, _source: frame.clone() });
        Ok(())
    }

    /// Gives the encoder the next picture if both are ready. True if it did.
    fn submit(&mut self, g: &Gpu, key: bool) -> Result<bool> {
        if self.can_take == 0 || !self.prepared.front().is_some_and(|p| g.reached(p.mark)) {
            return Ok(false);
        }
        let Some(p) = self.prepared.pop_front() else { return Ok(false) };
        let slot = &self.ring[p.slot];
        unsafe {
            if key {
                let _ = self.codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &1u32.into());
            }
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, slot, 0, false)?;
            buf.SetCurrentLength(self.size.0 * self.size.1 * 3 / 2)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(self.started.elapsed().as_nanos() as i64 / 100)?;
            s.SetSampleDuration(10_000_000 / self.fps as i64)?;
            self.mft.ProcessInput(0, &s, 0)?;
        }
        self.can_take -= 1;
        self.times.push_back(p.captured_us);
        Ok(true)
    }

    /// Handles everything the encoder has reported, passing on finished frames.
    fn pump(&mut self, on_frame: &mut dyn FnMut(Frame)) -> Result<()> {
        loop {
            let Some(e) = self.events.lock().unwrap().pop_front() else { return Ok(()) };
            if e == METransformNeedInput.0 {
                self.can_take += 1;
            } else if e == METransformHaveOutput.0 {
                if let Some(f) = self.output()? {
                    on_frame(f);
                }
            }
        }
    }

    fn output(&mut self) -> Result<Option<Frame>> {
        unsafe {
            let mut out = [MFT_OUTPUT_DATA_BUFFER::default()];
            let mut status = 0;
            let r = self.mft.ProcessOutput(0, &mut out, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut out[0].pSample);
            drop(std::mem::ManuallyDrop::take(&mut out[0].pEvents));
            if let Err(e) = r {
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                    return Ok(None);
                }
                return Err(e.into());
            }
            let Some(sample) = sample else { return Ok(None) };
            let buf = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut len) = (std::ptr::null_mut(), 0);
            buf.Lock(&mut p, None, Some(&mut len))?;
            let bytes = std::slice::from_raw_parts(p, len as usize);
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let data = if key && !has_nal(bytes, 7) {
                // The viewer can't start without the stream settings, so add them if missing.
                if self.header.is_empty() {
                    let t = self.mft.GetOutputCurrentType(0)?;
                    let n = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)?;
                    self.header = vec![0; n as usize];
                    t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut self.header, None)?;
                }
                let mut b = BytesMut::with_capacity(self.header.len() + bytes.len());
                b.extend_from_slice(&self.header);
                b.extend_from_slice(bytes);
                b.freeze()
            } else {
                Bytes::copy_from_slice(bytes)
            };
            buf.Unlock()?;
            Ok(Some(Frame {
                seq: SEQ.fetch_add(1, Ordering::Relaxed),
                key,
                captured_us: self.times.pop_front().unwrap_or(0),
                data,
            }))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            // Also ends the helper thread.
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

/// A game capped at 60 fps delivers frames a touch early or late; don't make those wait a turn.
const EARLY: Duration = Duration::from_millis(2);

struct FineTimer;
impl FineTimer {
    fn new() -> Self {
        unsafe { timeBeginPeriod(1) };
        Self
    }
}
impl Drop for FineTimer {
    fn drop(&mut self) {
        unsafe { timeEndPeriod(1) };
    }
}

/// Is there a NAL unit of this type near the start of the data?
fn has_nal(b: &[u8], kind: u8) -> bool {
    let n = b.len().min(256);
    b[..n].windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == kind)
}

/// Picks the video size: the source's shape, no taller than `max_h`, with even sides.
fn video_size(w: u32, h: u32, max_h: u32) -> (u32, u32) {
    let max_w = max_h * 16 / 9;
    let s = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
    let even = |x: u32| (((x as f64 * s).round() as u32) & !1).max(160);
    (even(w), even(h))
}

fn capture_item(s: Source) -> Result<GraphicsCaptureItem> {
    let f = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    Ok(match s {
        Source::Monitor(h) => unsafe { f.CreateForMonitor(HMONITOR(h as _))? },
        Source::Window(h) => unsafe { f.CreateForWindow(HWND(h as _))? },
    })
}

/// The chosen source, sent to a capture thread that is already warmed up.
pub type Start = (Source, Arc<ShareCtl>);

fn output_size(item: &GraphicsCaptureItem, max_h: u32) -> Result<(SizeInt32, (u32, u32))> {
    let size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        bail!("that window has no visible content");
    }
    Ok((size, video_size(size.Width as u32, size.Height as u32, max_h)))
}

/// Opens the best graphics card that can encode this size.
fn open_encoder(out: (u32, u32), fps: u32, kbps: u32) -> Result<(Encoder, Gpu, Arc<Signal>)> {
    let signal = Arc::new(Signal::new());
    let mut problem = None;
    for a in adapters()? {
        match Gpu::new(&a).and_then(|g| Ok((Encoder::new(&g, out, fps, kbps, signal.clone())?, g))) {
            Ok((e, g)) => return Ok((e, g, signal)),
            Err(e) => problem = Some(e),
        }
    }
    bail!("no usable video encoder: {}", problem.map(|e| e.to_string()).unwrap_or_default());
}

/// Runs on its own thread. Starting the encoder is the slow part, so that happens while the menu
/// is still open, using `guess` for the size. Ends when stopped, when the shared window closes,
/// or straight away if the menu is cancelled (`start` hangs up).
pub fn run(
    start: Receiver<Start>,
    guess: Option<Source>,
    (max_kbps, fps, max_h): (u32, u32, u32),
    mut on_frame: impl FnMut(Frame),
) -> Result<()> {
    let mut kbps = START_KBPS.min(max_kbps);
    let mut warm = guess
        .and_then(|s| output_size(&capture_item(s).ok()?, max_h).ok())
        .and_then(|(_, out)| Some((out, open_encoder(out, fps, kbps).ok()?)));

    let Ok((source, ctl)) = start.recv() else { return Ok(()) };
    let t0 = Instant::now();
    let item = capture_item(source).context("that window can't be captured")?;
    let (mut size, out) = output_size(&item, max_h)?;
    let was_warm = warm.is_some();
    let (mut enc, gpu, enc_signal) = match warm.take() {
        Some((o, w)) if o == out => w,
        Some((_, (old, gpu, _))) => {
            drop(old);
            let signal = Arc::new(Signal::new());
            (Encoder::new(&gpu, out, fps, kbps, signal.clone())?, gpu, signal)
        }
        None => open_encoder(out, fps, kbps)?,
    };
    log!("share: encoder ready on {} at {}x{} in {:?} (prepared: {was_warm})", gpu.name, out.0, out.1, t0.elapsed());

    let dxgi: IDXGIDevice = gpu.device.cast()?;
    let dev: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
    // Some are in use while the card converts them; capture needs two more to work with.
    let buffers = IN_PROGRESS as i32 + 2;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&dev, format, buffers, size)?;
    let frame_signal = Arc::new(Signal::new());
    let fs = frame_signal.clone();
    pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
        fs.set();
        Ok(())
    }))?;
    let c = ctl.clone();
    item.Closed(&TypedEventHandler::new(move |_, _| {
        c.stop();
        Ok(())
    }))?;
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsBorderRequired(false);
    session.StartCapture()?;

    let interval = Duration::from_secs(1) / fps;
    // The newest picture, still in Windows' own buffer. Copying every one would slow down the game.
    let mut latest: Option<(Direct3D11CaptureFrame, ID3D11Texture2D)> = None;
    let mut content = (0, 0);
    let (mut captured, mut dirty, mut key) = (0, false, true);
    let mut due = Instant::now();
    let mut first = true;
    // Windows' normal timer is too coarse to hit 60 even frames per second.
    let _timer = FineTimer::new();
    let (mut sent, mut sent_bytes, mut report) = (0u32, 0usize, Instant::now());
    let (arrived, target) = (Cell::new(0u32), Cell::new(kbps));
    let mut count = |f: Frame| {
        sent += 1;
        sent_bytes += f.data.len();
        if report.elapsed() > Duration::from_secs(5) {
            let s = report.elapsed().as_secs_f64();
            log!(
                "share: {:.1} fps, {:.1} Mbps (limit {:.1}, {:.0} pictures/s from Windows)",
                sent as f64 / s, sent_bytes as f64 * 8.0 / 1e6 / s, target.get() as f64 / 1000.0, arrived.take() as f64 / s,
            );
            (sent, sent_bytes, report) = (0, 0, Instant::now());
        }
        on_frame(f);
    };
    let handles = [ctl.signal.handle(), frame_signal.handle(), enc_signal.handle()];

    while !ctl.stop.load(Ordering::Relaxed) {
        let watched = ctl.watchers.load(Ordering::Relaxed) > 0 || PRETEND_WATCHED.load(Ordering::Relaxed);
        let paused = ctl.pause.load(Ordering::Relaxed);
        let wait = if dirty && watched && !paused && enc.has_room() {
            due.saturating_duration_since(Instant::now()).as_micros().div_ceil(1000) as u32
        } else {
            500
        };
        unsafe { WaitForMultipleObjects(&handles, false, wait) };

        let mut newest = None;
        while let Ok(f) = pool.TryGetNextFrame() {
            arrived.set(arrived.get() + 1);
            newest = Some(f);
        }
        if let Some(f) = newest {
            let access: IDirect3DDxgiInterfaceAccess = f.Surface()?.cast()?;
            let tex: ID3D11Texture2D = unsafe { access.GetInterface()? };
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut d) };
            let now_size = f.ContentSize()?;
            content = (
                (now_size.Width.max(1) as u32).min(d.Width),
                (now_size.Height.max(1) as u32).min(d.Height),
            );
            captured = now_us();
            dirty = true;
            latest = Some((f, tex));
            if now_size != size && now_size.Width > 0 && now_size.Height > 0 {
                size = SizeInt32 { Width: now_size.Width, Height: now_size.Height };
                pool.Recreate(&dev, format, buffers, size)?;
            }
            if first {
                first = false;
                log!("share: first picture captured {:?} after start", t0.elapsed());
            }
        }

        enc.pump(&mut count)?;
        if ctl.force_key.swap(false, Ordering::Relaxed) {
            key = true;
            dirty |= latest.is_some();
        }
        let new = ctl.kbps.load(Ordering::Relaxed).min(max_kbps);
        if new != kbps {
            kbps = new;
            target.set(kbps);
            enc.set_kbps(kbps);
        }
        let now = Instant::now();
        // Someone who just started watching shouldn't wait for the next tick.
        let hurry = key && enc.prepared.is_empty();
        if let Some(l) = latest.as_ref().filter(|_| dirty && watched && !paused && enc.has_room() && (hurry || now + EARLY >= due)) {
            enc.prepare(&gpu, l, content, captured)?;
            dirty = false;
            due = (due + interval).max(now);
        }
        while enc.submit(&gpu, key)? {
            key = false;
        }
    }
    let _ = session.Close();
    let _ = pool.Close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn video_is_capped_even_and_keeps_shape() {
        assert_eq!(video_size(1920, 1080, 1080), (1920, 1080));
        assert_eq!(video_size(3840, 2160, 1080), (1920, 1080));
        assert_eq!(video_size(3440, 1440, 1080), (1920, 804));
        assert_eq!(video_size(801, 601, 1080), (800, 600));
    }
    #[test]
    fn finds_stream_settings() {
        assert!(has_nal(&[0, 0, 0, 1, 0x67, 1], 7));
        assert!(!has_nal(&[0, 0, 0, 1, 0x65, 1], 7));
    }
}
