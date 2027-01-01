//! Watches for games and runs the recording while one is in front.
use crate::{
    audio,
    capture::{Capture, Crop},
    clip::{Event, Format, Recorder},
    config::{Config, Detector, Game, Status},
    encoder::Encoder,
    killfeed,
    siege,
    util::{self, Result, SEC, now},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        mpsc::{SyncSender, sync_channel},
    },
    thread,
    time::Duration,
};
use windows::Win32::{
    Foundation::*,
    Graphics::{
        Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Gdi::{ClientToScreen, HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
    },
    System::{Com::*, Diagnostics::ToolHelp::*, Threading::*},
    UI::WindowsAndMessaging::*,
};

pub struct Engine {
    pub cfg: Mutex<Config>,
    /// Goes up whenever settings change, which restarts a running session.
    generation: AtomicU32,
    pub quit: AtomicBool,
    current: Mutex<Option<Arc<Recorder>>>,
    status: Mutex<Status>,
    on_status: Box<dyn Fn(&Status) + Send + Sync>,
}

impl Engine {
    pub fn new(cfg: Config, on_status: impl Fn(&Status) + Send + Sync + 'static) -> Arc<Engine> {
        Arc::new(Engine {
            cfg: Mutex::new(cfg), generation: AtomicU32::new(0), quit: AtomicBool::new(false),
            current: Mutex::new(None), status: Mutex::new(Status::default()), on_status: Box::new(on_status),
        })
    }

    pub fn reload(&self) {
        let Some(cfg) = Config::wait_load() else { return util::log("config.json is locked by another program; keeping the current settings") };
        *self.cfg.lock().unwrap() = cfg;
        self.generation.fetch_add(1, Relaxed);
    }

    /// Passes an event to the running recording. False when nothing is being recorded.
    pub fn event(&self, ev: Event) -> bool {
        let rec = self.current.lock().unwrap().clone();
        if let Some(r) = &rec { r.event(ev) }
        rec.is_some()
    }

    pub fn status(&self) -> Status { self.status.lock().unwrap().clone() }

    fn set_status(&self, change: impl FnOnce(&mut Status)) {
        let mut s = self.status.lock().unwrap();
        let old = s.clone();
        change(&mut s);
        if *s != old {
            s.save();
            (self.on_status)(&s);
        }
    }

    /// Runs until `quit`. Between games this wakes twice a second and does almost nothing.
    pub fn run(self: &Arc<Self>) {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        self.status.lock().unwrap().save();
        let mut last = (0, String::new());
        while !self.quit.load(Relaxed) {
            thread::sleep(Duration::from_millis(500));
            let cfg = self.cfg.lock().unwrap().clone();
            let (hwnd, pid) = foreground();
            if pid != last.0 { last = (pid, exe_name(pid).unwrap_or_default()) }
            let game = cfg.games.iter().find(|g| g.matches(&last.1)).filter(|_| cfg.enabled);
            let Some(game) = game else { continue };
            if let Err(e) = self.session(hwnd, pid, game, &cfg) {
                util::log(&format!("{}: {e}", game.name));
                self.set_status(|s| s.error = e.to_string());
                thread::sleep(Duration::from_secs(3));
            }
            *self.current.lock().unwrap() = None;
            self.set_status(|s| { s.recording = false; s.game.clear(); s.detail.clear() });
        }
    }

    /// Records one game until it closes, loses focus, changes size, or settings change.
    fn session(self: &Arc<Self>, hwnd: HWND, pid: u32, game: &Game, cfg: &Config) -> Result<()> {
        let generation = self.generation.load(Relaxed);
        let (monitor, mut area) = window_area(hwnd)?;
        let mut cap = Capture::new(hwnd, monitor, area, cfg.fps, cfg.height)?;
        let mut enc = Encoder::new(&cap, cfg)?;
        let format = Format { codec: cfg.codec, w: cap.width, h: cap.height, fps: cfg.fps };
        let me = self.clone();
        let rec = Arc::new(Recorder::new(cfg, game, format, move |r| me.set_status(|s| match r {
            Ok(_) => { s.clips_saved += 1; s.error.clear() }
            Err(e) => s.error = e,
        })));

        let stop = AtomicBool::new(false);
        let detail = format!("{}x{} at {} fps, {}", cap.width, cap.height, cfg.fps, enc.name);
        util::log(&format!("recording {}: {detail}", game.name));
        let (mut frames, mut dropped) = (0u32, 0u32);

        let result = thread::scope(|scope| {
            scope.spawn(|| com_thread(|| {
                let ready = |setup| { let _ = rec.aac_setup.set(setup); };
                if let Err(e) = audio::run(cfg.record_mic, &stop, ready, |p| rec.audio(p)) {
                    util::log(&format!("sound capture stopped: {e}"));
                }
            }));
            let feed = (game.detector == Detector::KillFeed || game.is_siege()).then(|| {
                let (tx, rx) = sync_channel::<(usize, Crop)>(3);
                let (rec, player) = (rec.clone(), game.player.clone());
                let text = |w: &[killfeed::Word]| w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
                scope.spawn(move || com_thread(|| {
                    unsafe { let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST); }
                    let mut tracker = killfeed::Tracker::new(&player);
                    if !tracker.has_names() && !game.is_siege() { return }
                    let maps = if game.is_siege() { siege::load().maps } else { vec![] };
                    let map_names = killfeed::Names::new(maps.iter().enumerate()
                        .flat_map(|(i, m)| std::iter::once(&m.name).chain(&m.also).map(move |n| (i, n.as_str()))));
                    let mut maps_before = vec![];
                    let reader = match killfeed::Reader::new() {
                        Ok(r) => r,
                        Err(e) => return util::log(&e.to_string()),
                    };
                    let mut show_at = 0;
                    for (area, crop) in rx {
                        match reader.read(&crop, area == FEED) {
                            Ok(words) if area == RESULT => {
                                if !words.is_empty() {
                                    let read = text(&words);
                                    self.set_status(|s| { s.feed_game = game.name.clone(); s.win_text = read });
                                }
                                match killfeed::round_result(words, &game.win_words) {
                                    Some(true) => rec.event(Event::RoundWon),
                                    Some(false) => rec.event(Event::RoundLost),
                                    None => {}
                                }
                            }
                            Ok(words) if area == SCREEN => {
                                let shown = map_names.shown(&words);
                                // Twice in a row, so one misread word never changes the advice.
                                match shown.len() {
                                    1 if shown == maps_before => self.set_status(|s| {
                                        let (name, t) = (&maps[shown[0]].name, util::unix_time());
                                        if s.map != *name || t > s.map_at + 60 { (s.map, s.map_at) = (name.clone(), t) }
                                    }),
                                    // Several at once: the teams are banning maps.
                                    3..=5 if maps_before.len() >= 3 => self.set_status(|s| {
                                        s.ban_maps = shown.iter().map(|i| maps[*i].name.clone()).collect();
                                        s.ban_at = util::unix_time();
                                    }),
                                    _ => {}
                                }
                                maps_before = shown;
                            }
                            Ok(words) => {
                                if !words.is_empty() && now() > show_at {
                                    show_at = now() + 5 * SEC;
                                    let read = text(&words);
                                    self.set_status(|s| { s.feed_game = game.name.clone(); s.feed_text = read });
                                }
                                tracker.update(words, now()).into_iter().for_each(|e| rec.event(e))
                            }
                            Err(e) => util::log(&format!("kill feed: {e}")),
                        }
                    }
                }));
                tx
            });

            *self.current.lock().unwrap() = Some(rec.clone());
            self.set_status(|s| { s.recording = true; s.game = game.name.clone(); s.detail = detail; s.error.clear() });
            unsafe { let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL); }
            let r = (|| -> Result<()> {
                let timer = Timer::new()?;
                let step = SEC / cfg.fps as i64;
                let (mut next, mut check_at, mut read_at, mut last_pts) = (now(), 0, [0; 2], i64::MIN);
                let (begun, mut away_since) = (now(), None);
                loop {
                    let t = now();
                    if t >= check_at {
                        check_at = t + SEC / 4;
                        rec.tick();
                        if self.quit.load(Relaxed) || self.generation.load(Relaxed) != generation { return Ok(()) }
                        // Games may show a start-up window first, so another window of the same game counts too.
                        if foreground() != (hwnd, pid) {
                            // Stop looking at the screen at once, but give brief pop-ups a chance to
                            // pass before the buffered footage is thrown away.
                            if t - *away_since.get_or_insert(t) > 3 * SEC { return Ok(()) }
                        } else {
                            away_since = None;
                            let (m, now_at) = window_area(hwnd)?;
                            let size = |r: &RECT| (r.right - r.left, r.bottom - r.top);
                            if m != monitor || size(&now_at) != size(&area) { return Ok(()) }
                            if now_at != area { area = now_at; cap.set_source(area) }
                        }
                    }
                    next = (next + step).max(t);
                    timer.wait_until(next);
                    enc.poll(|p| rec.video(p))?;
                    if away_since.is_some() { continue }

                    let Some(pts) = cap.grab()? else {
                        if frames == 0 && now() - begun > 5 * SEC {
                            return Err("Windows is not delivering the game's picture. Try borderless or windowed mode.".into());
                        }
                        continue;
                    };
                    if pts <= last_pts { continue }
                    if !enc.ready() { dropped += 1; continue }
                    let tex = cap.convert()?;
                    enc.submit(&tex, pts)?;
                    last_pts = pts;
                    frames += 1;
                    if let Some(tx) = &feed { read_screen(&mut cap, game, &rec, tx, &mut read_at)? }
                }
            })();
            stop.store(true, Relaxed);
            drop(feed);
            unsafe { let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL); }
            r
        });
        let mb = rec.buffered_bytes() as f64 / 1e6;
        rec.close();
        util::log(&format!("stopped {}: {frames} frames, {dropped} dropped, {mb:.0} MB buffered", game.name));
        result
    }
}

