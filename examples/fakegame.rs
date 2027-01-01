//! Stand-in for a shooter, to test clipping. Presents like current games do: a DirectX 11 flip-model
//! swap chain on the fastest GPU. Shows constant motion, a kill feed at the top right, and a white
//! flash with a quiet blip at the same moment every 3 seconds.
//! Usage: fakegame [seconds] [kill times, comma separated] [fullscreen]
use std::{sync::atomic::{AtomicBool, Ordering}, time::Instant};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Direct3D::*, Direct3D11::*, Dxgi::{Common::*, *}, Gdi::*},
        Media::Audio::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::{Interface, Result, w},
};
static BLIP: AtomicBool = AtomicBool::new(false);

/// Keeps a sound stream open with about 20 ms queued, so a blip starts without device start-up lag.
fn sound() -> windows::core::Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let devs: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let client: IAudioClient = devs.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
        let fmt = WAVEFORMATEX { wFormatTag: 1, nChannels: 2, nSamplesPerSec: 48000, nAvgBytesPerSec: 192000, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 };
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, 1_000_000, 0, &fmt, None)?;
        let out: IAudioRenderClient = client.GetService()?;
        client.Start()?;
        let mut left = 0;
        loop {
            if BLIP.swap(false, Ordering::Relaxed) { left = 4800 }
            let n = 960u32.saturating_sub(client.GetCurrentPadding()?);
            if n > 0 {
                let buf = std::slice::from_raw_parts_mut(out.GetBuffer(n)? as *mut [i16; 2], n as usize);
                for s in buf {
                    *s = if left > 0 { left -= 1; [((left as f32 * 0.13).sin() * 2500.0) as i16; 2] } else { [0; 2] };
                }
                out.ReleaseBuffer(n, 0)?;
            }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
    }
}
extern "system" fn on_message(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_DESTROY { unsafe { PostQuitMessage(0) } }
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

const FEED: (i32, i32) = (350, 30);

/// Draws one feed line with GDI and returns its pixels: `killer [weapon] victim`.
fn feed_line(killer: &str, victim: &str) -> Vec<u8> { draw(FEED, 19, killer, victim) }

/// The large message at the end of a round.
const BANNER: (i32, i32) = (600, 90);

fn draw((w, h): (i32, i32), size: i32, killer: &str, victim: &str) -> Vec<u8> {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default()
        }, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        SelectObject(dc, bmp.into());
        let font = CreateFontW(-size, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe UI"));
        SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        let text = |s: &str, color: u32, side: DRAW_TEXT_FORMAT| {
            SetTextColor(dc, COLORREF(color));
            let mut t: Vec<u16> = s.encode_utf16().collect();
            DrawTextW(dc, &mut t, &mut RECT { left: 10, top: 0, right: w - 10, bottom: h }, side | DT_SINGLELINE | DT_VCENTER);
        };
        text(killer, 0xFFB46E, DT_LEFT);
        if !victim.is_empty() { text(victim, 0x5A96FF, DT_RIGHT) }
        let mut px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
        if h == FEED.1 { for y in 11..18 { for x in w / 2 - 14..w / 2 + 14 { px[((y * w + x) * 4) as usize..][..3].fill(255) } } }
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteObject(font.into());
        px
    }
}

