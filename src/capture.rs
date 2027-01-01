//! Screen capture and colour conversion, entirely in video memory.
//!
//! Windows Graphics Capture delivers the game's window on the GPU that drives the monitor. Because
//! only that window is captured, notifications and other programs never end up in a clip. Nothing is
//! injected into the game and its process is never opened, to stay clear of anti-cheat systems.
use crate::util::{Result, SEC};
use std::mem::ManuallyDrop;
use windows::{
    Graphics::{Capture::*, DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat}},
    Win32::{
        Foundation::{HMODULE, HWND, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::HMONITOR,
        },
        System::WinRT::{Direct3D11::*, Graphics::Capture::IGraphicsCaptureItemInterop},
    },
    core::Interface,
};

/// More frames than any encoder keeps in flight, so a texture is never reused too early.
pub const POOL: usize = 8;

/// Pixels of a part of the screen, BGRA.
pub struct Crop { pub w: u32, pub h: u32, pub bgra: Vec<u8> }

#[derive(Default)]
struct Slot { tex: Option<(ID3D11Texture2D, u32, u32)>, pending: bool }

pub struct Capture {
    pub device: ID3D11Device,
    pub adapter: IDXGIAdapter1,
    pub width: u32,
    pub height: u32,
    ctx: ID3D11DeviceContext,
    video_dev: ID3D11VideoDevice,
    video_ctx: ID3D11VideoContext,
    session: GraphicsCaptureSession,
    frames: Direct3D11CaptureFramePool,
    held: Option<Direct3D11CaptureFrame>,
    processor: ID3D11VideoProcessor,
    processor_enum: ID3D11VideoProcessorEnumerator,
    frame: Option<ID3D11Texture2D>,
    /// Views of the few textures that Windows delivers frames in, in turn.
    inputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    /// Only used on drivers that cannot read the captured picture directly.
    copy: Option<ID3D11Texture2D>,
    pool: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    source: RECT,
    crops: [Slot; 3],
}

/// Size of the video for a source area: optional downscale, always a multiple of 8, because some
/// encoders pad other sizes with junk pixels.
pub fn output_size(w: u32, h: u32, max_h: u32) -> (u32, u32) {
    let (w, h) = if max_h > 0 && h > max_h { (w * max_h / h, max_h) } else { (w, h) };
    ((w & !7).max(8), (h & !7).max(8))
}

/// The GPU that drives a monitor.
fn find_adapter(monitor: HMONITOR) -> Result<IDXGIAdapter1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else { break };
            for o in 0.. {
                let Ok(output) = adapter.EnumOutputs(o) else { break };
                if output.GetDesc()?.Monitor == monitor { return Ok(adapter) }
            }
        }
    }
    Err("the game's monitor was not found".into())
}

