//! Hardware video encoding (Intel Quick Sync, NVIDIA NVENC or AMD AMF) through Media Foundation.
use crate::{
    capture::{Capture, POOL},
    config::{Codec, Config},
    ring::Packet,
    util::{Result, SEC},
};
use std::mem::ManuallyDrop;
use windows::{
    Win32::{
        Graphics::Direct3D11::ID3D11Texture2D,
        Media::MediaFoundation::*,
        System::{Com::CoTaskMemFree, Variant::VARIANT},
    },
    core::{GUID, Interface, PWSTR},
};

pub struct Encoder {
    pub name: String,
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    _manager: IMFDXGIDeviceManager,
    in_id: u32,
    out_id: u32,
    /// Frames the encoder has asked for and not received yet.
    wanted: u32,
    in_flight: usize,
    frame_dur: i64,
}

pub fn subtype(codec: Codec) -> GUID {
    match codec { Codec::H264 => MFVideoFormat_H264, Codec::Hevc => MFVideoFormat_HEVC }
}

fn pair(a: u32, b: u32) -> u64 { (a as u64) << 32 | b as u64 }

/// Fills in the picture format shared by encoder and MP4 writer.
pub fn video_type(sub: GUID, w: u32, h: u32, fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

/// Finds a hardware encoder on the same GPU that captures, so frames never cross the PCIe bus.
fn find(cap: &Capture, sub: GUID) -> Result<(IMFTransform, String)> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.unwrap();
        let luid = cap.adapter.GetDesc()?.AdapterLuid;
        attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, std::slice::from_raw_parts(&luid as *const _ as *const u8, size_of_val(&luid)))?;
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: sub };
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input), Some(&output), &attrs, &mut list, &mut count,
        )?;
        let mut found = Err("this GPU has no hardware encoder for the chosen format".into());
        for i in 0..count as usize {
            let Some(act) = std::ptr::read(list.add(i)) else { continue };
            if found.is_ok() { continue }
            let (mut name, mut len) = (PWSTR::null(), 0);
            let label = if act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len).is_ok() {
                let s = name.to_string().unwrap_or_default();
                CoTaskMemFree(Some(name.0 as _));
                s.replace(['\u{ae}', '\u{2122}'], "").replace(" Encoder MFT", "")
            } else { "Hardware encoder".into() };
            if let Ok(mft) = act.ActivateObject::<IMFTransform>() { found = Ok((mft, label)) }
        }
        if !list.is_null() { CoTaskMemFree(Some(list as _)) }
        found
    }
}

impl Encoder {
    pub fn new(cap: &Capture, cfg: &Config) -> Result<Encoder> {
        unsafe {
            let sub = subtype(cfg.codec);
            let (mft, name) = find(cap, sub)?;
            let attrs = mft.GetAttributes()?;
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.unwrap();
            manager.ResetDevice(&cap.device, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let (mut in_id, mut out_id) = ([0], [0]);
            if mft.GetStreamIDs(&mut in_id, &mut out_id).is_err() { (in_id, out_id) = ([0], [0]) }

            let bitrate = cfg.bitrate(cap.width, cap.height);
            if let Ok(api) = mft.cast::<ICodecAPI>() {
                // Encoders support different subsets, so an unsupported option is not an error.
                let set = |id: &GUID, v: VARIANT| { let _ = api.SetValue(id, &v); };
                set(&CODECAPI_AVEncCommonRateControlMode, (eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32).into());
                set(&CODECAPI_AVEncCommonMeanBitRate, bitrate.into());
                set(&CODECAPI_AVEncCommonMaxBitRate, (bitrate / 2 * 3).into());
                set(&CODECAPI_AVEncMPVGOPSize, (cfg.fps * 2).into());
                set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());
                set(&CODECAPI_AVLowLatencyMode, true.into());
            }
            let out = video_type(sub, cap.width, cap.height, cfg.fps)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            if cfg.codec == Codec::H264 {
                out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            }
            mft.SetOutputType(out_id[0], &out, 0)?;
            mft.SetInputType(in_id[0], &video_type(MFVideoFormat_NV12, cap.width, cap.height, cfg.fps)?, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Encoder {
                name, events: mft.cast()?, mft, _manager: manager, in_id: in_id[0], out_id: out_id[0],
                wanted: 0, in_flight: 0, frame_dur: SEC / cfg.fps as i64,
            })
        }
    }

