//! Notices kills by reading the kill feed with the text recognition built into Windows.
//!
//! Siege and Valorant have no official way to report kills to other programs, so this looks at the
//! picture instead: `You [weapon] Enemy` is a kill, `Enemy [weapon] You` is a death.
use crate::{capture::Crop, clip::Event, util::{Result, SEC}};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Security::Cryptography::CryptographicBuffer,
    core::HSTRING,
};

#[derive(Clone, Debug)]
pub struct Word { pub text: String, pub x: f32, pub y: f32, pub w: f32, pub h: f32, pub line: usize }

pub struct Reader { engine: OcrEngine }

impl Reader {
    pub fn new() -> Result<Reader> {
        let engine = OcrEngine::TryCreateFromUserProfileLanguages()
            .or_else(|_| OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from("en-US"))?))
            .map_err(|_| "Windows text recognition is not installed. Add an English language pack with 'Optical character recognition'.")?;
        Ok(Reader { engine })
    }

    pub fn read(&self, crop: &Crop, small_text: bool) -> Result<Vec<Word>> {
        // Feed text is small; recognition is far more reliable at twice the size.
        let max = OcrEngine::MaxImageDimension()?;
        let scale = if small_text && crop.w.max(crop.h) * 2 <= max { 2 } else { 1 };
        let (w, h, px) = enlarge(crop, scale);
        let buf = CryptographicBuffer::CreateFromByteArray(&px)?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(&buf, BitmapPixelFormat::Gray8, w as i32, h as i32)?;
        let mut words = Vec::new();
        for (n, line) in self.engine.RecognizeAsync(&bmp)?.join()?.Lines()?.into_iter().enumerate() {
            for word in line.Words()? {
                let r = word.BoundingRect()?;
                words.push(Word { text: word.Text()?.to_string_lossy(), x: r.X, y: r.Y + r.Height / 2.0, w: r.Width, h: r.Height, line: n });
            }
        }
        Ok(words)
    }
}

/// Brightness only (strongest channel, so coloured team names stay readable), smoothly enlarged.
fn enlarge(c: &Crop, scale: u32) -> (u32, u32, Vec<u8>) {
    let (w, h) = (c.w as usize, c.h as usize);
    let gray: Vec<u8> = c.bgra.chunks_exact(4).map(|p| p[0].max(p[1]).max(p[2])).collect();
    if scale == 1 { return (c.w, c.h, gray) }
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let (r0, r1) = (&gray[y * w..][..w], &gray[(y + 1).min(h - 1) * w..][..w]);
        for x in 0..w {
            let x1 = (x + 1).min(w - 1);
            let (a, b, c, d) = (r0[x] as u16, r0[x1] as u16, r1[x] as u16, r1[x1] as u16);
            let o = y * 2 * w * 2 + x * 2;
            out[o] = a as u8;
            out[o + 1] = ((a + b) / 2) as u8;
            out[o + w * 2] = ((a + c) / 2) as u8;
            out[o + w * 2 + 1] = ((a + b + c + d) / 4) as u8;
        }
    }
    (c.w * 2, c.h * 2, out)
}

/// Lower case, letters and digits only, with characters that OCR confuses made equal.
fn norm(s: &str) -> Vec<char> {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase)
        .map(|c| match c { '0' => 'o', '1' | 'i' | 'j' => 'l', '5' => 's', '8' => 'b', '2' => 'z', c => c }).collect()
}

fn distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diag = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let next = (diag + (x != y) as usize).min(row[j] + 1).min(row[j + 1] + 1);
            diag = std::mem::replace(&mut row[j + 1], next);
        }
    }
    row[b.len()]
}

/// Looks for the message at the end of a round: Some(true) for a win, Some(false) for a loss.
pub fn round_result(words: Vec<Word>, win_words: &str) -> Option<bool> {
    let lines: Vec<Vec<Vec<char>>> = rows(words).iter().map(|r| r.iter().map(|w| norm(&w.text)).collect()).collect();
    let shown = |phrases: &str| phrases.split(',').any(|p| {
        let want: Vec<Vec<char>> = p.split_whitespace().map(norm).filter(|w| !w.is_empty()).collect();
        // Short words must match exactly, or "own" and "now" would count as "won".
        let same = |a: &Vec<char>, b: &Vec<char>| distance(a, b) <= b.len() / 6;
        !want.is_empty() && lines.iter().any(|l| l.windows(want.len()).any(|w| w.iter().zip(&want).all(|(a, b)| same(a, b))))
    });
    if shown("lost, defeat") { Some(false) } else if shown(win_words) { Some(true) } else { None }
}

