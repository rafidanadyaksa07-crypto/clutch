//! The always-running part: tray icon, hotkey, and the recorder behind them.
use crate::{clip::{self, Event}, config::{Config, Status}, gsi, session::Engine, update, util};
use std::{sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering::Relaxed}}, thread, time::{Duration, Instant}};
use windows::{
    Win32::{
        Foundation::*,
        Media::{Audio::*, MediaFoundation::*},
        System::{Com::{COINIT_MULTITHREADED, CoInitializeEx}, LibraryLoader::GetModuleHandleW, Threading::{CreateMutexW, WaitForSingleObject}},
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, PCWSTR, w},
};

/// The hidden window's class, by which the other processes find the recorder. A test run with its own
/// settings folder gets its own name, so it never touches the real recorder.
fn class() -> HSTRING {
    HSTRING::from(if std::env::var_os("CLUTCH_HOME").is_some() { "ClutchRecorderTest" } else { "ClutchRecorder" })
}
const ICON_EVENT: u32 = WM_APP + 1;
pub const RELOAD: u32 = WM_APP + 2;
pub const SAVE: u32 = WM_APP + 3;
pub const QUIT: u32 = WM_APP + 4;
const STATUS: u32 = WM_APP + 5;

static ENGINE: OnceLock<Arc<Engine>> = OnceLock::new();
/// Start again after quitting, as the new version.
static RESTART: AtomicBool = AtomicBool::new(false);

/// The running recorder's hidden window, if there is one.
pub fn running() -> Option<HWND> { unsafe { FindWindowW(&class(), None).ok().filter(|h| !h.is_invalid()) } }

pub fn tell(msg: u32) -> bool {
    running().is_some_and(|h| unsafe { PostMessageW(Some(h), msg, WPARAM(0), LPARAM(0)).is_ok() })
}

pub fn spawn(arg: &str) {
    if let Ok(exe) = std::env::current_exe() { let _ = std::process::Command::new(exe).arg(arg).spawn(); }
}

/// `Alt+F8` style text to a Windows hotkey.
pub fn parse_hotkey(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let (mut mods, mut key) = (MOD_NOREPEAT, None);
    for part in s.split('+').map(|p| p.trim().to_uppercase()) {
        match part.as_str() {
            "ALT" => mods |= MOD_ALT,
            "CTRL" => mods |= MOD_CONTROL,
            "SHIFT" => mods |= MOD_SHIFT,
            k if key.is_some() || k.is_empty() => return None,
            k => key = Some(match k.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
                Some(n @ 1..=24) => VK_F1.0 as u32 + n - 1,
                Some(_) => return None,
                None if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => k.as_bytes()[0] as u32,
                None => match k {
                    "INSERT" => VK_INSERT.0 as u32, "HOME" => VK_HOME.0 as u32, "END" => VK_END.0 as u32,
                    "PAGEUP" => VK_PRIOR.0 as u32, "PAGEDOWN" => VK_NEXT.0 as u32, "PAUSE" => VK_PAUSE.0 as u32,
                    _ => return None,
                },
            }),
        }
    }
    key.map(|k| (mods, k))
}

/// The app's mark: a play triangle between clip brackets. RGBA.
pub fn icon_rgba(n: usize, mark: [u8; 3]) -> Vec<u8> {
    let mut px = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let (u, v) = ((x as f32 + 0.5) / n as f32, (y as f32 + 0.5) / n as f32);
            let tri = u > 0.36 && (v - 0.5).abs() < 0.23 * (1.0 - (u - 0.36) / 0.36);
            let edge = |a: f32| (0.03..0.15).contains(&a) || (0.85..0.97).contains(&a);
            let bar = edge(u) && (0.06..0.94).contains(&v);
            let foot = ((0.06..0.18).contains(&v) || (0.82..0.94).contains(&v)) && (0.03..0.97).contains(&u) && !(0.30..0.70).contains(&u);
            let c = if tri { mark } else if bar || foot { [236, 232, 225] } else { continue };
            px[(y * n + x) * 4..][..4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    px
}

fn icon(recording: bool) -> HICON {
    let n = 32usize;
    let rgba = icon_rgba(n, if recording { [255, 82, 71] } else { [150, 155, 168] });
    // An icon resource: bitmap header, bottom-up BGRA rows, then an unused 1-bit mask.
    let mut res = Vec::new();
    for v in [40u32, n as u32, n as u32 * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] { res.extend(v.to_le_bytes()) }
    for row in rgba.chunks(n * 4).rev() {
        for p in row.chunks(4) { res.extend([p[2], p[1], p[0], p[3]]) }
    }
    res.resize(res.len() + n * n / 8, 0);
    unsafe { CreateIconFromResourceEx(&res, true, 0x30000, 32, 32, LR_DEFAULTCOLOR).unwrap_or_default() }
}

fn show_icon(hwnd: HWND, action: NOTIFY_ICON_MESSAGE) {
    let s = ENGINE.get().map(|e| e.status()).unwrap_or_default();
    let tip = if s.recording { format!("Clutch - recording {}", s.game) } else { "Clutch - waiting for a game".into() };
    let mut d = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP, uCallbackMessage: ICON_EVENT, hIcon: icon(s.recording),
        ..Default::default()
    };
    for (d, c) in d.szTip.iter_mut().take(127).zip(tip.encode_utf16()) { *d = c }
    unsafe {
        let _ = Shell_NotifyIconW(action, &d);
        let _ = DestroyIcon(d.hIcon);
    }
}

