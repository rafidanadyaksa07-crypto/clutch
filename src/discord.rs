//! Sends a clip to a Discord channel through a webhook: a link the user creates in the channel's
//! settings. Whoever has that link can post there, so it is never written to the log.
use crate::{library::Clip, util::{self, Result, SEC}};
use std::{fs, path::{Path, PathBuf}};
use windows::{
    Foundation::Uri,
    Media::{MediaProperties::{MediaEncodingProfile, VideoEncodingQuality}, Transcoding::MediaTranscoder},
    Security::Cryptography::CryptographicBuffer,
    Storage::{CreationCollisionOption, StorageFile, StorageFolder},
    Web::Http::{HttpBufferContent, HttpClient, HttpMultipartFormDataContent, HttpStringContent},
    core::HSTRING,
};

/// Discord takes 10 MB from everyone; a little is left for the rest of the message.
const LIMIT: u64 = 9_900_000;

/// Whether `s` looks like a webhook link, so that clips never go anywhere but Discord.
pub fn is_webhook(s: &str) -> bool {
    let Some(rest) = s.trim().strip_prefix("https://") else { return false };
    let Some((host, path)) = rest.split_once('/') else { return false };
    let known = ["discord.com", "canary.discord.com", "ptb.discord.com", "discordapp.com"].contains(&host);
    let Some((id, token)) = path.strip_prefix("api/webhooks/").and_then(|p| p.split_once('/')) else { return false };
    known && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
        && token.len() > 20 && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Sends a clip, as a smaller copy if it is too big. Takes a while, so call it on its own thread.
pub fn send(webhook: &str, clip: &Clip) -> Result<()> {
    if !is_webhook(webhook) { return Err("Add your Discord webhook link in Settings first.".into()) }
    post(webhook.trim(), clip)
}

fn post(url: &str, clip: &Clip) -> Result<()> {
    let small = if fs::metadata(&clip.path)?.len() > LIMIT { Some(Temp(shrink(&clip.path)?)) } else { None };
    let data = fs::read(small.as_ref().map_or(&clip.path, |t| &t.0))?;
    upload(url, &format!("**{}** in {}", clip.title, clip.game), &data)
}

/// A file that is deleted when it is no longer needed.
struct Temp(PathBuf);
impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_file(&self.0); } }

fn upload(url: &str, text: &str, data: &[u8]) -> Result<()> {
    let send = || -> windows::core::Result<u32> {
        let form = HttpMultipartFormDataContent::new()?;
        // A name can hold anything, so nobody gets notified by one that looks like a mention.
        let message = serde_json::json!({"content": text, "allowed_mentions": {"parse": []}}).to_string();
        form.AddWithName(&HttpStringContent::CreateFromString(&HSTRING::from(message))?, &HSTRING::from("payload_json"))?;
        let file = HttpBufferContent::CreateFromBuffer(&CryptographicBuffer::CreateFromByteArray(data)?)?;
        form.AddWithNameAndFileName(&file, &HSTRING::from("files[0]"), &HSTRING::from("clip.mp4"))?;
        Ok(HttpClient::new()?.PostAsync(&Uri::CreateUri(&HSTRING::from(url))?, &form)?.join()?.StatusCode()?.0 as u32)
    };
    match send() {
        Ok(200..=299) => Ok(()),
        Ok(401 | 403 | 404) => Err("Discord does not know this webhook. Create a new one and paste its link in Settings.".into()),
        Ok(413) => Err("Discord says the clip is too big.".into()),
        Ok(429) => Err("Discord asks to slow down. Try again in a minute.".into()),
        Ok(code) => Err(format!("Discord did not accept the clip (error {code}).").into()),
        Err(e) => {
            util::log(&format!("sending to Discord failed: {}", e.code()));
            Err("Discord could not be reached. Check your internet connection.".into())
        }
    }
}

/// Picture height, frames per second and video bitrate that fit `secs` into `bytes`.
fn fit(secs: f64, bytes: f64) -> (u32, u32, u32) {
    let rate = (bytes * 8.0 / secs.max(1.0) * 0.93 - AUDIO as f64).max(150_000.0);
    let (h, fps) = if rate >= 3e6 { (720, 60) } else if rate >= 1.2e6 { (720, 30) } else { (480, 30) };
    (h, fps, rate.min(12e6) as u32)
}
const AUDIO: u32 = 96_000;

