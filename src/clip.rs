//! Turns events into clips: decides where each clip starts and ends, and writes it as MP4.
use crate::{
    audio,
    config::{ClipWhen, Codec, Config, Game},
    encoder::{make_sample, sequence_header, subtype, video_type},
    ring::{Packet, Ring},
    rounds::{DECIDES, Rounds},
    util::{self, Result, SEC, now},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock, mpsc::{Receiver, Sender, channel}},
    thread::JoinHandle,
};
use windows::{
    Win32::{Media::MediaFoundation::*, System::Com::*, System::Threading::*},
    core::HSTRING,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event { Kill, Ace, Death, Manual, RoundWon, RoundLost }

/// Kills in quick succession are joined into one clip, but never beyond this length.
const MAX_CLIP: i64 = 180 * SEC;
/// Clips are written under this prefix and renamed when complete.
pub const PARTIAL: &str = "~saving ";

#[derive(Clone)]
pub struct Format { pub codec: Codec, pub w: u32, pub h: u32, pub fps: u32 }

enum Msg { Video(Packet), Audio(Packet), Done(String) }

/// Footage after `end` waits in `later` until `hold`, in case another kill makes the clip longer.
struct Active { tx: Sender<Msg>, started: i64, end: i64, hold: i64, later: Vec<(i64, Msg)>, events: Vec<Event> }

impl Active {
    fn add(&mut self, pts: i64, msg: Msg) {
        if pts > self.end { self.later.push((pts, msg)) } else { let _ = self.tx.send(msg); }
    }

    fn extend(&mut self, end: i64) {
        self.end = self.end.max(end);
        for (pts, msg) in std::mem::take(&mut self.later) { self.add(pts, msg) }
    }
}

struct Inner { ring: Ring, rounds: Rounds, clipped: i64, active: Option<Active>, writers: Vec<JoinHandle<()>> }

/// Receives compressed video and audio, keeps the recent past, and feeds any clip being saved.
pub struct Recorder {
    inner: Mutex<Inner>,
    format: Format,
    pub aac_setup: OnceLock<Vec<u8>>,
    game: String,
    when: ClipWhen,
    cfg: Config,
    on_saved: Box<dyn Fn(std::result::Result<PathBuf, String>) + Send + Sync>,
}

pub fn title(events: &[Event]) -> String {
    let count = |k| events.iter().filter(|e| **e == k).count();
    if events.contains(&Event::RoundWon) {
        let kills: Vec<Event> = events.iter().copied().filter(|e| matches!(e, Event::Kill | Event::Ace)).collect();
        return format!("Round won, {}", title(&kills));
    }
    match (count(Event::Ace), count(Event::Kill), count(Event::Manual), count(Event::Death)) {
        (1.., ..) => "Ace".into(),
        (_, 1, ..) => "1 kill".into(),
        (_, k @ 2.., ..) => format!("{k} kills"),
        (_, _, 1.., _) => "Saved moment".into(),
        _ => "Death".into(),
    }
}

fn file_safe(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { ' ' } else { c }).collect();
    let s = s.trim().trim_end_matches('.').to_string();
    if s.is_empty() { "Game".into() } else { s }
}

impl Recorder {
    pub fn new(
        cfg: &Config, game: &Game, format: Format,
        on_saved: impl Fn(std::result::Result<PathBuf, String>) + Send + Sync + 'static,
    ) -> Recorder {
        Recorder {
            inner: Mutex::new(Inner { ring: Ring::new(cfg.buffer_secs(game.follows_rounds())), rounds: Rounds::default(), clipped: i64::MIN, active: None, writers: vec![] }),
            format, aac_setup: OnceLock::new(), game: game.name.clone(), when: game.clip_when(), cfg: cfg.clone(), on_saved: Box::new(on_saved),
        }
    }

    pub fn video(&self, p: Packet) {
        let mut g = self.inner.lock().unwrap();
        if let Some(a) = &mut g.active { a.add(p.pts, Msg::Video(p.clone())) }
        g.ring.push_video(p);
    }

    pub fn audio(&self, p: Packet) {
        let mut g = self.inner.lock().unwrap();
        if let Some(a) = &mut g.active { a.add(p.pts, Msg::Audio(p.clone())) }
        g.ring.push_audio(p);
    }