fn main() -> Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let secs: f32 = a.get(1).and_then(|s| s.parse().ok()).unwrap_or(20.0);
    let kills: Vec<f32> = a.get(2).map(|s| s.split(',').filter_map(|k| k.parse().ok()).collect()).unwrap_or_default();
    let full = a.iter().any(|a| a == "fullscreen");
    // For example FAKE_ROUNDS="12:ROUND LOST,20:ROUND WON"
    let rounds: Vec<(f32, Vec<u8>)> = std::env::var("FAKE_ROUNDS").unwrap_or_default().split(',')
        .filter_map(|r| r.split_once(':')).filter_map(|(t, m)| Some((t.parse().ok()?, draw(BANNER, 60, m, "")))).collect();
    let foes = ["IronViper", "Toxic_Bandit", "NightOwl99", "QuickPeek", "Wall_Banger"];
    let mut feed = vec![(2.0, feed_line("Mozzie_Main", "Kapkan.exe")), (6.5, feed_line("Ash4Life", "Sledgehammer"))];
    feed.extend(kills.iter().zip(foes).map(|(t, f)| (*t, feed_line("ShadowFox", f))));
    feed.sort_by(|a, b| a.0.total_cmp(&b.0));
    std::thread::spawn(sound);

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let module: HINSTANCE = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(on_message), hInstance: module, lpszClassName: w!("fakegame"), ..Default::default() });
        let (w, h) = if full { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) } else { (1250, 750) };
        let mut r = RECT { left: 0, top: 0, right: w, bottom: h };
        let style = if full { WS_POPUP } else { WS_OVERLAPPEDWINDOW };
        AdjustWindowRect(&mut r, style, false)?;
        let at = if full { 0 } else { 60 };
        // On top but never focused, so it does not take over the keyboard.
        let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE, w!("fakegame"), w!("fakegame"), style, at, at,
            r.right - r.left, r.bottom - r.top, None, None, Some(module), None)?;
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        let factory: IDXGIFactory6 = CreateDXGIFactory1()?;
        let gpu: IDXGIAdapter1 = factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)?;
        let name = gpu.GetDesc()?.Description;
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(&gpu, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None,
            D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))?;
        let (dev, ctx) = (dev.unwrap(), ctx.unwrap().cast::<ID3D11DeviceContext1>()?);
        let swap = factory.CreateSwapChainForHwnd(&dev, hwnd, &DXGI_SWAP_CHAIN_DESC1 {
            Width: w as u32, Height: h as u32, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3, SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD, ..Default::default()
        }, None, None)?;

        let start = Instant::now();
        let (mut flash, mut drawn) = (0, vec![0u32; secs as usize + 1]);
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() { DispatchMessageW(&msg); }
            let t = start.elapsed().as_secs_f32();
            if t >= secs { break }
            drawn[t as usize] += 1;
            let back: ID3D11Texture2D = swap.GetBuffer(0)?;
            let mut rt = None;
            dev.CreateRenderTargetView(&back, None, Some(&mut rt))?;
            let rt = rt.unwrap();
            let rect = |x: f32, y: f32, rw: f32, rh: f32, c: [f32; 3]| {
                let r = RECT { left: x as i32, top: y as i32, right: (x + rw) as i32, bottom: (y + rh) as i32 };
                ctx.ClearView(&rt, &[c[0], c[1], c[2], 1.0], Some(&[r]));
            };
            let (fw, fh) = (w as f32, h as f32);
            rect(0.0, 0.0, fw, fh, [0.16, 0.18, 0.2]);
            for i in 0..260 {
                let f = i as f32;
                let x = (f * 97.0 + t * (60.0 + f * 1.7)) % fw;
                let y = (f * 53.0 + (t * 0.8 + f).sin() * 90.0).rem_euclid(fh);
                let c = [(i * 7 % 160) as f32 + 30.0, (i * 13 % 150) as f32 + 30.0, (i * 29 % 140) as f32 + 30.0];
                rect(x, y, 36.0 + f % 70.0, 30.0 + f % 50.0, c.map(|v| v / 255.0));
            }
            if (t / 3.0) as i32 != flash { flash = (t / 3.0) as i32; BLIP.store(true, Ordering::Relaxed); }
            if t > 3.0 && t % 3.0 < 0.1 { rect(0.0, 0.0, fw * 0.4, fh, [1.0; 3]) }
            for (i, (_, px)) in feed.iter().filter(|k| (k.0..k.0 + 6.0).contains(&t)).enumerate() {
                let (x, y) = ((w - FEED.0 - 20) as u32, 70 + i as u32 * 36);
                let b = D3D11_BOX { left: x, top: y, front: 0, right: x + FEED.0 as u32, bottom: y + FEED.1 as u32, back: 1 };
                ctx.UpdateSubresource(&back, 0, Some(&b), px.as_ptr() as _, FEED.0 as u32 * 4, 0);
            }
            for (_, px) in rounds.iter().filter(|r| (r.0..r.0 + 4.0).contains(&t)) {
                let (x, y) = ((w - BANNER.0) as u32 / 2, h as u32 / 5);
                let b = D3D11_BOX { left: x, top: y, front: 0, right: x + BANNER.0 as u32, bottom: y + BANNER.1 as u32, back: 1 };
                ctx.UpdateSubresource(&back, 0, Some(&b), px.as_ptr() as _, BANNER.0 as u32 * 4, 0);
            }
            swap.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        println!("drew per second on {}: {drawn:?}", String::from_utf16_lossy(&name).trim_end_matches('\0'));
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}