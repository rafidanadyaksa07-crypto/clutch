//! Desktop sound (and optionally the microphone), compressed to AAC on the same clock as the video.
use crate::{
    encoder::{make_sample, sample_bytes},
    ring::Packet,
    util::{Result, SEC, now},
};
use std::{
    collections::VecDeque,
    mem::ManuallyDrop,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use windows::Win32::{
    Media::{Audio::*, MediaFoundation::*},
    System::Com::*,
};

pub const RATE: i64 = 48_000;
const CH: usize = 2;
/// AAC payload per second: 192 kbit/s.
pub const BYTES_PER_SEC: u32 = 24_000;

/// One WASAPI capture stream, converted by Windows to 48 kHz 16-bit stereo.
struct Input { client: IAudioClient, cap: IAudioCaptureClient }

impl Input {
    fn open(mic: bool) -> Result<Input> {
        unsafe {
            let devs: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = devs.GetDefaultAudioEndpoint(if mic { eCapture } else { eRender }, eConsole)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let align = (CH * 2) as u16;
            let fmt = WAVEFORMATEX {
                wFormatTag: 1, nChannels: CH as u16, nSamplesPerSec: RATE as u32,
                nAvgBytesPerSec: RATE as u32 * align as u32, nBlockAlign: align, wBitsPerSample: 16, cbSize: 0,
            };
            let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if !mic { flags |= AUDCLNT_STREAMFLAGS_LOOPBACK }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, SEC / 2, 0, &fmt, None)?;
            let cap = client.GetService()?;
            client.Start()?;
            Ok(Input { client, cap })
        }
    }

    /// Hands every waiting block to `f` with its capture time.
    fn read(&self, mut f: impl FnMut(&[i16], i64)) -> Result<()> {
        unsafe {
            while self.cap.GetNextPacketSize()? > 0 {
                let (mut ptr, mut frames, mut flags, mut time) = (std::ptr::null_mut(), 0, 0, 0u64);
                self.cap.GetBuffer(&mut ptr, &mut frames, &mut flags, None, Some(&mut time))?;
                let n = frames as usize * CH;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || ptr.is_null() {
                    f(&vec![0; n], time as i64);
                } else {
                    f(std::slice::from_raw_parts(ptr as *const i16, n), time as i64);
                }
                self.cap.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Drop for Input {
    fn drop(&mut self) { unsafe { let _ = self.client.Stop(); } }
}

pub fn aac_type() -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CH as u32)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, BYTES_PER_SEC)?;
        Ok(t)
    }
}

struct Aac { mft: IMFTransform }

impl Aac {
    /// Returns the encoder and the codec setup bytes an MP4 file needs.
    fn new() -> Result<(Aac, Vec<u8>)> {
        unsafe {
            let info = |g| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: g };
            let (mut list, mut count) = (std::ptr::null_mut(), 0);
            MFTEnumEx(MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&info(MFAudioFormat_PCM)), Some(&info(MFAudioFormat_AAC)), &mut list, &mut count)?;
            let mut mft: Option<IMFTransform> = None;
            for i in 0..count as usize {
                if let Some(a) = std::ptr::read(list.add(i)) && mft.is_none() { mft = a.ActivateObject().ok() }
            }
            if !list.is_null() { CoTaskMemFree(Some(list as _)) }
            let mft = mft.ok_or("Windows has no AAC encoder")?;