    pub fn buffered_bytes(&self) -> usize { self.inner.lock().unwrap().ring.bytes() }

    /// True while a round win on screen would turn recent kills into a clip.
    pub fn awaits_result(&self) -> bool { self.when != ClipWhen::EveryKill && self.inner.lock().unwrap().rounds.waiting(now()) }

    pub fn event(self: &std::sync::Arc<Self>, ev: Event) {
        let t = now();
        let after = t + self.cfg.after_secs as i64 * SEC;
        let before = self.cfg.before_secs as i64 * SEC;
        let mut g = self.inner.lock().unwrap();
        if ev == Event::Manual { return self.save(g, t - self.cfg.hotkey_secs as i64 * SEC, t, vec![ev]) }
        if self.when == ClipWhen::EveryKill {
            let wanted = matches!(ev, Event::Kill | Event::Ace) || ev == Event::Death && self.cfg.clip_deaths;
            return if wanted { self.save(g, t - before, after, vec![ev]) };
        }
        let won = g.rounds.update(ev, t);
        let highlights = self.when == ClipWhen::Highlights;
        if let Some(kills) = won {
            // A multikill that then won the round is one clip, not two.
            let done = highlights && kills.last().unwrap().0 <= g.clipped;
            if done && let Some(a) = &mut g.active {
                a.extend(after);
                a.events.push(Event::RoundWon);
            } else if !done {
                let events = std::iter::once(Event::RoundWon).chain(kills.iter().map(|k| k.1)).collect();
                self.save(g, kills[0].0 - before, after, events);
            }
        } else if highlights && matches!(ev, Event::Kill | Event::Ace) {
            let (n, from) = g.rounds.streak(t);
            // The rest of a streak only extends the clip its second kill started.
            let mut events = vec![Event::Kill; n];
            if g.active.is_some() && g.clipped >= from { events.clear() }
            if events.is_empty() || ev == Event::Ace { events.push(ev) }
            if n >= 2 || ev == Event::Ace {
                g.clipped = t;
                self.save(g, from - before, after, events);
            }
        }
    }
    /// Saves from `start` until `end`, or adds to the clip that is already being saved.
    fn save(self: &std::sync::Arc<Self>, mut g: MutexGuard<Inner>, start: i64, end: i64, events: Vec<Event>) {
        // Another kill within this time belongs to the same highlight.
        let kills = self.when == ClipWhen::Highlights && events.iter().any(|e| matches!(e, Event::Kill | Event::Ace));
        let hold = if kills { now() + DECIDES } else { end };
        // The hotkey, a round win or a streak can reach back further than the clip being saved. It only
        // joins that clip if there is no earlier footage to add.
        let begins = g.ring.begins(start);
        let joins = |a: &Active| end - a.started < MAX_CLIP && begins.is_none_or(|b| b >= a.started);
        if let Some(a) = g.active.as_mut().filter(|a| joins(a)) {
            a.extend(end);
            a.hold = a.hold.max(hold);
            a.events.extend(events);
            return;
        }
        // The new clip takes over from the old one, so it runs at least as long.
        let end = g.active.as_ref().map_or(end, |a| end.max(a.end));
        Self::finish_active(&mut g);
        let (video, sound) = g.ring.since(start);
        let Some(first) = video.first().map(|p| p.pts) else {
            drop(g);
            (self.on_saved)(Err("No footage yet. Try again in a few seconds.".into()));
            return;
        };
        let (tx, rx) = channel();
        // Interleave by time, the order the MP4 writer works best with.
        let mut sound = sound.into_iter().peekable();
        for v in video {
            while let Some(a) = sound.next_if(|a| a.pts <= v.pts) { let _ = tx.send(Msg::Audio(a)); }
            let _ = tx.send(Msg::Video(v));
        }
        sound.for_each(|a| { let _ = tx.send(Msg::Audio(a)); });
        let me = self.clone();
        g.writers.retain(|w| !w.is_finished());
        g.writers.push(std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
            }
            let r = me.write(rx);
            if let Err(e) = &r { util::log(&format!("clip failed: {e}")); }
            (me.on_saved)(r.map_err(|e| e.to_string()));
            unsafe { CoUninitialize() };
        }));
        g.active = Some(Active { tx, started: first, end, hold, later: vec![], events });
    }

    /// Ends the current clip once its time is up. Called regularly by the capture loop.
    pub fn tick(&self) {
        let mut g = self.inner.lock().unwrap();
        // The margin lets frames still inside the encoders arrive.
        if g.active.as_ref().is_some_and(|a| now() > a.end.max(a.hold) + SEC / 3) { Self::finish_active(&mut g) }
    }

    fn finish_active(g: &mut Inner) {
        if let Some(a) = g.active.take() { let _ = a.tx.send(Msg::Done(title(&a.events))); }
    }

    /// Ends any clip and waits until it is safely on disk.
    pub fn close(&self) {
        let writers = {
            let mut g = self.inner.lock().unwrap();
            Self::finish_active(&mut g);
            std::mem::take(&mut g.writers)
        };
        for w in writers { let _ = w.join(); }
    }

    fn write(&self, rx: Receiver<Msg>) -> Result<PathBuf> {
        let dir = self.cfg.clip_dir.join(file_safe(&self.game));
        fs::create_dir_all(&dir)?;
        if util::free_disk_bytes(&dir).is_some_and(|b| b < 1 << 30) {
            return Err("Less than 1 GB is free on the clip drive, so the clip was not saved.".into());
        }
        let stamp = util::timestamp();
        let tmp = dir.join(format!("{PARTIAL}{stamp}.mp4"));
        let done = self.mux(&tmp, rx);
        let name = match done {
            Ok(name) => name,
            Err(e) => { let _ = fs::remove_file(&tmp); return Err(e) }
        };
        let base = format!("{stamp} {name}");
        let path = (1..).map(|n| dir.join(if n == 1 { format!("{base}.mp4") } else { format!("{base} ({n}).mp4") }))
            .find(|p| !p.exists()).unwrap();
        fs::rename(&tmp, &path)?;
        Ok(path)
    }

    /// Packages the already compressed streams. No picture or sound is re-encoded.
    fn mux(&self, path: &Path, rx: Receiver<Msg>) -> Result<String> {
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.unwrap();
            attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            let w = MFCreateSinkWriterFromURL(&HSTRING::from(path), None, &attrs)?;

            // Audio that comes before the first key frame has no picture to go with.
            let first = loop {
                match rx.recv()? { Msg::Video(p) if p.key => break p, Msg::Done(_) => return Err("empty clip".into()), _ => {} }
            };
            let f = &self.format;
            let vt = video_type(subtype(f.codec), f.w, f.h, f.fps)?;
            vt.SetUINT32(&MF_MT_AVG_BITRATE, self.cfg.bitrate(f.w, f.h))?;
            let header = sequence_header(&first.data, f.codec);
            if !header.is_empty() { vt.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &header)?; }
            let vs = w.AddStream(&vt)?;
            w.SetInputMediaType(vs, &vt, None)?;
            let sound = match self.aac_setup.get() {
                Some(setup) => {
                    let t = audio::aac_type()?;
                    t.SetBlob(&MF_MT_USER_DATA, setup)?;
                    let s = w.AddStream(&t)?;
                    w.SetInputMediaType(s, &t, None)?;
                    Some(s)
                }
                None => None,
            };
            w.BeginWriting()?;

            let t0 = first.pts;
            let put = |p: &Packet, dur: i64| -> Result<()> {
                let s = make_sample(&p.data, p.pts - t0, dur)?;
                if p.key { s.SetUINT32(&MFSampleExtension_CleanPoint, 1)?; }
                Ok(w.WriteSample(vs, &s)?)
            };
            // Each frame is held until the next one arrives, because that is what decides how long
            // it stays on screen. Unchanged pictures are never encoded, so gaps are normal.
            let mut held = first;
            let mut last_audio = -1;
            let name = loop {
                match rx.recv() {
                    Ok(Msg::Video(p)) => {
                        put(&held, (p.pts - held.pts).max(1))?;
                        held = p;
                    }
                    Ok(Msg::Audio(p)) => if let Some(s) = sound && p.pts >= t0 && p.pts > last_audio {
                        last_audio = p.pts;
                        w.WriteSample(s, &make_sample(&p.data, p.pts - t0, 1024 * SEC / audio::RATE)?)?;
                    },
                    Ok(Msg::Done(name)) => break name,
                    Err(_) => break "Saved moment".into(),
                }
            };
            // A picture that stopped changing stays up for as long as the sound goes on.
            put(&held, (last_audio - held.pts).max(SEC / f.fps as i64))?;
            w.Finalize()?;
            Ok(name)
        }
    }
}

