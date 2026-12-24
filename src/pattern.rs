//! Test picture and test tones, so tests never need anyone's real screen or sound.
use crate::{audio::{Output, RATE}, win::*};
use anyhow::Result;
use std::{f64::consts::TAU, time::{Duration, Instant}};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        Media::timeBeginPeriod,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

pub const TONE_GAME: f64 = 440.0;
pub const TONE_VOICE: f64 = 1000.0;
/// Quiet enough not to bother anyone in the room.
const LEVEL: f64 = 0.004;

pub fn find(title: &str) -> Option<isize> {
    unsafe { FindWindowW(None, &wide(title)) }.ok().map(|h| h.0 as isize)
}

/// Measures how loud the two test tones are.
#[derive(Default)]
pub struct Tones {
    n: usize,
    sums: [(f64, f64); 2],
}

impl Tones {
    pub fn add(&mut self, stereo: &[f32]) {
        for s in stereo.chunks_exact(2) {
            for (sum, f) in self.sums.iter_mut().zip([TONE_GAME, TONE_VOICE]) {
                let (sin, cos) = (TAU * f * self.n as f64 / RATE as f64).sin_cos();
                sum.0 += s[0] as f64 * sin;
                sum.1 += s[0] as f64 * cos;
            }
            self.n += 1;
        }
    }

    /// Loudness relative to how the tone was played: about 1 means fully heard, 0 not at all.
    fn levels(&self) -> [f64; 2] {
        self.sums.map(|(a, b)| 2.0 * a.hypot(b) / self.n.max(1) as f64 / LEVEL)
    }

    pub fn describe(&self) -> String {
        let [game, voice] = self.levels();
        format!("game tone {game:.2}, voice-chat tone {voice:.2}")
    }
}

/// Plays a quiet tone on its own thread until the process ends.
fn hum(freq: f64) {
    std::thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let Ok(out) = Output::open() else { return };
        let mut n = 0u64;
        while out
            .fill(|buf| {
                for s in buf.chunks_exact_mut(2) {
                    s.fill(((TAU * freq * n as f64 / RATE as f64).sin() * LEVEL) as f32);
                    n += 1;
                }
            })
            .is_ok()
        {}
    });
}

pub fn tone(seconds: u64) -> Result<()> {
    hum(TONE_VOICE);
    std::thread::sleep(Duration::from_secs(seconds));
    Ok(())
}

extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// Fine detail that is hard to compress, like foliage in a game.
fn detail(dc: HDC, w: i32, h: i32) -> HBITMAP {
    unsafe {
        let mut px = vec![0u32; (w * h) as usize];
        let mut seed = 12345u32;
        for (i, p) in px.iter_mut().enumerate() {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let (x, y) = (i as i32 % w, i as i32 / w);
            let grain = seed % 48;
            let block = ((x / 40 * 37 + y / 40 * 91) % 140) as u32;
            *p = (block + grain) << 16 | (block / 2 + grain + 40) << 8 | (180 - block / 2 + grain / 2);
        }
        let bmp = CreateCompatibleBitmap(dc, w, h);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        SetDIBits(Some(dc), bmp, 0, h as u32, px.as_ptr() as _, &info, DIB_RGB_COLORS);
        bmp
    }
}

pub fn run(seconds: u64, size: (i32, i32), fps: u32) -> Result<()> {
    hum(TONE_GAME);
    unsafe {
        timeBeginPeriod(1);
        let (w, h) = size;
        let inst = GetModuleHandleW(None)?;
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.into(), lpszClassName: w!("BlinkPattern"), ..Default::default() });
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE, w!("BlinkPattern"), w!("Blink Test Pattern"), WS_POPUP,
            0, 0, w, h, None, None, Some(inst.into()), None,
        )?;
        // Behind everything else, so it doesn't get in the way.
        let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let f = font(90, true);
        let dc = GetDC(Some(hwnd));
        let (mem, back) = (CreateCompatibleDC(Some(dc)), CreateCompatibleDC(Some(dc)));
        SelectObject(mem, CreateCompatibleBitmap(dc, w, h).into());
        SelectObject(back, detail(dc, w, h).into());
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_secs(seconds) {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
            // The detail slides past quickly, like turning the camera in a game.
            let x = n * 14 % w;
            BitBlt(mem, 0, 0, w - x, h, Some(back), x, 0, SRCCOPY)?;
            BitBlt(mem, w - x, 0, x, h, Some(back), 0, 0, SRCCOPY)?;
            let bars = [(230, 60, 60), (60, 200, 90), (60, 110, 240), (240, 200, 60), (240, 240, 240), (20, 20, 20)];
            for (i, (r, g, b)) in bars.iter().enumerate() {
                let x = i as i32 * w / 6;
                fill(mem, RECT { left: x, top: 0, right: x + w / 6 + 1, bottom: h / 8 }, rgb(*r, *g, *b));
            }
            let label = RECT { left: w / 2 - 260, top: h / 2 - 70, right: w / 2 + 260, bottom: h / 2 + 70 };
            fill(mem, label, rgb(0, 0, 0));
            text(mem, &format!("{n:06}"), label, f, rgb(255, 255, 255), DT_CENTER | DT_VCENTER);
            BitBlt(dc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY)?;
            let _ = GdiFlush();
            n += 1;
            let next = start + Duration::from_secs(1) * n as u32 / fps;
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tone_meter_tells_the_tones_apart() {
        let mut t = Tones::default();
        let pcm: Vec<f32> = (0..RATE).flat_map(|n| [((TAU * TONE_GAME * n as f64 / RATE as f64).sin() * LEVEL) as f32; 2]).collect();
        t.add(&pcm);
        let [game, voice] = t.levels();
        assert!((game - 1.0).abs() < 0.01 && voice < 0.01, "{game} {voice}");
    }
}