    pub fn ready(&self) -> bool { self.wanted > 0 && self.in_flight < POOL - 1 }

    pub fn submit(&mut self, tex: &ID3D11Texture2D, pts: i64) -> Result<()> {
        unsafe {
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
            buf.SetCurrentLength(buf.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(self.frame_dur)?;
            self.mft.ProcessInput(self.in_id, &sample, 0)?;
        }
        self.wanted -= 1;
        self.in_flight += 1;
        Ok(())
    }

    /// Collects finished packets. Called once per frame, so no extra thread is needed.
    pub fn poll(&mut self, mut sink: impl FnMut(Packet)) -> Result<()> {
        unsafe {
            loop {
                let ev = match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(ev) => ev,
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                    Err(e) => return Err(e.into()),
                };
                ev.GetStatus()?.ok()?;
                let kind = MF_EVENT_TYPE(ev.GetType()? as i32);
                if kind == METransformNeedInput {
                    self.wanted += 1;
                } else if kind == METransformHaveOutput && let Some(p) = self.output()? {
                    self.in_flight = self.in_flight.saturating_sub(1);
                    sink(p);
                }
            }
        }
    }

    unsafe fn output(&mut self) -> Result<Option<Packet>> {
        unsafe {
            let mut out = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: self.out_id, ..Default::default() }];
            let mut status = 0;
            let r = self.mft.ProcessOutput(0, &mut out, &mut status);
            let sample = ManuallyDrop::take(&mut out[0].pSample);
            drop(ManuallyDrop::take(&mut out[0].pEvents));
            if let Err(e) = r {
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    let t = self.mft.GetOutputAvailableType(self.out_id, 0)?;
                    self.mft.SetOutputType(self.out_id, &t, 0)?;
                    return Ok(None);
                }
                return Err(e.into());
            }
            let Some(sample) = sample else { return Ok(None) };
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            Ok(Some(Packet { pts: sample.GetSampleTime()?, key, data: sample_bytes(&sample)?.into() }))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.mft.cast::<IMFShutdown>() { let _ = s.Shutdown(); }
        }
    }
}

pub fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        let (mut ptr, mut len) = (std::ptr::null_mut(), 0);
        buf.Lock(&mut ptr, None, Some(&mut len))?;
        let v = std::slice::from_raw_parts(ptr, len as usize).to_vec();
        buf.Unlock()?;
        Ok(v)
    }
}

pub fn make_sample(data: &[u8], pts: i64, dur: i64) -> Result<IMFSample> {
    unsafe {
        let buf = MFCreateMemoryBuffer(data.len() as u32)?;
        let mut ptr = std::ptr::null_mut();
        buf.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        buf.Unlock()?;
        buf.SetCurrentLength(data.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&buf)?;
        s.SetSampleTime(pts)?;
        s.SetSampleDuration(dur)?;
        Ok(s)
    }
}

/// The parameter sets (SPS, PPS and VPS) at the start of a key frame, which MP4 stores separately.
pub fn sequence_header(annex_b: &[u8], codec: Codec) -> Vec<u8> {
    let mut i = 0;
    while i + 3 < annex_b.len() {
        if annex_b[i..i + 3] == [0, 0, 1] {
            let b = annex_b[i + 3];
            let is_slice = match codec {
                Codec::H264 => matches!(b & 0x1f, 1..=5),
                Codec::Hevc => (b >> 1 & 0x3f) < 32,
            };
            if is_slice {
                // A start code may have a fourth, leading zero that belongs to the slice.
                let end = if i > 0 && annex_b[i - 1] == 0 { i - 1 } else { i };
                return annex_b[..end].to_vec();
            }
            i += 3;
        } else { i += 1 }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn header_stops_at_first_slice() {
        let s = [0, 0, 0, 1, 0x67, 9, 9, 0, 0, 0, 1, 0x68, 7, 0, 0, 0, 1, 0x65, 1, 2];
        assert_eq!(sequence_header(&s, Codec::H264), &s[..13]);
        let h = [0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1, 0, 0, 1, 0x26, 1];
        assert_eq!(sequence_header(&h, Codec::Hevc), &h[..11]);
        assert!(sequence_header(&[0, 0, 1, 0x67, 1], Codec::H264).is_empty());
    }
}