const FEED: usize = 0;
const RESULT: usize = 1;
const SCREEN: usize = 2;

/// Once a second is plenty: a kill stays in the feed for several seconds. The middle of the screen
/// is only read in the seconds after a kill, while it could still win the round. Siege's map name is
/// on screen for a while before a match, so the whole picture is read far less often.
fn read_screen(cap: &mut Capture, game: &Game, rec: &Recorder, tx: &SyncSender<(usize, Crop)>, at: &mut [i64; 2]) -> Result<()> {
    for area in [FEED, RESULT, SCREEN] {
        if let Some(crop) = cap.take_crop(area) { let _ = tx.try_send((area, crop)); }
    }
    if now() >= at[0] && game.detector == Detector::KillFeed {
        at[0] = now() + SEC;
        cap.request_crop(FEED, game.feed)?;
        if rec.awaits_result() { cap.request_crop(RESULT, game.win_area)? }
    }
    if now() >= at[1] && game.is_siege() {
        at[1] = now() + 4 * SEC;
        cap.request_crop(SCREEN, [0.0, 0.0, 1.0, 1.0])?;
    }
    Ok(())
}

fn com_thread(f: impl FnOnce()) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        f();
        CoUninitialize();
    }
}

struct Timer(HANDLE);

impl Timer {
    fn new() -> Result<Timer> {
        const HIGH_RESOLUTION: u32 = 2;
        const ALL_ACCESS: u32 = 0x1F0003;
        Ok(Timer(unsafe { CreateWaitableTimerExW(None, None, HIGH_RESOLUTION, ALL_ACCESS)? }))
    }
    fn wait_until(&self, t: i64) {
        let left = t - now();
        if left <= 0 { return }
        unsafe {
            let due = -left; // negative means relative
            if SetWaitableTimer(self.0, &due, 0, None, None, false).is_ok() { WaitForSingleObject(self.0, 1000); }
        }
    }
}
impl Drop for Timer { fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } } }

