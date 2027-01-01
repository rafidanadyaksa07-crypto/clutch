//! Small Win32 helpers shared by the recorder and the interface.
use std::{fs, path::{Path, PathBuf}, sync::OnceLock};
use windows::{
    Win32::{
        Foundation::SYSTEMTIME,
        Storage::FileSystem::GetDiskFreeSpaceExW,
        System::{Performance::*, SystemInformation::GetLocalTime},
    },
    core::HSTRING,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// One second in the 100 ns units used by Media Foundation, WASAPI and every timestamp here.
pub const SEC: i64 = 10_000_000;

/// Converts a raw performance-counter value to 100 ns units.
pub fn qpc_to_100ns(ticks: i64) -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let f = *FREQ.get_or_init(|| unsafe {
        let mut f = 0;
        let _ = QueryPerformanceFrequency(&mut f);
        f.max(1)
    });
    (ticks as i128 * SEC as i128 / f as i128) as i64
}

/// Current time on the clock shared by screen and audio capture.
pub fn now() -> i64 {
    let mut t = 0;
    unsafe { let _ = QueryPerformanceCounter(&mut t); }
    qpc_to_100ns(t)
}

/// Seconds since 1970, for times that other processes read.
pub fn unix_time() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Local time as `2027-01-31 21-05-09`, which sorts by name and is legal in file names.
pub fn timestamp() -> String {
    let t: SYSTEMTIME = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

pub fn free_disk_bytes(dir: &Path) -> Option<u64> {
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir), Some(&mut free), None, None).ok()? };
    Some(free)
}

/// Folder for settings, status and the log. `CLUTCH_HOME` overrides it for testing.
pub fn data_dir() -> PathBuf {
    let dir = std::env::var_os("CLUTCH_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Clutch")
    });
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Writes through a temporary file so a reader never sees half a file.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)
}

pub fn log(msg: &str) {
    use std::io::Write;
    let path = data_dir().join("clutch.log");
    let big = fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024);
    let file = fs::OpenOptions::new().create(true).write(true).append(!big).truncate(big).open(&path);
    if let Ok(mut f) = file {
        let _ = writeln!(f, "{}  {msg}", timestamp());
    }
}
