//! Rainbow Six Siege advice. All of it lives in `data/siege.json`, which is built into the program;
//! a newer copy is downloaded from the project's repository, so tips improve without a new version.
use crate::util::{self, Result};
use serde::Deserialize;
use std::{fs, path::PathBuf, time::{Duration, SystemTime}};
use windows::{Foundation::Uri, Web::Http::HttpClient, core::HSTRING};

const BUILT_IN: &str = include_str!("../data/siege.json");
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

/// A short name and what to do.
#[derive(Deserialize, Clone)]
pub struct Tip { pub name: String, pub text: String }

#[derive(Deserialize, Clone)]
pub struct Strat {
    pub name: String,
    pub goal: String,
    /// Operators and their job.
    pub team: Vec<Tip>,
    pub steps: Vec<String>,
}

#[derive(Deserialize, Clone)]
pub struct Site { pub floor: String, pub rooms: String }

/// Operators a competitive team brings to one site.
#[derive(Deserialize, Clone)]
pub struct Lineup { pub side: String, pub site: String, pub operators: String, pub idea: String, pub credit: String }

#[derive(Deserialize, Clone)]
pub struct Map {
    pub name: String,
    /// Other ways the game may show the name.
    #[serde(default)]
    pub also: Vec<String>,
    pub sites: Vec<Site>,
    pub attack: Vec<String>,
    pub defend: Vec<String>,
    /// Defenders that shared plans for this map use most.
    pub picks: String,
    /// Names of the general strats that suit this map.
    pub plans: Vec<String>,
    /// Which defender to ban while attacking, and which attacker while defending.
    pub ban_attacking: String,
    pub ban_defending: String,
    /// How often ranked players ban it, in percent, where known.
    #[serde(default)]
    pub banned: f32,
    #[serde(default)]
    pub lineups: Vec<Lineup>,
}

#[derive(Deserialize, Clone)]
pub struct Ban { pub name: String, pub rate: String, pub text: String }

#[derive(Deserialize, Clone)]
pub struct Bans { pub checked: String, pub maps: Vec<Tip>, pub operators: Vec<Tip>, pub attackers: Vec<Ban>, pub defenders: Vec<Ban> }

#[derive(Deserialize, Clone)]
pub struct Siege {
    /// Date of the last change, as `2027-01-31`. The newest file wins.
    pub updated: String,
    pub season_name: String,
    pub attack: Vec<Tip>,
    pub defend: Vec<Tip>,
    pub fights: Vec<Tip>,
    pub tricks: Vec<Tip>,
    pub season: Vec<Tip>,
    pub strats: Vec<Strat>,
    pub maps_checked: String,
    pub maps: Vec<Map>,
    pub bans: Bans,
}

fn saved() -> PathBuf { util::data_dir().join("siege.json") }

/// Reads advice, refusing anything incomplete: the window relies on every list having entries.
fn parse(text: &str) -> Result<Siege> {
    let s: Siege = serde_json::from_str(text)?;
    let lists = [&s.attack, &s.defend, &s.fights, &s.tricks, &s.season, &s.bans.maps, &s.bans.operators];
    let full = lists.iter().all(|l| !l.is_empty()) && !s.strats.is_empty() && !s.maps.is_empty();
    if full && s.updated.len() == 10 { Ok(s) } else { Err("the tips file is incomplete".into()) }
}

/// The newest advice on this PC.
pub fn load() -> Siege {
    let built_in = parse(BUILT_IN).expect("data/siege.json is checked by the tests");
    match fs::read_to_string(saved()).ok().and_then(|t| parse(&t).ok()) {
        Some(s) if s.updated >= built_in.updated => s,
        _ => built_in,
    }
}

/// Where the newest advice is published: this project's repository.
fn address() -> Option<String> {
    let repo = env!("CARGO_PKG_REPOSITORY").strip_prefix("https://github.com/")?;
    Some(format!("https://raw.githubusercontent.com/{repo}/main/data/siege.json"))
}

/// Whether published advice should replace what is on this PC. It is only compared with the built-in
/// copy, not the last download, so a wrong date in a published file can be corrected later.
fn is_current(text: &str) -> Result<bool> { Ok(parse(text)?.updated >= parse(BUILT_IN)?.updated) }

/// Downloads newer advice. Without `force`, at most every few hours.
pub fn update(force: bool) -> Result<()> {
    let stamp = util::data_dir().join("tips-checked");
    let recent = fs::metadata(&stamp).and_then(|m| m.modified()).is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|d| d < CHECK_EVERY));
    let Some(url) = address().filter(|_| force || !recent) else { return Ok(()) };
    // The changing ending keeps Windows from answering with its own stored copy.
    let url = Uri::CreateUri(&HSTRING::from(format!("{url}?{}", util::timestamp().replace(' ', "-"))))?;
    let text = HttpClient::new()?.GetStringAsync(&url)?.join()?.to_string_lossy();
    if is_current(&text)? { util::write_atomic(&saved(), text.as_bytes())? }
    fs::write(stamp, "")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_is_complete() {
        let s = parse(BUILT_IN).unwrap();
        for t in [&s.attack, &s.defend, &s.fights, &s.tricks, &s.season, &s.bans.maps, &s.bans.operators].into_iter().flatten() {
            assert!(t.name.len() < 32 && t.text.ends_with(['.', '?']), "{}", t.name);
        }
        assert!(s.strats.iter().all(|s| s.steps.len() >= 5 && s.goal.ends_with('.')));
        assert!(s.maps.windows(2).all(|m| m[0].name < m[1].name));
        for m in &s.maps {
            assert!(!m.sites.is_empty() && !m.attack.is_empty() && !m.defend.is_empty() && !m.picks.is_empty(), "{}", m.name);
            assert!(m.attack.iter().chain(&m.defend).chain([&m.ban_attacking, &m.ban_defending]).all(|l| l.ends_with('.')), "{}", m.name);
            assert!(!m.plans.is_empty() && m.plans.iter().all(|p| s.strats.iter().any(|s| s.name == *p)), "{}", m.name);
            assert!(m.lineups.iter().all(|l| l.operators.split(", ").count() == 5 && !l.credit.is_empty()), "{}", m.name);
        }
        assert!(s.bans.attackers.len() >= 3 && s.bans.defenders.len() >= 3);
    }

    #[test]
    fn only_older_advice_than_built_in_is_skipped() {
        let dated = |d: &str| BUILT_IN.replacen(&parse(BUILT_IN).unwrap().updated, d, 1);
        assert!(is_current(BUILT_IN).unwrap() && is_current(&dated("2072-01-01")).unwrap());
        assert!(!is_current(&dated("2020-01-01")).unwrap() && is_current("{}").is_err());
    }

    #[test]
    fn damaged_files_are_refused() {
        assert!(parse("").is_err() && parse("{}").is_err() && parse("<html>").is_err());
        let empty = BUILT_IN.replacen("\"strats\": [", "\"strats\": [], \"unused\": [", 1);
        assert!(parse(&empty).is_err());
    }
}
