//! Keeps Clutch itself up to date. Every code change pushed to the project's repository is tested and
//! built by GitHub (`.github/workflows/build.yml`) and published with a small description, which is
//! all that is read here unless there is something newer.
use crate::util::{self, Result};
use serde::Deserialize;
use std::{fs, path::{Path, PathBuf}, process::Command, sync::OnceLock, time::{Duration, Instant, SystemTime}};
use windows::{
    Foundation::Uri,
    Security::Cryptography::{Core::{HashAlgorithmNames, HashAlgorithmProvider}, CryptographicBuffer},
    Storage::Streams::IBuffer,
    Web::Http::HttpClient,
    core::{Array, HSTRING},
};

pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

/// One change pushed to the repository.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Push { pub date: String, pub title: String }

/// The newest published version, as described by `latest.json`.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Latest {
    pub build: u32,
    pub sha256: String,
    /// The newest changes, latest first.
    #[serde(default)]
    pub pushes: Vec<Push>,
}

impl Latest {
    pub fn is_newer(&self) -> bool { self.build > build() }
}

/// This program's build number; 0 when it was built by hand.
pub fn build() -> u32 { option_env!("CLUTCH_BUILD").and_then(|b| b.parse().ok()).unwrap_or(0) }

fn releases() -> String { format!("{}/releases", env!("CARGO_PKG_REPOSITORY")) }

type Stamp = (u64, Option<SystemTime>);
fn stamp(p: &Path) -> Option<Stamp> { fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok())) }

/// This program's file, and what it looked like when this process started.
fn exe() -> &'static (PathBuf, Option<Stamp>) {
    static EXE: OnceLock<(PathBuf, Option<Stamp>)> = OnceLock::new();
    EXE.get_or_init(|| { let p = std::env::current_exe().unwrap_or_default(); let s = stamp(&p); (p, s) })
}

/// Call first thing, so that `replaced` can tell a new version from this one.
pub fn remember_exe() { exe(); }

/// Whether a newer version is in place and only a restart is missing.
pub fn replaced() -> bool { let (path, old) = exe(); stamp(path).is_some_and(|now| Some(now) != *old) }

/// A copy that cargo just built belongs to whoever is changing the code, and is left alone.
pub fn is_dev_copy() -> bool { in_target(&exe().0) }
fn in_target(p: &Path) -> bool { p.components().any(|c| c.as_os_str() == "target") }

fn download(url: &str) -> Result<IBuffer> {
    let get = || HttpClient::new()?.GetBufferAsync(&Uri::CreateUri(&HSTRING::from(url))?)?.join();
    get().map_err(|e: windows::core::Error| {
        util::log(&format!("{url}: {e}"));
        "GitHub could not be reached. Check your internet connection and try again.".into()
    })
}

fn bytes(buf: &IBuffer) -> Result<Array<u8>> {
    let mut out = Array::new();
    CryptographicBuffer::CopyToByteArray(buf, &mut out)?;
    Ok(out)
}

/// Asks GitHub for the newest version.
pub fn check() -> Result<Latest> {
    // The changing ending keeps Windows from answering with its own stored copy.
    let url = format!("{}/latest/download/latest.json?{}", releases(), util::unix_time());
    Ok(serde_json::from_slice(&bytes(&download(&url)?)?)?)
}

/// Downloads a version and puts it in place of this one. It takes effect at the next start.
pub fn install(new: &Latest) -> Result<()> {
    if is_dev_copy() { return Err("This copy was built from the code. Use git pull and build it again.".into()) }
    if replaced() { return Ok(()) }
    let data = download(&format!("{}/download/build-{}/Clutch.exe", releases(), new.build))?;
    let hash = HashAlgorithmProvider::OpenAlgorithm(&HashAlgorithmNames::Sha256()?)?.HashData(&data)?;
    let hash = CryptographicBuffer::EncodeToHexString(&hash)?.to_string_lossy();
    if !hash.eq_ignore_ascii_case(&new.sha256) { return Err("The download was damaged. Try again later.".into()) }
    let path = &exe().0;
    let fresh = sibling(path, "new");
    let result = fs::write(&fresh, &*bytes(&data)?).map_err(Into::into).and_then(|_| starts(&fresh)).and_then(|_| swap(path, &fresh));
    let _ = fs::remove_file(&fresh);
    result?;
    util::log(&format!("updated from build {} to build {}", build(), new.build));
    Ok(())
}

/// Checks, and installs what is newer. True when a new version is in place.
pub fn run() -> Result<bool> {
    let new = check()?;
    if new.is_newer() { install(&new)? }
    Ok(new.is_newer())
}

/// `Clutch.exe` as `Clutch.new-1234.exe`, unique to this process.
fn sibling(path: &Path, kind: &str) -> PathBuf { path.with_extension(format!("{kind}-{}.exe", std::process::id())) }

/// Makes sure the new program runs on this PC before it replaces one that does.
fn starts(program: &Path) -> Result<()> {
    let mut child = Command::new(program).arg("--check").spawn()?;
    let begun = Instant::now();
    loop {
        if let Some(s) = child.try_wait()? {
            return if s.success() { Ok(()) } else { Err("The new version does not start on this PC, so the old one was kept.".into()) };
        }
        if begun.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("The new version did not answer, so the old one was kept.".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Windows does not let a running program be overwritten, but it can be renamed.
fn swap(path: &Path, fresh: &Path) -> Result<()> {
    let old = sibling(path, "old");
    let _ = fs::remove_file(&old);
    fs::rename(path, &old)?;
    if let Err(e) = fs::rename(fresh, path) {
        fs::rename(&old, path)?;
        return Err(e.into());
    }
    Ok(())
}

/// Removes what earlier updates left behind. Files still in use stay until next time.
pub fn clean_up() { if !is_dev_copy() { clean(&exe().0) } }

fn clean(path: &Path) {
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem()) else { return };
    let stem = stem.to_string_lossy();
    for f in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(&*stem).and_then(|r| r.strip_suffix(".exe")) else { continue };
        let Some(id) = rest.strip_prefix(".old-").or_else(|| rest.strip_prefix(".new-")) else { continue };
        if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) { let _ = fs::remove_file(f.path()); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swaps_and_cleans_only_its_own_files() {
        let dir = std::env::temp_dir().join(format!("clutch update test {}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (exe, fresh) = (dir.join("Clutch.exe"), dir.join("Clutch.new-1.exe"));
        fs::write(&exe, "old").unwrap();
        fs::write(&fresh, "new").unwrap();
        fs::write(dir.join("Clutch.old-notes.exe"), "mine").unwrap();
        swap(&exe, &fresh).unwrap();
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new");
        // Without a new file the old one goes back.
        assert!(swap(&exe, &fresh).is_err());
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new");
        fs::write(&fresh, "new").unwrap();
        swap(&exe, &fresh).unwrap();
        clean(&exe);
        let mut left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|f| f.file_name().into_string().unwrap()).collect();
        left.sort();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(left, ["Clutch.exe", "Clutch.old-notes.exe"]);
    }

    #[test]
    fn reads_the_description() {
        let l: Latest = serde_json::from_str(r#"{"build":4000000,"sha256":"ab","pushes":[{"date":"2027-01-01","title":"Fix"}]}"#).unwrap();
        assert!(l.is_newer() && l.pushes[0].title == "Fix");
        assert!(!Latest { build: 0, ..l }.is_newer());
        assert!(in_target(Path::new(r"C:\clutch\target\release\clutch.exe")) && !in_target(Path::new(r"C:\clutch\Clutch.exe")));
    }
}