            let pcm = MFCreateMediaType()?;
            pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            pcm.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CH as u32)?;
            pcm.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
            pcm.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            pcm.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE as u32 * 4)?;
            mft.SetInputType(0, &pcm, 0)?;
            mft.SetOutputType(0, &aac_type()?, 0)?;
            let cur = mft.GetOutputCurrentType(0)?;
            let mut setup = vec![0; cur.GetBlobSize(&MF_MT_USER_DATA)? as usize];
            cur.GetBlob(&MF_MT_USER_DATA, &mut setup, None)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            Ok((Aac { mft }, setup))
        }
    }

    fn encode(&self, pcm: &[i16], pts: i64, mut out: impl FnMut(Packet)) -> Result<()> {
        unsafe {
            let bytes = std::slice::from_raw_parts(pcm.as_ptr() as *const u8, pcm.len() * 2);
            let dur = (pcm.len() / CH) as i64 * SEC / RATE;
            self.mft.ProcessInput(0, &make_sample(bytes, pts, dur)?, 0)?;
            loop {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(8192)?)?;
                let mut buf = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(Some(sample)), ..Default::default() }];
                let mut status = 0;
                let r = self.mft.ProcessOutput(0, &mut buf, &mut status);
                let sample = ManuallyDrop::take(&mut buf[0].pSample);
                drop(ManuallyDrop::take(&mut buf[0].pEvents));
                match r {
                    Ok(()) => if let Some(s) = sample {
                        out(Packet { pts: s.GetSampleTime()?, key: true, data: sample_bytes(&s)?.into() });
                    },
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
}

/// Lines captured blocks up with the clock. Loopback capture delivers nothing at all while the PC
/// is silent, so without this the sound would slide ahead of the picture.
struct Timeline { start: i64, frames: i64 }

/// Clock differences below this (50 ms) are jitter, not a gap.
const SLACK: i64 = RATE / 20;

impl Timeline {
    /// Silence to insert before, and frames to skip of, a block captured at `time`.
    fn place(&self, time: i64, len: i64) -> (i64, i64) {
        let at = (time - self.start) * RATE / SEC;
        if at > self.frames + SLACK { (at - self.frames, 0) }
        else if at < self.frames - SLACK { (0, (self.frames - at).min(len)) }
        else { (0, 0) }
    }
}

/// Captures until `stop` is set. Reopens the device when headphones are plugged in or changed.
pub fn run(mic: bool, stop: &AtomicBool, ready: impl Fn(Vec<u8>), sink: impl Fn(Packet)) -> Result<()> {
    let (aac, setup) = Aac::new()?;
    ready(setup);
    let mut tl = Timeline { start: now(), frames: 0 };
    let (mut desktop, mut voice) = (None, None);
    let mut retry_at = 0;
    let mut pcm: Vec<i16> = Vec::new();
    let mut mic_buf: VecDeque<i16> = VecDeque::new();

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(40));
        if now() > retry_at {
            retry_at = now() + 2 * SEC;
            if desktop.is_none() { desktop = Input::open(false).ok() }
            if mic && voice.is_none() { voice = Input::open(true).ok() }
        }
        pcm.clear();
        let mut frames = tl.frames;
        if let Some(d) = &desktop {
            let r = d.read(|block, time| {
                let (gap, skip) = Timeline { start: tl.start, frames }.place(time, (block.len() / CH) as i64);
                pcm.resize(pcm.len() + gap as usize * CH, 0);
                pcm.extend_from_slice(&block[skip as usize * CH..]);
                frames = tl.frames + (pcm.len() / CH) as i64;
            });
            if r.is_err() { desktop = None }
        }
        // Nothing is playing: fill with silence, staying a little behind real time.
        let due = (now() - tl.start - SEC / 4) * RATE / SEC;
        if due > frames { pcm.resize(pcm.len() + (due - frames) as usize * CH, 0) }

        if let Some(v) = &voice && v.read(|b, _| mic_buf.extend(b)).is_err() { voice = None }
        let extra = mic_buf.len().saturating_sub(pcm.len() + RATE as usize * CH / 5) & !1;
        mic_buf.drain(..extra);
        for s in pcm.iter_mut() {
            let Some(m) = mic_buf.pop_front() else { break };
            *s = s.saturating_add(m);
        }
        for block in pcm.chunks(RATE as usize * CH / 10) {
            aac.encode(block, tl.start + tl.frames * SEC / RATE, &sink)?;
            tl.frames += (block.len() / CH) as i64;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeline_fills_gaps_and_drops_overlap() {
        let t = Timeline { start: 0, frames: RATE };
        assert_eq!(t.place(SEC, 480), (0, 0));
        assert_eq!(t.place(SEC + SEC / 100, 480), (0, 0)); // jitter
        assert_eq!(t.place(2 * SEC, 480), (RATE, 0));
        assert_eq!(t.place(SEC / 2, 480), (0, 480));
    }
}
