use crate::util;
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Codec { H264, Hevc }

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Quality { Compact, Balanced, High }

/// How kills are noticed in a game.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Detector {
    /// Hotkey clips only.
    Manual,
    /// Counter-Strike's official Game State Integration.
    Cs2,
    /// Reads the on-screen kill feed and looks for the player's name.
    KillFeed,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum ClipWhen {
    /// Multikills, aces, and kills that decided a round.
    Highlights,
    /// Only kills that decided a round the player's team won.
    RoundWon,
    EveryKill,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Game {
    pub name: String,
    /// The program's file name. Without ".exe" it is only the start, so every variant matches.
    pub exe: String,
    pub detector: Detector,
    /// The player's in-game names, separated by commas.
    pub player: String,
    /// Kill feed area as fractions of the picture: left, top, right, bottom.
    pub feed: [f32; 4],
    /// Unset means the best fit for the game; see `clip_when`.
    pub when: Option<ClipWhen>,
    /// Words the game shows when the player's team wins a round, separated by commas.
    pub win_words: String,
    /// Where those words appear, like `feed`.
    pub win_area: [f32; 4],
    pub enabled: bool,
    /// The program a library scan found, so a scan never adds the same game twice.
    pub found: String,
    /// The player name a scan filled in.
    pub found_player: String,
}

impl Default for Game {
    fn default() -> Self {
        Game {
            name: String::new(), exe: String::new(), detector: Detector::Manual,
            player: String::new(), feed: [0.68, 0.04, 1.0, 0.32], enabled: true,
            when: None, win_words: "won, victory".into(), win_area: [0.2, 0.05, 0.8, 0.55], found: String::new(), found_player: String::new(),
        }
    }
}

impl Game {
    /// Round-based shooters clip highlights unless told otherwise; the rest clip every kill.
    pub fn clip_when(&self) -> ClipWhen {
        let rounds = ["rainbowsix", "cs2", "valorant"].iter().any(|e| self.exe.to_lowercase().starts_with(e));
        self.when.unwrap_or(if rounds { ClipWhen::Highlights } else { ClipWhen::EveryKill })
    }

    pub fn is_siege(&self) -> bool { self.exe.to_lowercase().starts_with("rainbowsix") }

    /// Whether the end of rounds matters, which needs more footage in memory.
    pub fn follows_rounds(&self) -> bool { self.detector != Detector::Manual && self.clip_when() != ClipWhen::EveryKill }
    pub fn matches(&self, exe: &str) -> bool { self.enabled && self.is(exe) }

    /// Whether `exe` is this game's program.
    pub fn is(&self, exe: &str) -> bool {
        let (want, exe) = (self.exe.trim().to_lowercase(), exe.to_lowercase());
        if want.ends_with(".exe") { exe == want } else { !want.is_empty() && exe.starts_with(&want) }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub clip_dir: PathBuf,
    pub fps: u32,
    /// Output height; 0 keeps the game's own resolution.
    pub height: u32,
    pub codec: Codec,
    pub quality: Quality,
    pub before_secs: u32,
    pub after_secs: u32,
    pub hotkey: String,
    pub hotkey_secs: u32,
    pub record_mic: bool,
    pub clip_deaths: bool,
    pub sound: bool,
    pub gsi_token: String,
    pub games: Vec<Game>,
    /// Download new Siege tips when the window opens.
    pub update_tips: bool,
    /// Install new versions of Clutch without asking.
    pub auto_update: bool,
    /// Link to the Discord channel that clips can be sent to.
    pub discord: String,
    /// Siege maps the user would rather not play.
    pub avoid_maps: Vec<String>,
    /// Programs of found games the user removed from the list.
    pub removed: Vec<String>,
}

pub const GSI_PORT: u16 = 38917;

impl Default for Config {
    fn default() -> Self {
        let game = |name: &str, exe: &str, detector| Game {
            name: name.into(), exe: exe.into(), detector, ..Default::default()
        };
        Config {
            enabled: true,
            clip_dir: PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Videos").join("Clutch"),
            fps: 60,
            height: 0,
            codec: Codec::H264,
            quality: Quality::High,
            before_secs: 12,
            after_secs: 5,
            hotkey: "Alt+F8".into(),
            hotkey_secs: 30,
            record_mic: false,
            clip_deaths: false,
            sound: true,
            gsi_token: String::new(),
            update_tips: true,
            auto_update: true,
            discord: String::new(),
            avoid_maps: vec![],
            removed: vec![],
            games: vec![
                game("Rainbow Six Siege", "RainbowSix", Detector::KillFeed),
                game("Counter-Strike 2", "cs2", Detector::Cs2),
                game("Valorant", "VALORANT-Win64-Shipping", Detector::KillFeed),
                game("Apex Legends", "r5apex", Detector::KillFeed),
                game("Overwatch 2", "Overwatch", Detector::KillFeed),
            ],
        }
    }
}

fn new_token() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("{:016x}{:016x}", RandomState::new().hash_one(1), RandomState::new().hash_one(2))
}

impl Config {
    pub fn path() -> PathBuf { util::data_dir().join("config.json") }

    /// The saved settings, or defaults when there are none.
    pub fn load() -> Config {
        Self::wait_load().unwrap_or_else(|| {
            util::log("config.json is locked by another program; using defaults for now");
            Config { gsi_token: new_token(), ..Default::default() }
        })
    }

    /// Gives a program that holds the file, such as a virus scanner, two seconds to finish.
    pub fn wait_load() -> Option<Config> {
        (0..20).find_map(|n| {
            if n > 0 { std::thread::sleep(std::time::Duration::from_millis(100)) }
            Self::try_load()
        })
    }

    /// None while another program keeps the file from being read. Falling back to defaults then would
    /// let the next change overwrite the user's settings.
    pub fn try_load() -> Option<Config> {
        let path = Self::path();
        let mut cfg = match fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                // Keep the unreadable file so nothing the user typed is lost.
                let _ = fs::rename(&path, path.with_extension("broken.json"));
                util::log(&format!("config.json could not be read ({e}); using defaults"));
                Config::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(_) => return None,
        };
        if cfg.gsi_token.is_empty() {
            cfg.gsi_token = new_token();
            let _ = cfg.save();
        }
        cfg.clamp();
        Some(cfg)
    }

    fn clamp(&mut self) {
        self.fps = self.fps.clamp(15, 144);
        self.before_secs = self.before_secs.clamp(3, 60);
        self.after_secs = self.after_secs.clamp(1, 30);
        self.hotkey_secs = self.hotkey_secs.clamp(5, 120);
    }

    pub fn save(&self) -> std::io::Result<()> {
        util::write_atomic(&Self::path(), &serde_json::to_vec_pretty(self).unwrap())
    }

    /// Target bitrate, from bits per pixel. HEVC needs roughly a third less for the same picture.
    pub fn bitrate(&self, w: u32, h: u32) -> u32 {
        let bpp = match self.quality { Quality::Compact => 0.07, Quality::Balanced => 0.11, Quality::High => 0.17 };
        let codec = if self.codec == Codec::Hevc { 0.65 } else { 1.0 };
        (w as f64 * h as f64 * self.fps as f64 * bpp * codec) as u32
    }

    /// How much footage has to stay in memory. Waiting for the end of a round takes more.
    pub fn buffer_secs(&self, rounds: bool) -> u32 {
        let wait = if rounds { (crate::rounds::LOOKBACK / util::SEC) as u32 + 2 } else { 0 };
        (self.before_secs + wait).max(self.hotkey_secs)
    }
}