/// Names to look for on screen, each with the number it stands for.
pub struct Names(Vec<(usize, Vec<char>)>);

impl Names {
    pub fn new<'a>(names: impl Iterator<Item = (usize, &'a str)>) -> Names { Names(names.map(|(i, n)| (i, norm(n))).collect()) }

    /// Which names stand on their own on screen. A name inside a sentence, such as in chat, only
    /// counts in capitals, as the game writes its own titles.
    pub fn shown(&self, words: &[Word]) -> Vec<usize> {
        let mut found = Vec::new();
        for line in words.chunk_by(|a, b| a.line == b.line) {
            let parts: Vec<Vec<char>> = line.iter().map(|w| norm(&w.text)).collect();
            let apart = |i: usize| i == 0 || i == line.len() || line[i].x - line[i - 1].x - line[i - 1].w > 1.2 * line[i].h;
            for from in 0..line.len() {
                for to in from + 1..=line.len().min(from + 3) {
                    let joined = parts[from..to].concat();
                    let capitals = !line[from..to].iter().any(|w| w.text.contains(char::is_lowercase));
                    if !(capitals || apart(from) && apart(to)) { continue }
                    for (i, name) in &self.0 {
                        if distance(&joined, name) <= name.len() / 7 && !found.contains(i) { found.push(*i) }
                    }
                }
            }
        }
        found
    }
}

struct Seen { kind: Event, other: Vec<char>, last: i64 }

pub struct Tracker { names: Vec<Vec<char>>, seen: Vec<Seen> }

/// A line stays on screen for several seconds; until it has been gone this long it is the same kill.
const FORGET: i64 = 7 * SEC;

impl Tracker {
    pub fn new(names: &str) -> Tracker {
        Tracker { names: names.split(',').map(norm).filter(|n| n.len() >= 2).collect(), seen: vec![] }
    }

    pub fn has_names(&self) -> bool { !self.names.is_empty() }

    /// Returns what is new since the last look.
    pub fn update(&mut self, words: Vec<Word>, now: i64) -> Vec<Event> {
        self.seen.retain(|s| now - s.last < FORGET);
        let mut new = Vec::new();
        for row in rows(words) {
            let Some((kind, other)) = self.classify(&row) else { continue };
            // The weapon icon is misread differently each time, so compare loosely.
            let same = |s: &&mut Seen| s.kind == kind && {
                let longest = s.other.len().max(other.len());
                distance(&s.other, &other) * 5 <= longest * 2 || s.other.ends_with(&other) || other.ends_with(&s.other)
            };
            if let Some(s) = self.seen.iter_mut().find(same) { s.last = now; continue }
            self.seen.push(Seen { kind, other, last: now });
            new.push(kind);
        }
        new
    }

    fn classify(&self, row: &[Word]) -> Option<(Event, Vec<char>)> {
        let parts: Vec<Vec<char>> = row.iter().map(|w| norm(&w.text)).collect();
        let mut best: Option<(usize, usize, usize)> = None;
        for name in &self.names {
            for from in 0..parts.len() {
                for to in from + 1..=parts.len().min(from + 4) {
                    let joined = parts[from..to].concat();
                    let d = distance(&joined, name);
                    // One wrong character in four is still the same name; short names must be exact.
                    if d <= name.len() / 4 && best.is_none_or(|b| d < b.0) { best = Some((d, from, to)) }
                }
            }
        }
        let (_, from, to) = best?;
        let (left, right) = (parts[..from].concat(), parts[to..].concat());
        // One or two stray characters are usually the weapon icon, not a name.
        if right.len() >= 3 { Some((Event::Kill, right)) }
        else if left.len() >= 3 { Some((Event::Death, left)) }
        else { None }
    }
}

