//! Saved clips on disk, and the few Windows shell actions the interface offers for them.
use crate::{clip::PARTIAL, util::Result};
use std::{fs, path::{Path, PathBuf}};
use windows::{
    Win32::{
        Foundation::SIZE,
        Graphics::Gdi::*,
        System::{Com::*, Registry::*},
        UI::{Shell::*, WindowsAndMessaging::SW_SHOWNORMAL},
    },
    core::{HSTRING, PCWSTR, w},
};

#[derive(Clone, PartialEq, Debug)]
pub struct Clip { pub path: PathBuf, pub game: String, pub title: String, pub day: String, pub time: String, pub bytes: u64 }

/// Splits `2027-01-31 21-05-09 2 kills` into day, time and title.
fn parse_name(stem: &str) -> Option<(String, String, String)> {
    let (stamp, title) = (stem.get(..19)?, stem.get(19..)?.trim());
    let b = stamp.as_bytes();
    let shape = b.iter().enumerate().all(|(i, c)| match i { 4 | 7 | 13 | 16 => *c == b'-', 10 => *c == b' ', _ => c.is_ascii_digit() });
    shape.then(|| (stamp[..10].into(), stamp[11..16].replace('-', ":"), if title.is_empty() { "Clip".into() } else { title.into() }))
}

/// Every clip, newest first.
pub fn scan(dir: &Path) -> Vec<Clip> {
    let mut clips = Vec::new();
    for g in fs::read_dir(dir).into_iter().flatten().flatten().filter(|g| g.path().is_dir()) {
        for f in fs::read_dir(g.path()).into_iter().flatten().flatten() {
            let path = f.path();
            let name = f.file_name().to_string_lossy().into_owned();
            if name.starts_with(PARTIAL) || !name.to_lowercase().ends_with(".mp4") { continue }
            let Some((day, time, title)) = parse_name(&name[..name.len() - 4]) else { continue };
            let bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
            clips.push(Clip { path, game: g.file_name().to_string_lossy().into(), title, day, time, bytes });
        }
    }
    clips.sort_by(|a, b| b.path.file_name().cmp(&a.path.file_name()));
    clips
}

/// Opens a file or folder the way double-clicking it would.
pub fn open(path: &Path) {
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL) };
}

pub fn show_in_folder(path: &Path) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
}

/// Moves a clip to the Recycle Bin.
pub fn recycle(path: &Path) -> bool {
    let mut from: Vec<u16> = HSTRING::from(path).to_vec();
    from.extend([0, 0]); // the list of files ends with an extra zero
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE, pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_WANTNUKEWARNING.0) as u16, ..Default::default()
    };
    unsafe { SHFileOperationW(&mut op) == 0 }
}

/// The picture Explorer shows for a video. Returns width, height and RGBA. Needs COM on this thread.
pub fn thumbnail(path: &Path) -> Result<(usize, usize, Vec<u8>)> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None::<&IBindCtx>)?;
        let bmp = item.GetImage(SIZE { cx: 960, cy: 600 }, SIIGBF_THUMBNAILONLY)?;
        let mut info = BITMAP::default();
        GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as _));
        let (w, h) = (info.bmWidth, info.bmHeight.abs());
        let mut px = vec![0u8; (w * h * 4) as usize];
        let mut bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default()
        }, ..Default::default() };
        let dc = GetDC(None);
        let lines = GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        let _ = DeleteObject(bmp.into());
        if lines == 0 { return Err("no thumbnail".into()) }
        for p in px.chunks_exact_mut(4) { p.swap(0, 2); p[3] = 255 }
        Ok((w as usize, h as usize, px))
    }
}

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

pub fn starts_with_windows() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, w!("Clutch"), RRF_RT_REG_SZ, None, None, None).is_ok() }
}

pub fn set_start_with_windows(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let mut cmd: Vec<u16> = format!("\"{}\" --tray", exe.display()).encode_utf16().collect();
            cmd.push(0);
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("Clutch"), REG_SZ.0, Some(cmd.as_ptr() as _), cmd.len() as u32 * 2);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Clutch"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "puts a small file in the real Recycle Bin"]
    fn recycle_removes_file() {
        let p = std::env::temp_dir().join("clutch recycle test.txt");
        fs::write(&p, "test").unwrap();
        assert!(recycle(&p) && !p.exists());
    }
    #[test]
    fn clip_names() {
        let (d, t, n) = parse_name("2027-01-31 21-05-09 2 kills").unwrap();
        assert_eq!((d.as_str(), t.as_str(), n.as_str()), ("2027-01-31", "21:05", "2 kills"));
        assert!(parse_name("holiday video from last year").is_none());
        assert!(parse_name("é").is_none());
    }
}