/// What the recorder is doing, written to disk for the interface to show.
#[derive(Serialize, Deserialize, Clone, PartialEq, Default, Debug)]
#[serde(default)]
pub struct Status {
    pub recording: bool,
    pub game: String,
    pub detail: String,
    pub error: String,
    pub clips_saved: u32,
    /// What was last read in a kill feed, to help place the area correctly.
    pub feed_game: String,
    pub feed_text: String,
    pub win_text: String,
    /// The Siege map last seen on screen, and when, in seconds since 1970.
    pub map: String,
    pub map_at: u64,
    /// Maps last offered in the map ban phase, and when.
    pub ban_maps: Vec<String>,
    pub ban_at: u64,
}

impl Status {
    pub fn path() -> PathBuf { util::data_dir().join("status.json") }
    pub fn load() -> Status {
        fs::read(Self::path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    pub fn save(&self) { let _ = util::write_atomic(&Self::path(), &serde_json::to_vec(self).unwrap()); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_matching_covers_variants() {
        let g = Game { exe: "RainbowSix".into(), ..Default::default() };
        assert!(g.matches("RainbowSix_Vulkan.exe") && g.matches("rainbowsix.exe"));
        assert!(!g.matches("explorer.exe"));
        assert!(!Game::default().matches("anything.exe"));
        let g = Game { exe: "Game.exe".into(), ..Default::default() };
        assert!(g.matches("game.exe") && !g.matches("GameBar.exe"));
    }

    #[test]
    fn a_locked_file_is_not_mistaken_for_a_missing_one() {
        use std::os::windows::fs::OpenOptionsExt;
        let existed = Config::path().exists();
        Config::load(); // creates the file if there is none
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(Config::path()).unwrap();
        assert!(Config::try_load().is_none());
        drop(lock);
        assert!(Config::try_load().is_some());
        if !existed { fs::remove_file(Config::path()).unwrap() }
    }

    #[test]
    fn old_or_partial_config_still_loads() {
        let c: Config = serde_json::from_str(r#"{"fps":30}"#).unwrap();
        assert_eq!((c.fps, c.before_secs), (30, 12));
        let wins = |exe: &str| serde_json::from_value::<Game>(serde_json::json!({"exe": exe, "detector": "KillFeed"})).unwrap().follows_rounds();
        assert!(wins("RainbowSix") && wins("VALORANT-Win64-Shipping") && !wins("r5apex"));
    }
}
