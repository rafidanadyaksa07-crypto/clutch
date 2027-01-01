//! Decodes a clip and reports length, frame timing and how well the flash and blip of `fakegame`
//! line up. Usage: inspect clip.mp4 [seconds picture.bmp]
use windows::{Win32::{Media::MediaFoundation::*, System::Com::*}, core::{GUID, HSTRING, Result}};

const SEC: f64 = 1e7;

unsafe fn read(r: &IMFSourceReader, stream: u32, mut f: impl FnMut(f64, &[u8])) -> Result<()> {
    unsafe {
        loop {
            let (mut flags, mut time, mut s) = (0, 0, None);
            r.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut s))?;
            if let Some(s) = s {
                let b = s.ConvertToContiguousBuffer()?;
                let (mut p, mut n) = (std::ptr::null_mut(), 0);
                b.Lock(&mut p, None, Some(&mut n))?;
                f(time as f64 / SEC, std::slice::from_raw_parts(p, n as usize));
                b.Unlock()?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 { return Ok(()) }
        }
    }
}

fn open(path: &str, stream: u32, major: GUID, sub: GUID) -> Result<IMFSourceReader> {
    unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 1)?;
        a.as_ref().unwrap().SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let r = MFCreateSourceReaderFromURL(&HSTRING::from(path), a.as_ref())?;
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
        t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        r.SetStreamSelection(stream, true)?;
        r.SetCurrentMediaType(stream, None, &t)?;
        Ok(r)
    }
}

fn main() -> Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let shot = a.get(2).and_then(|s| s.parse::<f64>().ok());
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, 0)?;
        let vs = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let r = open(&a[1], vs, MFMediaType_Video, MFVideoFormat_RGB32)?;
        let size = r.GetCurrentMediaType(vs)?.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as usize, size as u32 as usize);
        let (mut times, mut flashes, mut was) = (vec![], vec![], false);
        let mut saved = false;
        read(&r, vs, |t, px| {
            // Decoders pad rows and lines; the real layout is only known once decoding has begun.
            let coded = r.GetCurrentMediaType(vs).and_then(|t| t.GetUINT64(&MF_MT_FRAME_SIZE)).unwrap();
            let (cw, ch) = ((coded >> 32) as usize, coded as u32 as usize);
            let row = px.len() / ch / 4;
            if times.is_empty() { println!("shown {w}x{h}, coded {cw}x{ch}, row {row}"); }
            times.push(t);
            // Average of a column of points on the left, where the flash is drawn.
            let lit = (1..10).filter(|i| px[(h * i / 10 * row + w / 10) * 4 + 1] > 225).count() >= 8;
            if lit && !was { flashes.push(t) }
            was = lit;
            if !saved && shot.is_some_and(|s| t >= s) {
                saved = true;
                let mut b = Vec::with_capacity(px.len() + 54);
                b.extend(b"BM"); b.extend(((w * h * 4) as u32 + 54).to_le_bytes()); b.extend([0; 4]);
                for v in [54u32, 40, w as u32] { b.extend(v.to_le_bytes()) }
                b.extend((-(h as i32)).to_le_bytes()); b.extend([1, 0, 32, 0]); b.extend([0; 24]);
                for y in 0..h { b.extend(&px[y * row * 4..][..w * 4]) }
                std::fs::write(&a[3], b).unwrap();
            }
        })?;
        let mut gaps: Vec<f64> = times.windows(2).map(|p| (p[1] - p[0]) * 1000.0).collect();
        gaps.sort_by(f64::total_cmp);
        let len = times.last().unwrap_or(&0.0) - times.first().unwrap_or(&0.0);
        println!("video {w}x{h}, {} frames, {len:.2} s, {:.1} fps", times.len(), (times.len() - 1) as f64 / len);
        println!("frame gap ms: median {:.1}, 99% {:.1}, max {:.1}", gaps[gaps.len() / 2], gaps[gaps.len() * 99 / 100], gaps[gaps.len() - 1]);

        let as_ = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        let Ok(r) = open(&a[1], as_, MFMediaType_Audio, MFAudioFormat_PCM) else { println!("no audio"); return Ok(()) };
        let rate = r.GetCurrentMediaType(as_)?.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)? as f64;
        let (mut blips, mut quiet, mut end, mut peak) = (vec![], 0.0f64, 0.0, 0);
        read(&r, as_, |t, b| {
            for (i, s) in b.chunks_exact(4).enumerate() {
                let (t, v) = (t + i as f64 / rate, i16::from_le_bytes([s[0], s[1]]).unsigned_abs());
                peak = peak.max(v);
                if v > 150 { if t - quiet > 0.5 { blips.push(t) } quiet = t }
                end = t;
            }
        })?;
        println!("audio {rate} Hz, {end:.2} s, peak {peak}");
        let f = |v: &[f64]| v.iter().map(|t| format!("{t:.3}")).collect::<Vec<_>>().join(" ");
        println!("flashes {}\nblips   {}", f(&flashes), f(&blips));
    }
    Ok(())
}