/// Groups words into feed lines. Windows often splits one line at the weapon icon.
fn rows(mut words: Vec<Word>) -> Vec<Vec<Word>> {
    words.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut rows: Vec<Vec<Word>> = Vec::new();
    for w in words {
        match rows.last_mut() {
            Some(r) if (w.y - r[0].y).abs() < 0.6 * w.h.max(r[0].h) => r.push(w),
            _ => rows.push(vec![w]),
        }
    }
    for r in &mut rows { r.sort_by(|a, b| a.x.total_cmp(&b.x)) }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(y: f32, words: &[&str]) -> Vec<Word> {
        words.iter().enumerate().map(|(i, t)| Word { text: t.to_string(), x: i as f32 * 90.0, y, w: 84.0, h: 20.0, line: y as usize }).collect()
    }

    #[test]
    fn kill_death_and_unrelated() {
        let mut t = Tracker::new("ShadowFox, Alt Name");
        assert_eq!(t.update(line(10.0, &["ShadowFox", "=", "Enemy123"]), 0), [Event::Kill]);
        assert_eq!(t.update(line(40.0, &["Enemy123", "ShadowFox"]), 0), [Event::Death]);
        assert_eq!(t.update(line(70.0, &["Mate", "Enemy9"]), 0), []);
        assert_eq!(t.update(line(70.0, &["ShadowFox"]), 0), []);
        assert_eq!(t.update(line(70.0, &["Alt", "Name", "SomeoneElse"]), 0), [Event::Kill]);
    }

    #[test]
    fn same_line_counts_once_even_when_misread() {
        let mut t = Tracker::new("ShadowFox");
        assert_eq!(t.update(line(10.0, &["ShadowFox", "Enemy123"]), 0).len(), 1);
        assert_eq!(t.update(line(40.0, &["Shad0wFox", "-F", "Enerny1Z3"]), SEC).len(), 0);
        assert_eq!(t.update(line(40.0, &["ShadowFox", "Bandit"]), 2 * SEC).len(), 1);
        assert_eq!(t.update(line(10.0, &["ShadowFox", "Enemy123"]), 20 * SEC).len(), 1);
    }

    #[test]
    fn several_kills_at_once() {
        let mut t = Tracker::new("Me77");
        let mut w = line(10.0, &["Me77", "Alpha"]);
        w.extend(line(45.0, &["Me77", "Bravo"]));
        w.extend(line(80.0, &["Charlie", "Delta"]));
        assert_eq!(t.update(w, 0), [Event::Kill, Event::Kill]);
    }

    #[test]
    fn similar_but_different_names_do_not_match() {
        let mut t = Tracker::new("Fox");
        assert_eq!(t.update(line(0.0, &["Fax", "Enemy"]), 0), []);
        assert!(!Tracker::new(" , ").has_names());
    }

    #[test]
    fn round_results() {
        let r = |w: &[&str]| round_result(line(0.0, w), "won, victory, round win");
        assert_eq!((r(&["ROUND", "WON"]), r(&["VlCT0RY"]), r(&["Round", "win"])), (Some(true), Some(true), Some(true)));
        assert_eq!((r(&["ROUND", "LOST"]), r(&["DEFEAT"])), (Some(false), Some(false)));
        assert_eq!((r(&["now", "own", "win"]), r(&[]), round_result(line(0.0, &["x"]), " , ")), (None, None, None));
    }

    #[test]
    fn names_on_screen() {
        let n = Names::new(["Bank", "Club House", "Kafe Dostoyevsky", "Oregon"].into_iter().enumerate());
        assert_eq!(n.shown(&line(0.0, &["CLUB", "HOUSE"])), [1]);
        assert_eq!(n.shown(&line(0.0, &["CLUBHOUSE"])), [1]);
        assert_eq!(n.shown(&line(0.0, &["RANKED", "BANK"])), [0]);
        assert_eq!(n.shown(&line(0.0, &["Bank"])), [0]);
        assert_eq!(n.shown(&line(0.0, &["KAFE", "D0STOYEVSKV"])), [2]);
        assert_eq!(n.shown(&line(0.0, &["go", "bank", "now"])), NO);
        assert_eq!(n.shown(&line(0.0, &["BLANK", "BONK", "HOUSE"])), NO);
        let offered: Vec<Word> = ["BANK", "OREGON"].iter().enumerate().flat_map(|(i, m)| line(i as f32 * 40.0, &[m])).collect();
        assert_eq!(n.shown(&offered), [0, 3]);
    }
    const NO: [usize; 0] = [];

    #[test]
    fn edit_distance() {
        let d = |a: &str, b: &str| distance(&a.chars().collect::<Vec<_>>(), &b.chars().collect::<Vec<_>>());
        assert_eq!((d("kitten", "sitting"), d("", "abc"), d("abc", "abc")), (3, 3, 0));
    }
}