fn foreground() -> (HWND, u32) {
    unsafe {
        // Lets tools/e2e.ps1 test a window that is visible but not focused.
        let hwnd = match std::env::var("CLUTCH_TEST_WINDOW") {
            Ok(title) => FindWindowW(None, &windows::core::HSTRING::from(title)).unwrap_or_default(),
            Err(_) => GetForegroundWindow(),
        };
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (hwnd, pid)
    }
}

/// Looks the name up in the system's process list, so the game's process is never opened.
fn exe_name(pid: u32) -> Option<String> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more && found.is_none() {
            if e.th32ProcessID == pid {
                let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                found = Some(String::from_utf16_lossy(&e.szExeFile[..n]));
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// The window's picture area without title bar and borders, relative to the captured window.
fn window_area(hwnd: HWND) -> Result<(HMONITOR, RECT)> {
    unsafe {
        let (mut c, mut p, mut f) = (RECT::default(), POINT::default(), RECT::default());
        GetClientRect(hwnd, &mut c)?;
        let _ = ClientToScreen(hwnd, &mut p);
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut f as *mut _ as _, size_of::<RECT>() as u32)?;
        let r = RECT {
            left: (p.x - f.left).max(0), top: (p.y - f.top).max(0),
            right: (p.x + c.right).min(f.right) - f.left, bottom: (p.y + c.bottom).min(f.bottom) - f.top,
        };
        if r.right - r.left < 128 || r.bottom - r.top < 128 { return Err("the game window is too small or hidden".into()) }
        Ok((MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), r))
    }
}
