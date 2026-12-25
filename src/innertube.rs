//! Direct InnerTube `/player` call using the visionOS client.
//!
//! As of Oct 2026 this client returns plain (unciphered) stream URLs that need neither
//! signature deobfuscation nor a PO token, and googlevideo serves every byte range for
//! them; the web clients' streams need a PO token or get cut off after 1 MiB, so this
//! is the path for everyone except signed-in Premium accounts (see `webmusic.rs`).
//! Mirrors yt-dlp's `visionos` client definition; update together if YouTube changes it.

use serde_json::{Value, json};

/// An empty answer from the host `/player` calls go to: opens a connection ahead of one.
pub const WARM_URL: &str = "https://www.youtube.com/generate_204";

pub const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const ANDROID_VR_VERSION: &str = "1.73.21";
pub const ANDROID_VR_UA: &str = "com.google.android.apps.youtube.vr.pico/1.73.21 (Linux; U; Android 10; A8110 Build/QKQ1) gzip";

pub struct Stream {
    pub itag: u64,
    pub url: String,
    pub size: u64,
    pub duration_ms: u64,
    /// dB above YouTube's -14 LUFS loudness target (positive = louder).
    pub loudness_db: Option<f32>,
    /// Opus in WebM; otherwise AAC in MP4.
    pub opus: bool,
}

/// A player response that didn't yield a playable stream.
#[derive(Debug)]
pub enum ResolutionError {
    Unplayable {
        client: &'static str,
        status: String,
        reason: String,
    },
    NoAudio {
        client: &'static str,
    },
}

impl ResolutionError {
    /// True for YouTube's "confirm you're not a bot" challenge, which a different
    /// client or a fresh visitor ID can often get past without an account.
    pub fn is_bot_check(&self) -> bool {
        matches!(
            self,
            Self::Unplayable { status, reason, .. }
                if status == "LOGIN_REQUIRED" && reason.to_ascii_lowercase().contains("not a bot")
        )
    }

    /// A privacy-safe category for compatibility reports and diagnostics.
    pub fn category(&self) -> &'static str {
        match self {
            Self::NoAudio { .. } => "no matching audio stream",
            Self::Unplayable { .. } if self.is_bot_check() => "bot check required",
            Self::Unplayable { status, .. } if status == "LOGIN_REQUIRED" => "sign in required",
            Self::Unplayable { status, .. } if status == "UNPLAYABLE" => "unplayable",
            Self::Unplayable { .. } => "player refused playback",
        }
    }
}

impl std::fmt::Display for ResolutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unplayable { status, reason, .. } => write!(f, "{status}: {reason}"),
            Self::NoAudio { client } => write!(f, "no audio stream in {client} player response"),
        }
    }
}

impl std::error::Error for ResolutionError {}

fn audio_itags(opus: bool) -> &'static [u64] {
    if opus { &[251, 140, 139] } else { &[140, 139] }
}

pub fn now_unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// True when a googlevideo stream URL's `expire` timestamp is already past or within 60 seconds.
pub fn is_url_expired_at(raw_url: &str, now_secs: u64) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return false;
    };
    parsed
        .query_pairs()
        .find_map(|(k, v)| (k == "expire").then(|| v.parse::<u64>().ok()).flatten())
        .is_some_and(|exp| exp <= now_secs.saturating_add(60))
}

pub fn is_url_expired(raw_url: &str) -> bool {
    is_url_expired_at(raw_url, now_unix_secs())
}

/// A format's loudness relative to YouTube's target, falling back to the track-level
/// figure in `playerConfig.audioConfig`.
pub fn loudness(resp: &Value, format: &Value) -> Option<f32> {
    format["loudnessDb"].as_f64().map(|v| v as f32).or_else(|| {
        let a = &resp["playerConfig"]["audioConfig"];
        let track = a["trackAbsoluteLoudnessLkfs"].as_f64().or_else(|| a["perceptualLoudnessDb"].as_f64())?;
        Some((track - a["loudnessTargetLkfs"].as_f64().unwrap_or(-14.0)) as f32)
    })
}

/// The Android VR client's queue for an album's playlist (`OLAK5uy_…`). Unlike the web
/// clients, which list a track's music video when it has one, it lists the album's songs.
/// Needs no sign-in or PO token. Mirrors Morphe's "Play albums songs" patch
fn player_timeout_for(proxied: bool) -> std::time::Duration {
    std::time::Duration::from_secs(if proxied { 30 } else { 20 })
}

