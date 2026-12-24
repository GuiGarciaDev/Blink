//! Direct3D devices and the GPU's scaler / colour converter.
use anyhow::{Context, Result};
use std::mem::ManuallyDrop;
use windows::{
    Win32::{
        Foundation::{HANDLE, HMODULE, LUID, RECT},
        Graphics::{Direct3D::*, Direct3D11::*, Dxgi::{Common::*, *}},
        Media::MediaFoundation::*,
    },
    core::Interface,
};

pub struct Gpu {
    pub device: ID3D11Device,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    fence: Option<(ID3D11DeviceContext4, ID3D11Fence)>,
    pub manager: IMFDXGIDeviceManager,
    pub luid: LUID,
    pub name: String,
}

/// Graphics cards, best first (most dedicated memory).
pub fn adapters() -> Result<Vec<IDXGIAdapter1>> {
    let mut list = vec![];
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut i = 0;
        while let Ok(a) = factory.EnumAdapters1(i) {
            i += 1;
            let d = a.GetDesc1()?;
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
                list.push((d.DedicatedVideoMemory, a));
            }
        }
    }
    list.sort_by_key(|(mem, _)| std::cmp::Reverse(*mem));
    Ok(list.into_iter().map(|(_, a)| a).collect())
}

impl Gpu {
    pub fn new(adapter: &IDXGIAdapter1) -> Result<Self> {
        unsafe {
            let desc = adapter.GetDesc1()?;
            let (mut device, mut ctx) = (None, None);
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
            let device: ID3D11Device = device.context("no Direct3D device")?;
            let ctx: ID3D11DeviceContext = ctx.context("no Direct3D context")?;
            // Capture and the video codec use this device from their own threads.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.context("no device manager")?;
            manager.ResetDevice(&device, token)?;
            let end = desc.Description.iter().position(|c| *c == 0).unwrap_or(128);
            // Missing on very old systems; then work simply counts as finished at once.
            let fence = (|| -> windows::core::Result<_> {
                let mut f: Option<ID3D11Fence> = None;
                device.cast::<ID3D11Device5>()?.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut f)?;
                Ok((ctx.cast::<ID3D11DeviceContext4>()?, f.unwrap()))
            })().ok();
            Ok(Self {
                fence,
                vdev: device.cast()?,
                vctx: ctx.cast()?,
                device,
                manager,
                luid: desc.AdapterLuid,
                name: String::from_utf16_lossy(&desc.Description[..end]),
            })
        }
    }

    /// Marks the end of the work handed over so far. `event` is set once the card has done it.
    pub fn mark(&self, n: u64, event: HANDLE) -> Result<()> {
        let Some((ctx, f)) = &self.fence else { return Ok(()) };
        unsafe {
            ctx.Signal(f, n)?;
            f.SetEventOnCompletion(n, event)?;
            ctx.Flush();
        }
        Ok(())
    }

    /// Has the card got past this mark?
    pub fn reached(&self, n: u64) -> bool {
        self.fence.as_ref().is_none_or(|(_, f)| unsafe { f.GetCompletedValue() } >= n)
    }

    pub fn texture(&self, w: u32, h: u32, format: DXGI_FORMAT, bind: D3D11_BIND_FLAG) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            ..Default::default()
        };
        let mut t = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t))? };
        t.context("no texture")
    }
}

/// Scales between two sizes and converts colours in one GPU step.
pub struct Blitter {
    en: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    pub size_in: (u32, u32),
    pub size_out: (u32, u32),
}

// D3D11_VIDEO_PROCESSOR_COLOR_SPACE bit fields.
const FULL_RGB: u32 = 2 << 4;
const VIDEO_BT709: u32 = (1 << 2) | (1 << 4);

impl Blitter {
    pub fn new(g: &Gpu, size_in: (u32, u32), size_out: (u32, u32), to_video: bool) -> Result<Self> {
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: size_in.0,
            InputHeight: size_in.1,
            OutputFrameRate: rate,
            OutputWidth: size_out.0,
            OutputHeight: size_out.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let (cin, cout) = if to_video { (FULL_RGB, VIDEO_BT709) } else { (VIDEO_BT709, FULL_RGB) };
        unsafe {
            let en = g.vdev.CreateVideoProcessorEnumerator(&desc)?;
            let vp = g.vdev.CreateVideoProcessor(&en, 0)?;
            g.vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: cin });
            g.vctx.VideoProcessorSetOutputColorSpace(&vp, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: cout });
            // Drivers may "improve" video by default, which adds delay and changes the image.
            g.vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            Ok(Self { en, vp, size_in, size_out })
        }
    }

    pub fn blit(&self, g: &Gpu, from: &ID3D11Texture2D, slice: u32, src: RECT, to: &ID3D11Texture2D) -> Result<()> {
        let iv = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: slice },
            },
        };
        let ov = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let dst = fit((src.right - src.left, src.bottom - src.top), self.size_out);
        unsafe {
            let (mut input, mut output) = (None, None);
            g.vdev.CreateVideoProcessorInputView(from, &self.en, &iv, Some(&mut input))?;
            g.vdev.CreateVideoProcessorOutputView(to, &self.en, &ov, Some(&mut output))?;
            g.vctx.VideoProcessorSetStreamSourceRect(&self.vp, 0, true, Some(&src));
            g.vctx.VideoProcessorSetStreamDestRect(&self.vp, 0, true, Some(&dst));
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            };
            let r = g.vctx.VideoProcessorBlt(&self.vp, output.as_ref(), 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            Ok(r?)
        }
    }
}

/// Largest centred rectangle with the source's shape inside `outer`.
pub fn fit(src: (i32, i32), outer: (u32, u32)) -> RECT {
    let (sw, sh) = (src.0.max(1) as i64, src.1.max(1) as i64);
    let (ow, oh) = (outer.0 as i64, outer.1 as i64);
    let (w, h) = if ow * sh <= oh * sw { (ow, (ow * sh / sw).max(1)) } else { ((oh * sw / sh).max(1), oh) };
    let (x, y) = ((ow - w) / 2, (oh - h) / 2);
    RECT { left: x as i32, top: y as i32, right: (x + w) as i32, bottom: (y + h) as i32 }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fit_keeps_shape_and_centres() {
        let r = fit((1920, 1080), (1000, 1000));
        assert_eq!((r.left, r.top, r.right, r.bottom), (0, 219, 1000, 781));
        let r = fit((1000, 2000), (1920, 1080));
        assert_eq!((r.left, r.top, r.right, r.bottom), (690, 0, 1230, 1080));
    }
}
