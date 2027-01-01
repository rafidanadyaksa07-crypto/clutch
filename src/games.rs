//! Finds installed games in the Steam, Epic, Ubisoft and Riot libraries by reading the lists those
//! launchers keep on disk. Nothing is started, changed or sent anywhere.
use crate::{config::{Config, Game}, util};
use serde_json::Value;
use std::{fs, path::{Path, PathBuf}};
use windows::{Win32::{Foundation::ERROR_SUCCESS, System::Registry::*}, core::{HSTRING, PWSTR}};

/// `player` is the in-game name, where the launcher gives it away.
#[derive(Clone, PartialEq, Default, Debug)]
pub struct Found { pub name: String, pub exe: String, pub player: String }

pub fn reg_text(root: HKEY, path: &str, name: &str) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = size_of_val(&buf) as u32;
    unsafe { RegGetValueW(root, &HSTRING::from(path), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut size)).ok().ok()? };
    Some(String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0)?]))
}

fn reg_children(root: HKEY, path: &str) -> Vec<String> {
    let (mut key, mut out) = (HKEY::default(), Vec::new());
    unsafe {
        if RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ, &mut key) != ERROR_SUCCESS { return out }
        loop {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            if RegEnumKeyExW(key, out.len() as u32, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) != ERROR_SUCCESS { break }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// Values of `"key"  "value"` lines in Valve's text format.
fn vdf<'a>(text: &'a str, key: &'a str) -> impl Iterator<Item = String> + 'a {
    text.lines().filter_map(move |l| {
        let mut parts = l.trim().split('"').skip(1);
        (parts.next()? == key).then(|| parts.nth(1).map(|v| v.replace(r"\\", r"\")))?
    })
}

pub fn steam_libraries() -> Vec<PathBuf> {
    let Some(steam) = reg_text(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath") else { return vec![] };
    let list = fs::read_to_string(Path::new(&steam).join("steamapps/libraryfolders.vdf")).unwrap_or_default();
    vdf(&list, "path").map(PathBuf::from).collect()
}

/// Programs that come with a game but are not the game.
fn is_helper(exe: &str) -> bool {
    let e = exe.to_lowercase();
    if e.ends_with("-win64-shipping.exe") { return false } // how Unreal names the game itself
    ["crash", "install", "setup", "redist", "unins", "launch", "helper", "anticheat", "easyanti", "battleye", "beservice", "_be.", "_eac.",
        "report", "updat", "server", "client", "webview", "cefprocess", "dotnet", "directx", "dxweb", "editor", "tool", "dowser", "benchmark"]
        .iter().any(|w| e.contains(w))
}

/// The game's own program: the largest one that is not a helper.
fn main_exe(dir: &Path, depth: u32) -> Option<(u64, String)> {
    let mut best = None;
    for f in fs::read_dir(dir).ok()?.flatten() {
        let Ok(kind) = f.file_type() else { continue };
        let name = f.file_name().to_string_lossy().into_owned();
        let found = if kind.is_dir() {
            if depth == 0 { None } else { main_exe(&f.path(), depth - 1) }
        } else if name.to_lowercase().ends_with(".exe") && !is_helper(&name) {
            f.metadata().ok().map(|m| (m.len(), name))
        } else { None };
        best = best.max(found);
    }
    best
}

fn clean(name: &str) -> String { name.replace(['™', '®', '©'], "").trim().to_string() }

fn found(name: &str, dir: &Path) -> Option<Found> {
    Some(Found { name: clean(name), exe: main_exe(dir, 5)?.1, ..Default::default() })
}

fn files(dir: &Path, end: &str) -> Vec<String> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().ends_with(end))
        .filter_map(|f| fs::read_to_string(f.path()).ok()).collect()
}

fn steam(out: &mut Vec<Found>) {
    for lib in steam_libraries().iter().map(|l| l.join("steamapps")) {
        for app in files(&lib, ".acf") {
            let (Some(name), Some(dir)) = (vdf(&app, "name").next(), vdf(&app, "installdir").next()) else { continue };
            let other = ["Steamworks", "Steam Linux", "Proton", "Soundtrack", "Dedicated Server", "SteamVR", "Wallpaper Engine"];
            if !other.iter().any(|o| name.contains(o)) { out.extend(found(&name, &lib.join("common").join(dir))) }
        }
    }
}

fn epic(item: &str) -> Option<Found> {
    let v: Value = serde_json::from_str(item).ok()?;
    let s = |k: &str| v[k].as_str().unwrap_or("");
    if !v["AppCategories"].as_array()?.iter().any(|c| c == "games") { return None }
    let exe = s("LaunchExecutable").rsplit(['/', '\\']).next()?.to_string();
    found(s("DisplayName"), Path::new(s("InstallLocation")))
        .or_else(|| (!exe.is_empty() && Path::new(s("InstallLocation")).join(s("LaunchExecutable")).exists()).then(|| Found { name: clean(s("DisplayName")), exe, ..Default::default() }))
}

fn ubisoft(out: &mut Vec<Found>) {
    let key = r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs";
    for id in reg_children(HKEY_LOCAL_MACHINE, key) {
        let Some(dir) = reg_text(HKEY_LOCAL_MACHINE, &format!(r"{key}\{id}"), "InstallDir") else { continue };
        let dir = Path::new(&dir);
        if let Some(name) = dir.file_name() { out.extend(found(&name.to_string_lossy(), dir)) }
    }
}

/// The name without its #tag from a Riot Client log. The kill feed shows it that way.
fn riot_name(log: &str) -> Option<String> {
    let full = log.lines().rev().find_map(|l| l.split_once("Player display name update received: "))?.1.trim();
    let name = full.rsplit_once('#')?.0.trim();
    (!name.is_empty()).then(|| name.into())
}

/// The signed-in Riot player, from the newest client log that mentions one.
fn riot_player() -> Option<String> {
    let logs = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Riot Games\Riot Client\Logs");
    let mut all: Vec<PathBuf> = fs::read_dir(logs).ok()?.flatten().filter_map(|d| fs::read_dir(d.path()).ok()).flatten().flatten()
        .map(|f| f.path()).filter(|p| p.to_string_lossy().ends_with("Riot Client.log")).collect();
    // The names start with the date.
    all.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    all.iter().find_map(|p| riot_name(&String::from_utf8_lossy(&fs::read(p).ok()?)))
}

fn riot(data: &Path, out: &mut Vec<Found>) {
    for d in fs::read_dir(data.join(r"Riot Games\Metadata")).into_iter().flatten().flatten() {
        for y in files(&d.path(), ".product_settings.yaml") {
            let dir = y.lines().find_map(|l| l.strip_prefix("product_install_full_path:")).map(|p| p.trim().trim_matches('"').to_string());
            let id = d.file_name().to_string_lossy().split('.').next().unwrap_or("").replace('_', " ");
            let name = id.split(' ').map(|w| match w { "of" => w.into(), _ => w[..1].to_uppercase() + &w[1..] }).collect::<Vec<_>>().join(" ");
            let Some(mut game) = dir.and_then(|d| found(&name, Path::new(&d))) else { continue };
            if name == "Valorant" { game.player = riot_player().unwrap_or_default() }
            out.push(game);
        }
    }
}

/// Every installed game. Reads many folders, so call it away from the interface thread.
pub fn scan() -> Vec<Found> {
    let data = PathBuf::from(std::env::var_os("ProgramData").unwrap_or_default());
    let mut out = Vec::new();
    steam(&mut out);
    ubisoft(&mut out);
    riot(&data, &mut out);
    out.extend(files(&data.join(r"Epic\EpicGamesLauncher\Data\Manifests"), ".item").iter().filter_map(|i| epic(i)));
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out.dedup_by(|a, b| a.exe.eq_ignore_ascii_case(&b.exe));
    out
}

/// Adds games that are not listed yet and were not removed by the user, and returns how many.
/// Their kill feeds are unknown, so they start with the hotkey only.
pub fn add_new(cfg: &mut Config, found: &[Found]) -> usize {
    let before = cfg.games.len();
    for f in found {
        // Fill in the player's name, and follow a rename, but never replace one the user typed.
        for g in cfg.games.iter_mut().filter(|g| !f.player.is_empty() && g.is(&f.exe)) {
            if g.player.trim().is_empty() || g.player == g.found_player {
                g.player = f.player.clone();
                g.found_player = f.player.clone();
            }
        }
        let known = cfg.games.iter().any(|g| g.is(&f.exe) || g.found.eq_ignore_ascii_case(&f.exe) || g.name.eq_ignore_ascii_case(&f.name));
        if known || cfg.removed.iter().any(|r| r.eq_ignore_ascii_case(&f.exe)) { continue }
        cfg.games.push(Game { name: f.name.clone(), exe: f.exe.clone(), found: f.exe.clone(), ..Default::default() });
    }
    cfg.games.len() - before
}

/// Scans and stores what is new; true when anything was. For the recorder, which has no window.
pub fn refresh() -> bool {
    let found = scan();
    let Some(mut cfg) = Config::wait_load() else { return false };
    let old = cfg.clone();
    let n = add_new(&mut cfg, &found);
    if n > 0 { util::log(&format!("found {n} new game{} on this PC", if n == 1 { "" } else { "s" })) }
    cfg != old && cfg.save().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "prints what is installed on this PC"]
    fn show_this_pc() { for f in scan() { println!("{f:?}") } }

    #[test]
    fn reads_valve_lists() {
        let v = "\"0\"\n{\n\t\t\"path\"\t\t\"C:\\\\Steam\"\n}\n\t\t\"path\"\t\t\"D:\\\\Steam Library\"\n\"odd\n\"path\"";
        assert_eq!(vdf(v, "path").collect::<Vec<_>>(), [r"C:\Steam", r"D:\Steam Library"]);
    }

    #[test]
    fn picks_the_game_itself() {
        let dir = std::env::temp_dir().join(format!("clutch scan test {}", std::process::id()));
        let bin = dir.join(r"Shooter\Binaries\Win64");
        fs::create_dir_all(&bin).unwrap();
        for (p, n) in [(dir.join("Shooter.exe"), 10), (dir.join("UbisoftConnectInstaller.exe"), 900), (bin.join("ShooterClient-Win64-Shipping.exe"), 500), (bin.join("big.dll"), 999)] {
            fs::write(p, vec![0; n]).unwrap();
        }
        let item = |cat: &str| serde_json::json!({"DisplayName": "Shooter™", "InstallLocation": dir, "LaunchExecutable": "Shooter.exe", "AppCategories": [cat]}).to_string();
        let (game, tool) = (epic(&item("games")), epic(&item("engines")));
        let gone = found("Gone", &dir.join("not here"));
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(game, Some(Found { name: "Shooter".into(), exe: "ShooterClient-Win64-Shipping.exe".into(), ..Default::default() }));
        assert_eq!((tool, gone), (None, None));
    }

    #[test]
    fn reads_the_riot_name() {
        let log = "1| SDK: chat: Player display name update received: old#1\n2| x\n3| SDK: chat: Player display name update received: new name#EU1\r\n4| y";
        assert_eq!(riot_name(log).as_deref(), Some("new name"));
        assert_eq!((riot_name("nothing"), riot_name("Player display name update received: #")), (None, None));
    }

    #[test]
    fn fills_in_names_but_keeps_typed_ones() {
        let f = |p: &str| [Found { name: "Valorant".into(), exe: "VALORANT-Win64-Shipping.exe".into(), player: p.into() }];
        let mut cfg = Config::default();
        let name = |c: &Config| c.games.iter().find(|g| g.name == "Valorant").unwrap().player.clone();
        for (given, want) in [("a", "a"), ("b", "b"), ("", "b")] { add_new(&mut cfg, &f(given)); assert_eq!(name(&cfg), want) }
        cfg.games.iter_mut().find(|g| g.name == "Valorant").unwrap().player = "typed".into();
        add_new(&mut cfg, &f("c"));
        assert_eq!(name(&cfg), "typed");
    }

    #[test]
    fn adds_each_game_once() {
        let f = |n: &str, e: &str| Found { name: n.into(), exe: e.into(), ..Default::default() };
        let all = [f("Tom Clancy's Rainbow Six Siege", "RainbowSix.exe"), f("Hearts of Iron IV", "hoi4.exe"), f("Old", "old.exe")];
        let mut cfg = Config { removed: vec!["OLD.exe".into()], ..Default::default() };
        let n = cfg.games.len();
        assert_eq!((add_new(&mut cfg, &all), add_new(&mut cfg, &all)), (1, 0));
        assert_eq!(cfg.games[n].exe, "hoi4.exe");
        cfg.games[n].exe = "other.exe".into(); // corrected by the user
        cfg.games[n].name = "HOI".into();
        assert_eq!(add_new(&mut cfg, &all), 0);
    }
}