fn player_timeout() -> std::time::Duration {
    player_timeout_for(crate::proxy::active().resolve().is_some())
}

fn android_vr_client(visitor_data: Option<&str>) -> Value {
    let mut client = json!({
        "clientName": "ANDROID_VR",
        "clientVersion": ANDROID_VR_VERSION,
        "deviceMake": "Pico",
        "deviceModel": "A8110",
        "osName": "Android",
        "osVersion": "10",
        "androidSdkVersion": 29,
        // English, so the playlist's title says "Album - …".
        "hl": "en",
        "gl": "US",
    });
    if let Some(vd) = visitor_data {
        client["visitorData"] = Value::String(vd.to_owned());
    }
    client
}

pub async fn album_queue(http: &reqwest::Client, playlist_id: &str) -> anyhow::Result<Value> {
    let body = json!({
        "context": {"client": android_vr_client(None)},
        "playlistId": playlist_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    Ok(http
        .post("https://youtubei.googleapis.com/youtubei/v1/next?prettyPrint=false")
        .header("User-Agent", ANDROID_VR_UA)
        .header("X-YouTube-Client-Name", "28")
        .header("X-YouTube-Client-Version", ANDROID_VR_VERSION)
        .timeout(player_timeout())
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

/// `opus`: Opus (itag 251, about 130-160 kbps) when the song has it, else AAC.
pub async fn audio_stream(http: &reqwest::Client, video_id: &str, visitor_data: &str, opus: bool) -> anyhow::Result<Stream> {
    audio_stream_with_itags(http, video_id, visitor_data, audio_itags(opus)).await
}

/// The Android VR fallback client, used by the app when visionOS won't resolve.
pub async fn android_vr_audio_stream(http: &reqwest::Client, video_id: &str, visitor_data: &str, opus: bool) -> anyhow::Result<Stream> {
    android_vr_stream_with_itags(http, video_id, visitor_data, audio_itags(opus)).await
}

pub(crate) async fn audio_stream_with_itags(http: &reqwest::Client, video_id: &str, visitor_data: &str, itags: &[u64]) -> anyhow::Result<Stream> {
    let body = json!({
        "context": {"client": {
            "clientName": "VISIONOS",
            "clientVersion": "1.02",
            "deviceMake": "Apple",
            "deviceModel": "RealityDevice17,1",
            "userAgent": UA,
            "osName": "visionOS",
            "osVersion": "26.5.23O471",
            "hl": "en",
            "gl": "US",
            "visitorData": visitor_data,
        }},
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    fetch_player_stream(
        http,
        "visionOS",
        "https://www.youtube.com/youtubei/v1/player?prettyPrint=false",
        UA,
        "101",
        "1.02",
        "https://www.youtube.com",
        visitor_data,
        video_id,
        &body,
        itags,
    )
    .await
}

pub(crate) async fn android_vr_stream_with_itags(http: &reqwest::Client, video_id: &str, visitor_data: &str, itags: &[u64]) -> anyhow::Result<Stream> {
    let body = json!({
        "context": {"client": android_vr_client(Some(visitor_data))},
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    fetch_player_stream(
        http,
        "ANDROID_VR",
        "https://youtubei.googleapis.com/youtubei/v1/player?prettyPrint=false",
        ANDROID_VR_UA,
        "28",
        ANDROID_VR_VERSION,
        "https://www.youtube.com",
        visitor_data,
        video_id,
        &body,
        itags,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_player_stream(
    http: &reqwest::Client,
    label: &'static str,
    endpoint: &str,
    ua: &str,
    client_name_id: &str,
    client_version: &str,
    origin: &str,
    visitor_data: &str,
    video_id: &str,
    body: &Value,
    itags: &[u64],
) -> anyhow::Result<Stream> {
    let resp: Value = http
        .post(endpoint)
        .header("User-Agent", ua)
        .header("X-YouTube-Client-Name", client_name_id)
        .header("X-YouTube-Client-Version", client_version)
        .header("X-Goog-Visitor-Id", visitor_data)
        .header("Origin", origin)
        .timeout(player_timeout())
        .json(body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    extract_player_stream(label, video_id, &resp, itags)
}

fn extract_player_stream(label: &'static str, video_id: &str, resp: &Value, itags: &[u64]) -> anyhow::Result<Stream> {
    let status = &resp["playabilityStatus"];
    if status["status"] != "OK" {
        return Err(ResolutionError::Unplayable {
            client: label,
            status: status["status"].as_str().unwrap_or("UNPLAYABLE").to_owned(),
            reason: status["reason"].as_str().unwrap_or("no reason given").to_owned(),
        }
        .into());
    }
    let formats = resp["streamingData"]["adaptiveFormats"].as_array().map(Vec::as_slice).unwrap_or_default();
    itags
        .iter()
        .find_map(|itag| {
            let f = formats.iter().find(|f| f["itag"] == *itag)?;
            let raw = f["url"].as_str()?;
            if is_url_expired(raw) {
                log::warn!("{label}: {video_id} itag {itag} URL already expired; ignoring");
                return None;
            }
            let stream = Stream {
                itag: *itag,
                url: raw.to_owned(),
                size: f["contentLength"].as_str()?.parse().ok()?,
                duration_ms: f["approxDurationMs"].as_str().and_then(|d| d.parse().ok()).unwrap_or(0),
                loudness_db: loudness(resp, f),
                opus: matches!(*itag, 249..=251),
            };
            log::info!("{label}: {video_id} itag {itag} ({} kbps)", f["averageBitrate"].as_u64().or(f["bitrate"].as_u64()).unwrap_or(0) / 1000);
            Some(stream)
        })
        .ok_or_else(|| ResolutionError::NoAudio { client: label }.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_timeout_scales_with_proxy_state() {
        assert_eq!(player_timeout_for(false), std::time::Duration::from_secs(20));
        assert_eq!(player_timeout_for(true), std::time::Duration::from_secs(30));
        assert!(player_timeout() >= std::time::Duration::from_secs(20));
    }

    #[test]
    fn extract_player_stream_parses_selected_itag_and_rejects_unplayable() {
        let ok = json!({
            "playabilityStatus": {"status": "OK"},
            "streamingData": {"adaptiveFormats": [
                {"itag": 140, "url": "https://rr1.googlevideo.com/a", "contentLength": "1234", "approxDurationMs": "2000", "averageBitrate": 128000}
            ]}
        });
        let s = extract_player_stream("ANDROID_VR", "vid", &ok, &[251, 140]).unwrap();
        assert_eq!(s.itag, 140);
        assert_eq!(s.size, 1234);
        assert!(!s.opus);

        let err = json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in"}});
        let msg = extract_player_stream("ANDROID_VR", "vid", &err, &[140]).err().unwrap().to_string();
        assert!(msg.contains("LOGIN_REQUIRED"));
    }

    #[test]
    fn resolution_errors_distinguish_bot_checks_and_missing_streams() {
        let bot = json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"}});
        let err = extract_player_stream("visionOS", "vid", &bot, &[140]).err().unwrap();
        let r = err.downcast_ref::<ResolutionError>().unwrap();
        assert!(r.is_bot_check());
        assert_eq!(r.category(), "bot check required");

        let account = json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age"}});
        let err = extract_player_stream("visionOS", "vid", &account, &[140]).err().unwrap();
        let r = err.downcast_ref::<ResolutionError>().unwrap();
        assert!(!r.is_bot_check());
        assert_eq!(r.category(), "sign in required");

        let empty = json!({"playabilityStatus": {"status": "OK"}, "streamingData": {"adaptiveFormats": []}});
        let err = extract_player_stream("visionOS", "vid", &empty, &[140]).err().unwrap();
        assert_eq!(err.downcast_ref::<ResolutionError>().unwrap().category(), "no matching audio stream");
    }

    #[test]
    fn url_expiry_checks_expire_query_param() {
        assert!(!is_url_expired_at("https://rr1.googlevideo.com/videoplayback?itag=140", 1_000));
        assert!(!is_url_expired_at("https://rr1.googlevideo.com/videoplayback?expire=1500", 1_000));
        assert!(is_url_expired_at("https://rr1.googlevideo.com/videoplayback?expire=1060", 1_000));
        assert!(is_url_expired_at("https://rr1.googlevideo.com/videoplayback?expire=900", 1_000));
    }
}