impl Capture {
    /// `source` is the area to record, relative to the window.
    pub fn new(hwnd: HWND, monitor: HMONITOR, source: RECT, fps: u32, max_h: u32) -> Result<Capture> {
        unsafe {
            let adapter = find_adapter(monitor)?;
            let (mut device, mut ctx) = (None, None);
            D3D11CreateDevice(
                &adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx),
            )?;
            let (device, ctx) = (device.unwrap(), ctx.unwrap());
            // The hardware encoder uses the device from its own threads.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);

            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForWindow(hwnd)?;
            let size = item.Size()?;
            let rt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()?;
            let frames = Direct3D11CaptureFramePool::CreateFreeThreaded(&rt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
            let session = frames.CreateCaptureSession(&item)?;
            // Older versions of Windows lack some of these; capture works without them.
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetIsBorderRequired(false);
            // A 144 Hz game would otherwise have every frame copied. Half a video frame keeps enough
            // choice for even motion.
            let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan::from_ticks(SEC / fps as i64 / 2));
            let (sw, sh) = ((source.right - source.left) as u32, (source.bottom - source.top) as u32);
            let (width, height) = output_size(sw, sh, max_h);

            let video_dev: ID3D11VideoDevice = device.cast()?;
            let video_ctx: ID3D11VideoContext = ctx.cast()?;
            let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
            let processor_enum = video_dev.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate, InputWidth: size.Width as u32, InputHeight: size.Height as u32,
                OutputFrameRate: rate, OutputWidth: width, OutputHeight: height,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            })?;
            let processor = video_dev.CreateVideoProcessor(&processor_enum, 0)?;
            video_ctx.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // Vendor "enhancements" would cost GPU time and alter the picture.
            video_ctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // Bit layout: usage, RGB range, matrix (1 = BT.709), xvYCC, nominal range (1 = 16-235, 2 = 0-255).
            let full_rgb = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 2 << 4 };
            let bt709 = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 2 | 1 << 4 };
            video_ctx.VideoProcessorSetStreamColorSpace(&processor, 0, &full_rgb);
            video_ctx.VideoProcessorSetOutputColorSpace(&processor, &bt709);

            let mut pool = Vec::new();
            for _ in 0..POOL {
                let bind = D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0;
                let tex = texture(&device, width, height, DXGI_FORMAT_NV12, bind as u32, false)?;
                let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default()
                };
                let mut view = None;
                video_dev.CreateVideoProcessorOutputView(&tex, &processor_enum, &desc, Some(&mut view))?;
                pool.push((tex, view.unwrap()));
            }
            let mut cap = Capture {
                device, adapter, width, height, ctx, video_dev, video_ctx, session, frames, held: None, processor, processor_enum,
                frame: None, inputs: vec![], copy: None, pool, next: 0, source,
                crops: Default::default(),
            };
            cap.set_source(source);
            cap.session.StartCapture()?;
            Ok(cap)
        }
    }

    /// Follows a window that moved without changing size.
    pub fn set_source(&mut self, source: RECT) {
        self.source = source;
        // Without downscaling, trim the odd edge pixels rather than resample (and blur) everything.
        let mut cut = source;
        let (w, h) = (self.width as i32, self.height as i32);
        if source.right - source.left - w < 8 && source.bottom - source.top - h < 8 {
            (cut.right, cut.bottom) = (cut.left + w, cut.top + h);
        }
        unsafe { self.video_ctx.VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&cut)) };
    }

    /// Takes the newest picture and returns when it was shown, or None if nothing changed.
    pub fn grab(&mut self) -> Result<Option<i64>> {
        let mut newest = None;
        while let Ok(f) = self.frames.TryGetNextFrame() {
            if let Some(old) = newest.replace(f) { let _ = Direct3D11CaptureFrame::Close(&old); }
        }
        let Some(f) = newest else { return Ok(None) };
        self.frame = None;
        if let Some(old) = self.held.take() { let _ = old.Close(); }
        let time = f.SystemRelativeTime()?.ticks();
        self.frame = Some(unsafe { f.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? });
        self.held = Some(f);
        Ok(Some(time))
    }
    /// Crops, scales and converts the grabbed picture to NV12 on the GPU's video unit.
    pub fn convert(&mut self) -> Result<ID3D11Texture2D> {
        unsafe {
            let frame = self.frame.clone().ok_or("no frame")?;
            let view = self.input_view(&frame)?;
            let (out, out_view) = self.pool[self.next].clone();
            self.next = (self.next + 1) % POOL;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(view)),
                ..Default::default()
            };
            let r = self.video_ctx.VideoProcessorBlt(&self.processor, &out_view, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r?;
            Ok(out)
        }
    }

    unsafe fn input_view(&mut self, frame: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView> {
        unsafe {
            if let Some(copy) = &self.copy {
                self.ctx.CopyResource(copy, frame);
                return Ok(self.inputs[0].1.clone());
            }
            if let Some((_, view)) = self.inputs.iter().find(|i| i.0 == *frame) { return Ok(view.clone()) }
            if self.inputs.len() >= 4 { self.inputs.clear() }
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default()
            };
            let mut view = None;
            let direct = self.video_dev.CreateVideoProcessorInputView(frame, &self.processor_enum, &desc, Some(&mut view));
            if direct.is_ok() && let Some(view) = view {
                self.inputs.push((frame.clone(), view.clone()));
                return Ok(view);
            }
            let mut d = D3D11_TEXTURE2D_DESC::default();
            frame.GetDesc(&mut d);
            let copy = texture(&self.device, d.Width, d.Height, d.Format, D3D11_BIND_RENDER_TARGET.0 as u32, false)?;
            let mut view = None;
            self.video_dev.CreateVideoProcessorInputView(&copy, &self.processor_enum, &desc, Some(&mut view))?;
            let view = view.unwrap();
            self.ctx.CopyResource(&copy, frame);
            self.inputs = vec![(copy.clone(), view.clone())];
            self.copy = Some(copy);
            Ok(view)
        }
    }

    /// Starts copying a small part of the picture to normal memory; `take_crop` collects it on a
    /// later frame, so the GPU is never waited for.
    pub fn request_crop(&mut self, slot: usize, area: [f32; 4]) -> Result<()> {
        let Some(frame) = &self.frame else { return Ok(()) };
        if self.crops[slot].pending { return Ok(()) }
        let (sw, sh) = ((self.source.right - self.source.left) as f32, (self.source.bottom - self.source.top) as f32);
        let at = |f: f32, size: f32, off: i32| (f.clamp(0.0, 1.0) * size) as u32 + off as u32;
        let bx = D3D11_BOX {
            left: at(area[0], sw, self.source.left), right: at(area[2], sw, self.source.left),
            top: at(area[1], sh, self.source.top), bottom: at(area[3], sh, self.source.top),
            front: 0, back: 1,
        };
        if bx.right < bx.left + 16 || bx.bottom < bx.top + 16 { return Ok(()) }
        let (w, h) = (bx.right - bx.left, bx.bottom - bx.top);
        unsafe {
            if self.crops[slot].tex.as_ref().is_none_or(|c| (c.1, c.2) != (w, h)) {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                frame.GetDesc(&mut d);
                self.crops[slot].tex = Some((texture(&self.device, w, h, d.Format, 0, true)?, w, h));
            }
            let staging = &self.crops[slot].tex.as_ref().unwrap().0;
            self.ctx.CopySubresourceRegion(staging, 0, 0, 0, 0, frame, 0, Some(&bx));
        }
        self.crops[slot].pending = true;
        Ok(())
    }

    pub fn take_crop(&mut self, slot: usize) -> Option<Crop> {
        let Slot { tex, pending } = &mut self.crops[slot];
        if !*pending { return None }
        let (tex, w, h) = tex.as_ref()?;
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            match self.ctx.Map(tex, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut m)) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return None,
                Err(_) => { *pending = false; return None }
            }
            *pending = false;
            let row = *w as usize * 4;
            let mut bgra = Vec::with_capacity(row * *h as usize);
            for y in 0..*h as usize {
                let src = (m.pData as *const u8).add(y * m.RowPitch as usize);
                bgra.extend_from_slice(std::slice::from_raw_parts(src, row));
            }
            self.ctx.Unmap(tex, 0);
            Some(Crop { w: *w, h: *h, bgra })
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(f) = self.held.take() { let _ = f.Close(); }
        let _ = self.session.Close();
        let _ = self.frames.Close();
    }
}

fn texture(dev: &ID3D11Device, w: u32, h: u32, format: DXGI_FORMAT, bind: u32, staging: bool) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
        BindFlags: bind,
        CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, None, Some(&mut tex))? };
    Ok(tex.unwrap())
}

#[cfg(test)]
mod tests {
    use super::output_size;
    #[test]
    fn sizes_suit_encoders_and_keep_shape() {
        assert_eq!(output_size(1920, 1200, 0), (1920, 1200));
        assert_eq!(output_size(1920, 1200, 1080), (1728, 1080));
        assert_eq!(output_size(1281, 721, 0), (1280, 720));
        assert_eq!(output_size(1250, 750, 0), (1248, 744));
        assert_eq!(output_size(1280, 720, 1080), (1280, 720));
    }
}
