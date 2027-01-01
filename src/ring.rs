//! Recent footage, already compressed, kept in memory. Nothing touches the disk until a clip is saved.
use crate::util::SEC;
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Debug)]
pub struct Packet {
    pub pts: i64,
    pub key: bool,
    pub data: Arc<[u8]>,
}

#[derive(Default)]
pub struct Ring {
    video: VecDeque<Packet>,
    audio: VecDeque<Packet>,
    keep: i64,
}

impl Ring {
    pub fn new(secs: u32) -> Ring { Ring { keep: secs as i64 * SEC, ..Default::default() } }

    pub fn push_video(&mut self, p: Packet) {
        let oldest = p.pts - self.keep;
        self.video.push_back(p);
        // Video can only start at a key frame, so drop whole groups: only once the next group
        // already covers the wanted time.
        while let Some(next) = self.video.iter().skip(1).position(|p| p.key).map(|i| i + 1) {
            if self.video[next].pts > oldest { break }
            self.video.drain(..next);
        }
        if let Some(first) = self.video.front().map(|p| p.pts) {
            while self.audio.front().is_some_and(|a| a.pts < first - SEC / 10) { self.audio.pop_front(); }
        }
    }

    pub fn push_audio(&mut self, p: Packet) {
        self.audio.push_back(p);
        // Without video (static screen) audio must not grow without limit.
        while self.audio.len() > 1 && self.audio.back().unwrap().pts - self.audio[0].pts > self.keep + 10 * SEC {
            self.audio.pop_front();
        }
    }

    /// Where footage from `start` on has to begin: the closest earlier key frame, or the oldest one left.
    fn key_before(&self, start: i64) -> Option<usize> {
        self.video.iter().rposition(|p| p.key && p.pts <= start).or_else(|| self.video.iter().position(|p| p.key))
    }

    /// The time at which `since(start)` would begin.
    pub fn begins(&self, start: i64) -> Option<i64> { self.key_before(start).map(|i| self.video[i].pts) }

    /// Footage from `start` on, beginning at the closest earlier key frame.
    pub fn since(&self, start: i64) -> (Vec<Packet>, Vec<Packet>) {
        let Some(from) = self.key_before(start) else { return Default::default() };
        let t0 = self.video[from].pts;
        (self.video.range(from..).cloned().collect(), self.audio.iter().filter(|a| a.pts >= t0).cloned().collect())
    }

    pub fn bytes(&self) -> usize { self.video.iter().chain(&self.audio).map(|p| p.data.len()).sum() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(secs: i64, keep: u32) -> Ring {
        let mut r = Ring::new(keep);
        for i in 0..secs * 10 {
            let p = Packet { pts: i * SEC / 10, key: i % 20 == 0, data: Arc::from([0u8; 4]) };
            r.push_audio(p.clone());
            r.push_video(p);
        }
        r
    }

    #[test]
    fn keeps_enough_but_not_more() {
        let r = filled(60, 10);
        assert!(r.video[0].key);
        let span = r.video.back().unwrap().pts - r.video[0].pts;
        assert!(span >= 10 * SEC && span < 13 * SEC, "{span}");
        assert!(r.audio.len() <= r.video.len() + 2);
    }

    #[test]
    fn clip_starts_on_key_frame_before_wanted_time() {
        let r = filled(60, 10);
        let (v, a) = r.since(55 * SEC);
        assert!(v[0].key && v[0].pts == 54 * SEC);
        assert!(a[0].pts >= v[0].pts);
        assert!(r.since(0).0[0].key); // older than the buffer: everything that is left
        assert!(Ring::new(5).since(0).0.is_empty());
    }
}