fn bind_hotkey(hwnd: HWND) {
    let cfg = ENGINE.get().unwrap().cfg.lock().unwrap().clone();
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), 1);
        match parse_hotkey(&cfg.hotkey) {
            Some((mods, key)) => if RegisterHotKey(Some(hwnd), 1, mods, key).is_err() {
                util::log(&format!("hotkey {} is already used by another program", cfg.hotkey));
            },
            None => util::log(&format!("hotkey {:?} is not valid", cfg.hotkey)),
        }
    }
}

fn save_now() {
    let engine = ENGINE.get().unwrap();
    let sound = engine.cfg.lock().unwrap().sound;
    if engine.event(Event::Manual) && sound {
        unsafe { let _ = PlaySoundW(w!("SystemAsterisk"), None, SND_ALIAS | SND_ASYNC); }
    }
}

fn menu(hwnd: HWND) {
    const OPEN: usize = 1; const CLIP: usize = 2; const TOGGLE: usize = 3; const EXIT: usize = 4;
    let engine = ENGINE.get().unwrap();
    let cfg = engine.cfg.lock().unwrap().clone();
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let add = |id, text: &str, on: bool| {
            let _ = AppendMenuW(m, if on { MF_STRING } else { MF_STRING | MF_GRAYED }, id, &HSTRING::from(text));
        };
        add(OPEN, "Open Clutch", true);
        add(CLIP, &format!("Save last {} seconds\t{}", cfg.hotkey_secs, cfg.hotkey), engine.status().recording);
        add(TOGGLE, if cfg.enabled { "Pause recording" } else { "Resume recording" }, true);
        add(EXIT, "Quit", true);
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(hwnd); // otherwise the menu does not close on an outside click
        let pick = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY, p.x, p.y, None, hwnd, None);
        let _ = DestroyMenu(m);
        match pick.0 as usize {
            OPEN => spawn("--ui"),
            CLIP => save_now(),
            TOGGLE => {
                let _ = Config { enabled: !cfg.enabled, ..cfg }.save();
                engine.reload();
            }
            EXIT => { let _ = DestroyWindow(hwnd); }
            _ => {}
        }
    }
}

extern "system" fn on_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    static TASKBAR: OnceLock<u32> = OnceLock::new();
    let taskbar = *TASKBAR.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    match msg {
        WM_HOTKEY | SAVE => save_now(),
        ICON_EVENT => match lp.0 as u32 { WM_LBUTTONUP => spawn("--ui"), WM_RBUTTONUP => menu(hwnd), _ => {} },
        RELOAD => { ENGINE.get().unwrap().reload(); bind_hotkey(hwnd) }
        STATUS => show_icon(hwnd, NIM_MODIFY),
        QUIT => unsafe { let _ = DestroyWindow(hwnd); },
        WM_DESTROY => { show_icon(hwnd, NIM_DELETE); unsafe { PostQuitMessage(0) } }
        m if m == taskbar => show_icon(hwnd, NIM_ADD), // Explorer restarted
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

/// Installs new versions and restarts into them, but never while a game is being recorded.
fn keep_updated(engine: &Engine) {
    unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
    update::clean_up();
    let mut checked: Option<Instant> = None;
    loop {
        thread::sleep(Duration::from_secs(15));
        if engine.status().recording { continue }
        // The window may have installed it too.
        if update::replaced() {
            RESTART.store(true, Relaxed);
            tell(QUIT);
            return;
        }
        let auto = engine.cfg.lock().unwrap().auto_update && !update::is_dev_copy();
        if auto && checked.is_none_or(|t| t.elapsed() > update::CHECK_EVERY) {
            checked = Some(Instant::now());
            if let Err(e) = update::run() { util::log(&format!("no update: {e}")) }
        }
    }
}

/// Waits to be the only recorder; false when another one is running. One that is quitting has no
/// window any more but may still be finishing a clip, so that is waited for.
fn only_one() -> bool {
    unsafe {
        let Ok(lock) = CreateMutexW(None, false, &HSTRING::from(class().to_string_lossy() + "Lock")) else { return true };
        // Windows releases the lock when this process ends.
        for _ in 0..150 {
            if WaitForSingleObject(lock, 200) != WAIT_TIMEOUT { return true }
            if running().is_some() { return false }
        }
    }
    false
}

pub fn run() -> util::Result<()> {
    if !only_one() { return Ok(()) }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let cfg = Config::load();
        clip::clean_partials(&cfg.clip_dir);
        let token = cfg.gsi_token.clone();

        let module: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = class();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(on_message), hInstance: module, lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() });
        let engine = Engine::new(cfg, |_| { tell(STATUS); });
        let _ = ENGINE.set(engine.clone());
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), &class, w!("Clutch recorder"), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(module), None)?;
        show_icon(hwnd, NIM_ADD);
        bind_hotkey(hwnd);

        let e = engine.clone();
        thread::spawn(move || gsi::serve(token, |ev| { e.event(ev); }));
        let e = engine.clone();
        let worker = thread::spawn(move || e.run());
        let e = engine.clone();
        thread::spawn(move || if crate::games::refresh() { e.reload() });

        let e = engine.clone();
        thread::spawn(move || keep_updated(&e));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Lets a clip that is still being written finish.
        engine.quit.store(true, Relaxed);
        let _ = worker.join();
        Status::default().save();
        if RESTART.load(Relaxed) { spawn("--tray") }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hotkeys() {
        assert_eq!(parse_hotkey("Alt+F8"), Some((MOD_NOREPEAT | MOD_ALT, 0x77)));
        assert_eq!(parse_hotkey("ctrl + shift + k"), Some((MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT, 0x4B)));
        assert_eq!(parse_hotkey("F"), Some((MOD_NOREPEAT, 0x46)));
        for bad in ["", "Alt", "Alt+", "F99", "A+B", "Alt+Banana"] { assert_eq!(parse_hotkey(bad), None, "{bad}") }
    }
}