/// Removes half-written files left by a crash or power cut.
pub fn clean_partials(dir: &Path) {
    for game in fs::read_dir(dir).into_iter().flatten().flatten() {
        for f in fs::read_dir(game.path()).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            if name.starts_with(PARTIAL) && name.ends_with(".mp4") { let _ = fs::remove_file(f.path()); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn titles() {
        assert_eq!(title(&[Event::Kill]), "1 kill");
        assert_eq!(title(&[Event::Kill, Event::Death, Event::Kill]), "2 kills");
        assert_eq!(title(&[Event::Kill, Event::Ace]), "Ace");
        assert_eq!(title(&[Event::Manual, Event::Death]), "Saved moment");
        assert_eq!(title(&[Event::Death]), "Death");
        assert_eq!(title(&[Event::RoundWon, Event::Kill, Event::Kill]), "Round won, 2 kills");
        assert_eq!(title(&[Event::RoundWon, Event::Kill, Event::Ace]), "Round won, Ace");
    }

    /// A recorder with a minute of footage.
    fn recorder(when: ClipWhen) -> std::sync::Arc<Recorder> {
        let cfg = Config { clip_dir: std::env::temp_dir().join("clutch clip test"), ..Default::default() };
        let game = Game { name: "Test".into(), when: Some(when), detector: crate::config::Detector::KillFeed, ..Default::default() };
        let r = std::sync::Arc::new(Recorder::new(&cfg, &game, Format { codec: Codec::H264, w: 64, h: 64, fps: 10 }, |_| {}));
        let t = now();
        for i in 0..600 { r.video(packet(t - (600 - i) * SEC / 10, i % 20 == 0)) }
        r
    }
    fn packet(pts: i64, key: bool) -> Packet { Packet { pts, key, data: [0u8; 4].into() } }

    #[test]
    fn hotkey_during_a_kill_clip_still_reaches_back() {
        let r = recorder(ClipWhen::EveryKill);
        r.event(Event::Kill);
        let end = r.inner.lock().unwrap().active.as_ref().unwrap().end;
        r.event(Event::Manual);
        r.event(Event::Kill); // joins
        let g = r.inner.lock().unwrap();
        let a = g.active.as_ref().unwrap();
        assert!(now() - a.started >= 30 * SEC && a.end >= end);
        assert_eq!(a.events, [Event::Manual, Event::Kill]);
    }

    #[test]
    fn hotkey_joins_when_nothing_earlier_is_left() {
        let r = recorder(ClipWhen::EveryKill);
        r.inner.lock().unwrap().ring = Ring::new(60);
        r.video(packet(now() - SEC, true));
        r.event(Event::Kill);
        r.event(Event::Manual);
        assert_eq!(r.inner.lock().unwrap().active.as_ref().unwrap().events.len(), 2);
    }

    #[test]
    fn a_later_kill_of_a_streak_joins_its_clip() {
        let r = recorder(ClipWhen::Highlights);
        r.event(Event::Kill);
        r.event(Event::Kill);
        // As if the time after the second kill was just over.
        let end = now() - SEC;
        r.inner.lock().unwrap().active.as_mut().unwrap().end = end;
        r.tick();
        r.video(packet(end + SEC / 2, false));
        assert_eq!(r.inner.lock().unwrap().active.as_ref().unwrap().later.len(), 1);
        r.event(Event::Kill);
        {
            let g = r.inner.lock().unwrap();
            let a = g.active.as_ref().unwrap();
            assert_eq!((title(&a.events).as_str(), a.later.len(), g.writers.len()), ("3 kills", 0, 1));
        }
        {
            let mut g = r.inner.lock().unwrap();
            let a = g.active.as_mut().unwrap();
            (a.end, a.hold) = (end, end);
        }
        r.tick();
        assert!(r.inner.lock().unwrap().active.is_none());
    }

    #[test]
    fn unsafe_names() {
        assert_eq!(file_safe("Tom: a/b?"), "Tom  a b");
        assert_eq!(file_safe("..."), "Game");
    }
}