/// Makes a copy small enough for Discord with the converter built into Windows.
fn shrink(path: &Path) -> Result<PathBuf> {
    let failed = |what: &str| -> Box<dyn std::error::Error + Send + Sync> {
        util::log(&format!("making a smaller copy failed: {what}"));
        "Windows could not make a smaller copy of this clip.".into()
    };
    let dir = std::env::temp_dir();
    let name = format!("clutch-discord-{}.mp4", std::process::id());
    let out = Temp(dir.join(&name));
    let convert = |bytes: f64| -> windows::core::Result<std::result::Result<(), i32>> {
        let source = StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.join()?;
        let info = source.Properties()?.GetVideoPropertiesAsync()?.join()?;
        let (w, h) = (info.Width()?.max(2), info.Height()?.max(2));
        let (max_h, fps, rate) = fit(info.Duration()?.ticks() as f64 / SEC as f64, bytes);
        let out_h = h.min(max_h) & !1;
        let profile = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD720p)?;
        let video = profile.Video()?;
        video.SetWidth((w * out_h / h) & !1)?;
        video.SetHeight(out_h)?;
        video.SetBitrate(rate)?;
        video.FrameRate()?.SetNumerator(fps)?;
        video.FrameRate()?.SetDenominator(1)?;
        profile.Audio()?.SetBitrate(AUDIO)?;
        let target = StorageFolder::GetFolderFromPathAsync(&HSTRING::from(dir.as_path()))?.join()?
            .CreateFileAsync(&HSTRING::from(&name), CreationCollisionOption::ReplaceExisting)?.join()?;
        let job = MediaTranscoder::new()?.PrepareFileTranscodeAsync(&source, &target, &profile)?.join()?;
        if !job.CanTranscode()? { return Ok(Err(job.FailureReason()?.0)) }
        job.TranscodeAsync()?.join()?;
        Ok(Ok(()))
    };
    // Encoders do not hit a size exactly.
    for share in [0.95, 0.75, 0.5] {
        convert(LIMIT as f64 * share).map_err(|e| failed(&e.to_string()))?.map_err(|reason| failed(&format!("reason {reason}")))?;
        if (1..=LIMIT).contains(&fs::metadata(&out.0)?.len()) {
            let path = out.0.clone();
            std::mem::forget(out); // the caller deletes it
            return Ok(path);
        }
    }
    Err("This clip is too long to fit into Discord's 10 MB.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_discord_links_count() {
        let token = "aB3_-".repeat(13);
        for host in ["discord.com", "discordapp.com", "ptb.discord.com"] { assert!(is_webhook(&format!(" https://{host}/api/webhooks/123/{token} "))) }
        for bad in ["", "https://discord.com/channels/1/2", "https://discord.com/api/webhooks/123/short"] { assert!(!is_webhook(bad), "{bad}") }
        for bad in ["http://discord.com", "https://discord.com.evil.net", "https://evil.net", "https://x@discord.com"] { assert!(!is_webhook(&format!("{bad}/api/webhooks/123/{token}")), "{bad}") }
        assert!(!is_webhook(&format!("https://discord.com/api/webhooks/123/{token}?x=@y")));
    }

    #[test]
    fn quality_follows_length() {
        assert_eq!((fit(17.0, 9.4e6).0, fit(17.0, 9.4e6).1), (720, 60));
        assert_eq!((fit(40.0, 9.4e6).0, fit(40.0, 9.4e6).1), (720, 30));
        assert_eq!(fit(120.0, 9.4e6).0, 480);
        let (_, _, rate) = fit(60.0, 9.4e6);
        assert!((rate + AUDIO) as f64 * 60.0 / 8.0 < 9.4e6);
    }

    /// Sends a real clip, named by CLUTCH_TEST_CLIP, to a stand-in for Discord on this PC.
    #[test]
    #[ignore = "needs a clip"]
    fn shrinks_and_sends() {
        use std::{io::{BufRead, BufReader, Read, Write}, net::TcpListener};
        let path = PathBuf::from(std::env::var("CLUTCH_TEST_CLIP").unwrap());
        let before = fs::metadata(&path).unwrap().len();
        assert!(before > LIMIT, "the test clip should be too big to send as it is");
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/hook", server.local_addr().unwrap());
        let got = std::thread::spawn(move || {
            let mut replies = [204, 404].into_iter();
            let mut bodies = vec![];
            for s in server.incoming().take(2) {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut len = 0;
                loop {
                    let mut l = String::new();
                    r.read_line(&mut l).unwrap();
                    if l.trim().is_empty() { break }
                    if let Some(v) = l.to_lowercase().strip_prefix("content-length:") { len = v.trim().parse().unwrap() }
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                write!(s, "HTTP/1.1 {} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", replies.next().unwrap()).unwrap();
                bodies.push(body);
            }
            bodies
        });
        let clip = Clip { path: path.clone(), game: "Siege".into(), title: "2 kills".into(), day: String::new(), time: String::new(), bytes: before };
        let begun = std::time::Instant::now();
        post(&url, &clip).unwrap();
        println!("made smaller and sent in {:?}", begun.elapsed());
        assert!(upload(&url, "x", b"x").unwrap_err().to_string().contains("webhook"));
        let body = &got.join().unwrap()[0];
        println!("{before} bytes became {}", body.len());
        let has = |t: &[u8]| body.windows(t.len()).any(|w| w == t);
        assert!(body.len() > 1_000_000 && body.len() < 10_000_000);
        assert!(has(b"ftyp") && has(b"payload_json") && has(b"**2 kills** in Siege") && has(b"clip.mp4"));
        assert_eq!(fs::metadata(&path).unwrap().len(), before);
        assert!(!std::env::temp_dir().join(format!("clutch-discord-{}.mp4", std::process::id())).exists());
    }
}
