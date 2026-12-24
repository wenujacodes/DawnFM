//! Songs saved to disk: the audio as YouTube serves it (AAC in an .m4a, at the best
//! quality the account gets), tagged with title, artists, album and cover, in the
//! downloads folder. A downloaded song plays from its file, so it works offline.
//!
//! `downloads.json` in the data dir maps video ids to their files; a file that was
//! moved or deleted just stops counting as downloaded.

use crate::sync::{MutexExt, RwLockExt};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::model::Track;
use crate::lyrics::{Lyrics, LyricsSet, Sync};
use crate::stream::Shared;

mod removal;
pub use removal::delete_download;
pub(crate) use removal::{cache_generation, write_cache};
#[cfg(any(windows, target_os = "macos"))]
pub use removal::uninstall_downloads;

// Serialize file/index changes, including late cover or lyric results during deletion.
static SAVE: Mutex<()> = Mutex::new(());

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    /// Avoid deleting a different file later placed at the same path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_file: Option<(u64, std::time::SystemTime)>,
    duration_ms: u64,
    loudness_db: Option<f32>,
    /// A song version: the music video it was downloaded for, and the song, so that
    /// video plays it from this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stands_for: Option<String>,
    /// The song as it was downloaded, for the Downloads page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    song: Option<Track>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plays_updated: Option<SystemTime>,
    #[serde(skip)]
    plays_attempt: Option<Instant>,
}

impl Entry {
    fn plays_due(&self) -> bool {
        !self.plays_attempt.is_some_and(|at| at.elapsed() < Duration::from_secs(300))
            && !self.plays_updated.is_some_and(|at| at.elapsed().is_ok_and(|age| age < Duration::from_secs(7 * 86400)))
    }

    fn track(&self) -> Option<Track> {
        let mut track = self.song.clone()?;
        fill_duration(&mut track, self.duration_ms);
        Some(track)
    }
}

pub(crate) fn fill_duration(track: &mut Track, ms: u64) {
    if track.duration.unwrap_or_default() == 0 {
        track.duration = u32::try_from(ms / 1000).ok().filter(|&s| s > 0);
    }
}

struct State {
    index: HashMap<String, Entry>,
    // Thumbnails and the backdrop request different sizes of the same cover.
    covers: HashMap<String, Vec<String>>,
    /// Where the index is saved (the data dir's downloads.json).
    file: PathBuf,
    folder: PathBuf,
}

static STATE: LazyLock<RwLock<State>> =
    LazyLock::new(|| RwLock::new(State { index: HashMap::new(), covers: HashMap::new(), file: PathBuf::new(), folder: default_folder() }));

struct Active {
    track: Track,
    stream: Option<Arc<Shared>>,
    cancelled: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
    batch_id: Option<u64>,
}

impl Active {
    fn progress(&self) -> DownloadProgress {
        let (bytes, total_bytes) = self.stream.as_ref().map_or((0, None), |s| s.download_bytes());
        let fraction = self.stream.as_ref().and_then(|s| s.download_fraction());
        DownloadProgress {
            track: self.track.clone(),
            fraction,
            bytes,
            total_bytes,
            batch_id: self.batch_id,
        }
    }
}

struct Batch {
    id: u64,
    title: String,
    total: usize,
    done: usize,
}

static ACTIVE: Mutex<Vec<Active>> = Mutex::new(Vec::new());
static BATCHES: Mutex<Vec<Batch>> = Mutex::new(Vec::new());
static NEXT_BATCH_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct DownloadProgress {
    pub track: Track,
    pub fraction: Option<f32>,
    pub bytes: u64,
    pub total_bytes: Option<u64>,
    pub batch_id: Option<u64>,
}

#[derive(Clone)]
pub struct DownloadBatchProgress {
    pub id: u64,
    pub title: String,
    pub total: usize,
    pub done: usize,
    pub items: Vec<DownloadProgress>,
}

/// Start tracking a grouped batch download; returns `0` without creating a batch if `total == 0`.
pub fn start_batch(title: &str, total: usize) -> u64 {
    if total == 0 {
        return 0;
    }
    let id = NEXT_BATCH_ID.fetch_add(1, Ordering::Relaxed);
    BATCHES.lock_unpoisoned().push(Batch {
        id,
        title: title.to_owned(),
        total,
        done: 0,
    });
    id
}

/// Record one finished track in `batch_id`, removing the batch once all tracks are done
/// and none remain active.
pub fn mark_batch_done(batch_id: u64) {
    if batch_id == 0 {
        return;
    }
    let active = ACTIVE.lock_unpoisoned();
    let has_active = active.iter().any(|entry| entry.batch_id == Some(batch_id));
    let mut batches = BATCHES.lock_unpoisoned();
    if let Some(pos) = batches.iter().position(|b| b.id == batch_id) {
        batches[pos].done += 1;
        if batches[pos].done >= batches[pos].total && !has_active {
            batches.remove(pos);
        }
    }
}

pub fn active() -> Vec<DownloadProgress> {
    ACTIVE.lock_unpoisoned().iter().map(Active::progress).collect()
}

pub fn active_singles() -> Vec<DownloadProgress> {
    ACTIVE.lock_unpoisoned().iter().filter(|entry| entry.batch_id.is_none()).map(Active::progress).collect()
}

pub fn active_batches() -> Vec<DownloadBatchProgress> {
    let active = ACTIVE.lock_unpoisoned();
    let batches = BATCHES.lock_unpoisoned();
    batches
        .iter()
        .map(|batch| DownloadBatchProgress {
            id: batch.id,
            title: batch.title.clone(),
            total: batch.total,
            done: batch.done,
            items: active.iter().filter(|entry| entry.batch_id == Some(batch.id)).map(Active::progress).collect(),
        })
        .collect()
}

/// Cancel an active download by video id, waking its background task immediately.
pub fn cancel(video_id: &str) -> bool {
    let mut active = ACTIVE.lock_unpoisoned();
    let Some(pos) = active.iter().position(|entry| entry.track.id == video_id) else {
        return false;
    };
    let entry = active.remove(pos);
    entry.cancelled.store(true, Ordering::Release);
    if let Some(stream) = &entry.stream {
        stream.cancel();
    }
    entry.notify.notify_waiters();
    if let Some(batch_id) = entry.batch_id {
        let has_active = active.iter().any(|e| e.batch_id == Some(batch_id));
        let mut batches = BATCHES.lock_unpoisoned();
        if let Some(bpos) = batches.iter().position(|b| b.id == batch_id) {
            batches[bpos].total = batches[bpos].total.saturating_sub(1);
            if batches[bpos].total <= batches[bpos].done && !has_active {
                batches.remove(bpos);
            }
        }
    }
    true
}

/// Cancel every active item in `batch_id` and remove the batch immediately.
pub fn cancel_batch(batch_id: u64) -> bool {
    if batch_id == 0 {
        return false;
    }
    let mut active = ACTIVE.lock_unpoisoned();
    let mut removed_any = false;
    let mut i = 0;
    while i < active.len() {
        if active[i].batch_id == Some(batch_id) {
            let entry = active.remove(i);
            entry.cancelled.store(true, Ordering::Release);
            if let Some(stream) = &entry.stream {
                stream.cancel();
            }
            entry.notify.notify_waiters();
            removed_any = true;
        } else {
            i += 1;
        }
    }
    let mut batches = BATCHES.lock_unpoisoned();
    let before = batches.len();
    batches.retain(|b| b.id != batch_id);
    removed_any || batches.len() != before
}

/// Removes the active entry on success, error or task cancellation.
pub struct DownloadJob {
    cancelled: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
    batch_id: Option<u64>,
}

impl DownloadJob {
    pub fn start(track: &Track) -> Option<Self> {
        Self::start_in_batch(track, None)
    }

    pub fn start_in_batch(track: &Track, batch_id: Option<u64>) -> Option<Self> {
        let batch_id = batch_id.filter(|&id| id != 0);
        let mut active = ACTIVE.lock_unpoisoned();
        if active.iter().any(|entry| entry.track.id == track.id) {
            return None;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(tokio::sync::Notify::new());
        active.push(Active {
            track: track.clone(),
            stream: None,
            cancelled: cancelled.clone(),
            notify: notify.clone(),
            batch_id,
        });
        Some(Self { cancelled, notify, batch_id })
    }

    pub fn set_stream(&self, stream: Arc<Shared>) {
        if let Some(entry) = ACTIVE.lock_unpoisoned().iter_mut().find(|entry| Arc::ptr_eq(&entry.cancelled, &self.cancelled)) {
            entry.stream = Some(stream.clone());
        }
        if self.is_cancelled() {
            stream.cancel();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

impl Drop for DownloadJob {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock_unpoisoned();
        active.retain(|entry| !Arc::ptr_eq(&entry.cancelled, &self.cancelled));
        if let Some(batch_id) = self.batch_id {
            let has_active = active.iter().any(|entry| entry.batch_id == Some(batch_id));
            if !has_active {
                let mut batches = BATCHES.lock_unpoisoned();
                if let Some(pos) = batches.iter().position(|b| b.id == batch_id)
                    && batches[pos].done >= batches[pos].total
                {
                    batches.remove(pos);
                }
            }
        }
    }
}

/// Music/Dawn FM.
pub fn default_folder() -> PathBuf {
    let base = directories::UserDirs::new()
        .and_then(|u| u.audio_dir().map(Path::to_path_buf).or_else(|| Some(u.home_dir().join("Music"))))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Dawn FM")
}

/// Load the index; `folder` is the saved setting (empty for the default).
pub fn init(data_dir: &Path, folder: &str) {
    let file = data_dir.join("downloads.json");
    let index = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut st = STATE.write_unpoisoned();
    st.index = index;
    st.covers.clear();
    let State { index, covers, .. } = &mut *st;
    for track in index.values().filter_map(|e| e.song.as_ref()) {
        index_cover(covers, track);
    }
    st.file = file;
    st.folder = if folder.is_empty() { default_folder() } else { PathBuf::from(folder) };
}

pub fn folder() -> PathBuf {
    STATE.read_unpoisoned().folder.clone()
}

pub fn set_folder(folder: PathBuf) {
    STATE.write_unpoisoned().folder = folder;
}

/// Ask for a new folder (the system picker, on its own thread).
pub fn pick_folder(ctx: &egui::Context) {
    let ctx = ctx.clone();
    let viewport = ctx.viewport_id();
    std::thread::spawn(move || {
        if let Some(dir) = rfd::FileDialog::new().set_title("Download folder").set_directory(folder()).pick_folder() {
            set_folder(dir);
            ctx.request_repaint_of(viewport);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    });
}

pub fn open_folder() {
    let dir = folder();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(dir).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(dir).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = std::process::Command::new("open").arg(dir).spawn();
}

/// Reveal the song's file in Explorer / Finder.
pub fn show_file(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
}

/// The song's file, if it's downloaded and still there.
pub fn path(video_id: &str) -> Option<PathBuf> {
    STATE.read_unpoisoned().index.get(video_id).map(|e| e.path.clone()).filter(|p| p.is_file())
}

/// Limit each pass to one Spotify batch and two YouTube Music albums.
/// Reserve entries before starting network work, including when a provider is offline.
pub(crate) fn pending_plays(songs: &[Track], spotify: bool) -> (Vec<String>, Vec<String>) {
    let mut ids = Vec::new();
    let mut albums = Vec::new();
    let mut st = STATE.write_unpoisoned();
    for song in songs {
        let Some(entry) = st.index.get_mut(&song.id) else { continue };
        if !entry.plays_due() {
            continue;
        }
        if song.id.starts_with("spotify:track:") {
            if !spotify || ids.len() >= 40 {
                continue;
            }
            ids.push(song.id.clone());
        } else if let Some(album) = song.album.as_ref().and_then(|a| a.id.as_ref()).filter(|id| id.starts_with("MPRE")) {
            if !albums.contains(album) {
                if albums.len() >= 2 {
                    continue;
                }
                albums.push(album.clone());
            }
        } else {
            continue;
        }
        entry.plays_attempt = Some(Instant::now());
    }
    (ids, albums)
}

fn apply_plays(index: &mut HashMap<String, Entry>, tracks: Vec<Track>) -> bool {
    let mut changed = false;
    for track in tracks {
        if let Some(plays) = track.plays.filter(|&n| n > 0)
            && let Some(entry) = index.get_mut(&track.id)
            && entry.plays_attempt.is_some()
            && let Some(song) = &mut entry.song
        {
            song.plays = Some(plays);
            entry.plays_updated = Some(SystemTime::now());
            entry.plays_attempt = None;
            changed = true;
        }
    }
    changed
}

pub(crate) fn save_plays(tracks: Vec<Track>) -> anyhow::Result<()> {
    let _save = SAVE.lock_unpoisoned();
    let (file, mut index) = {
        let st = STATE.read_unpoisoned();
        (st.file.clone(), st.index.clone())
    };
    if apply_plays(&mut index, tracks) {
        write_companion(&file, &serde_json::to_vec(&index)?)?;
        let mut st = STATE.write_unpoisoned();
        for (id, updated) in index {
            if let Some(entry) = st.index.get_mut(&id)
                && entry.plays_updated != updated.plays_updated
            {
                *entry = updated;
            }
        }
    }
    Ok(())
}

/// The downloaded songs still on disk, newest first.
pub fn list() -> Vec<Track> {
    let st = STATE.read_unpoisoned();
    let mut out: Vec<(std::time::SystemTime, Track)> = st
        .index
        .values()
        .filter(|e| e.path.is_file())
        .filter_map(|e| {
            let modified = std::fs::metadata(&e.path).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            e.track().map(|t| (modified, t))
        })
        .collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.0));
    out.into_iter().map(|(_, t)| t).collect()
}

/// The downloaded song version of the music video `video_id`, if its file is still there.
pub fn song_for(video_id: &str) -> Option<Track> {
    let st = STATE.read_unpoisoned();
    st.index.values().find(|e| e.stands_for.as_deref() == Some(video_id) && e.path.is_file()).and_then(Entry::track)
}

fn index_cover(covers: &mut HashMap<String, Vec<String>>, track: &Track) {
    for thumb in &track.thumbs {
        let ids = covers.entry(crate::model::sized(&thumb.url, 1200)).or_default();
        if !ids.contains(&track.id) {
            ids.push(track.id.clone());
        }
    }
}

/// Optional files live beside the audio, outside the replaceable thumbnail and translation caches.
fn companion(audio: &Path, kind: &str) -> PathBuf {
    let mut path = audio.as_os_str().to_owned();
    path.push(format!(".dawnfm.{kind}"));
    path.into()
}

fn write_companion(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("part-{}", std::process::id()));
    let mut file = std::fs::File::create_new(&tmp)?;
    let result = file.write_all(bytes);
    drop(file);
    let result = result.and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

fn read_lyrics(audio: &Path, id: &str) -> Option<LyricsSet> {
    let data = std::fs::read(companion(audio, "lyrics.json")).ok()?;
    let (saved_id, lyrics): (String, Lyrics) = serde_json::from_slice(&data).ok()?;
    (saved_id == id && lyrics.sync != Sync::None && !lyrics.lines.is_empty()).then(|| LyricsSet { sources: vec![lyrics] })
}

pub(crate) async fn offline_lyrics(id: &str) -> Option<LyricsSet> {
    let audio = path(id)?;
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || read_lyrics(&audio, &id)).await.ok().flatten()
}

pub(crate) async fn save_lyrics(audio: PathBuf, id: &str, set: &LyricsSet) {
    let Some(lyrics) = set.sources.iter().filter(|l| l.sync != Sync::None).max_by_key(|l| l.sync) else { return };
    let id = id.to_owned();
    let lyrics = lyrics.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let _save = SAVE.lock_unpoisoned();
        if !audio.is_file() {
            return;
        }
        if read_lyrics(&audio, &id).is_some_and(|s| s.sources[0].sync >= lyrics.sync) {
            return;
        }
        if let Ok(bytes) = serde_json::to_vec(&(&id, lyrics))
            && let Err(e) = write_companion(&companion(&audio, "lyrics.json"), &bytes)
        {
            log::warn!("couldn't save offline lyrics for {id}: {e}");
        }
    }).await;
}

fn read_cover(audio: &Path) -> Option<Vec<u8>> {
    if audio.extension().is_some_and(|ext| ext == "m4a")
        && let Ok(mut tag) = mp4ameta::Tag::read_from_path(audio)
        && let Some(img) = tag.take_artwork()
    {
        return Some(img.data);
    }
    std::fs::read(companion(audio, "cover.jpg")).ok()
}

pub(crate) async fn offline_cover(url: &str) -> Option<Vec<u8>> {
    let key = crate::model::sized(url, 1200);
    let ids = STATE.read_unpoisoned().covers.get(&key)?.clone();
    tokio::task::spawn_blocking(move || ids.iter().filter_map(|id| path(id)).find_map(|audio| read_cover(&audio))).await.ok().flatten()
}

// Google's resized artwork is often WebP, which M4A players don't support.
fn jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory(bytes).ok()?.into_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&image).ok()?;
    Some(out)
}

pub(crate) fn save_cover(audio: &Path, bytes: &[u8]) {
    let _save = SAVE.lock_unpoisoned();
    if audio.is_file() {
        write_cover(audio, bytes);
    }
}

fn write_cover(audio: &Path, bytes: &[u8]) {
    if let Some(data) = jpeg(bytes)
        && let Err(e) = write_companion(&companion(audio, "cover.jpg"), &data)
    {
        log::warn!("couldn't save offline artwork: {e}");
    }
}

/// A downloaded song's audio, as a complete stream buffer for playback.
pub fn open(video_id: &str) -> Option<Arc<Shared>> {
    let entry = STATE.read_unpoisoned().index.get(video_id).cloned()?;
    let data = std::fs::read(&entry.path).ok()?;
    log::info!("{video_id}: playing the downloaded file");
    Some(Shared::from_bytes(data, entry.duration_ms, entry.loudness_db))
}

/// Write a downloaded song into the folder and remember it. Returns the file.
/// `stands_for`: the music video `t` is the song version of.
pub fn save(t: &Track, audio: &[u8], duration_ms: u64, loudness_db: Option<f32>, cover: Option<Vec<u8>>, stands_for: Option<String>) -> anyhow::Result<PathBuf> {
    let _save = SAVE.lock_unpoisoned();
    let folder = folder();
    std::fs::create_dir_all(&folder)?;
    let ext = if audio.get(4..8) == Some(b"ftyp") { "m4a" } else { "webm" };
    // A file already there for this song is replaced; another song's isn't.
    let mine = STATE.read_unpoisoned().index.get(&t.id).map(|e| e.path.clone());
    let stem = file_stem(t);
    let mut path = folder.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while path.exists() && Some(&path) != mine.as_ref() {
        path = folder.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    let part = path.with_extension(format!("{ext}.part"));
    // YouTube's files say they're DASH segments ("dash" brand); as a file of its own,
    // call it audio, which some players and Explorer go by.
    let mut audio = audio.to_vec();
    if audio.get(8..12) == Some(b"dash") {
        audio[8..12].copy_from_slice(b"M4A ");
    }
    std::fs::write(&part, &audio)?;
    let tagged = ext == "m4a" && tag(&part, t, cover.as_deref())
        .map_err(|e| log::warn!("couldn't tag {}: {e:#}", path.display())).is_ok();
    std::fs::rename(&part, &path)?;
    if !tagged && let Some(bytes) = cover {
        write_cover(&path, &bytes);
    }
    let mut st = STATE.write_unpoisoned();
    // Every entry keeps its song, so the Downloads page can list it later.
    let song = Some(t.clone());
    if st.index.contains_key(&t.id) {
        st.covers.retain(|_, ids| {
            ids.retain(|id| id != &t.id);
            !ids.is_empty()
        });
    }
    index_cover(&mut st.covers, t);
    let saved_file = std::fs::metadata(&path).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
    let plays_updated = t.plays.filter(|&n| n > 0).map(|_| SystemTime::now());
    st.index.insert(t.id.clone(), Entry { path: path.clone(), saved_file, duration_ms, loudness_db, stands_for, song, plays_updated, plays_attempt: None });
    if let Ok(json) = serde_json::to_vec(&st.index) {
        let _ = std::fs::write(&st.file, json);
    }
    Ok(path)
}

/// "Artists - Title", safe as a Windows file name.
fn file_stem(t: &Track) -> String {
    let artists = t.artist_line();
    let name = if artists.is_empty() { t.title.clone() } else { format!("{artists} - {}", t.title) };
    let clean: String = name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let clean = clean.trim().trim_end_matches('.').trim();
    let clean: String = clean.chars().take(150).collect();
    if clean.is_empty() { t.id.clone() } else { clean }
}

fn tag(path: &Path, t: &Track, cover: Option<&[u8]>) -> anyhow::Result<()> {
    let mut tag = mp4ameta::Tag::read_from_path(path)?;
    tag.set_title(&t.title);
    for (i, a) in t.artists.iter().enumerate() {
        if i == 0 {
            tag.set_artist(&a.name);
        } else {
            tag.add_artist(&a.name);
        }
    }
    if let Some(a) = t.artists.first() {
        tag.set_album_artist(&a.name);
    }
    if let Some(album) = &t.album {
        tag.set_album(&album.name);
    }
    if let Some(n) = t.track_nr {
        tag.set_track_number(n);
    }
    let img = cover.and_then(|c| match c.get(..4) {
        Some([0xff, 0xd8, ..]) => Some(mp4ameta::Img::jpeg(c.to_vec())),
        Some([0x89, b'P', b'N', b'G']) => Some(mp4ameta::Img::png(c.to_vec())),
        _ => jpeg(c).map(mp4ameta::Img::jpeg),
    });
    if let Some(img) = img {
        tag.set_artwork(img);
    }
    tag.write_to_path(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Link;

    #[test]
    fn file_names_are_safe_on_windows() {
        let track = |title: &str, artists: Vec<Link>| Track {
            id: "abc".into(),
            title: title.into(),
            artists,
            album: None,
            duration: None,
            thumbs: Vec::new(),
            track_nr: None,
            plays: None,
            music_video: false,
            explicit: false,
        };
        let t = track("What? / Why: \"Now\"...", vec![Link { name: "AC/DC".into(), id: None }]);
        assert_eq!(file_stem(&t), "AC_DC - What_ _ Why_ _Now_");
        assert_eq!(file_stem(&track("...", Vec::new())), "abc");
    }

    pub(super) fn test_track(id: &str) -> Track {
        Track {
            id: id.into(),
            title: "Song".into(),
            artists: Vec::new(),
            album: None,
            duration: None,
            thumbs: Vec::new(),
            track_nr: None,
            plays: None,
            music_video: false,
            explicit: false,
        }
    }

    #[test]
    fn play_counts_survive_reload_and_failed_or_unrelated_lookups() {
        let mut index: HashMap<String, Entry> = serde_json::from_str(
            r#"{"one":{"path":"song.m4a","duration_ms":1000,"loudness_db":null}}"#,
        ).unwrap();
        let entry = index.get_mut("one").unwrap();
        entry.song = Some(test_track("one"));
        assert!(entry.plays_due());
        entry.plays_attempt = Some(Instant::now());
        assert!(!entry.plays_due());
        let mut result = test_track("one");
        result.plays = Some(180_358_674);
        assert!(apply_plays(&mut index, vec![result.clone()]));
        let mut index: HashMap<String, Entry> = serde_json::from_slice(&serde_json::to_vec(&index).unwrap()).unwrap();
        let entry = index.get_mut("one").unwrap();
        assert!(!entry.plays_due());
        entry.plays_updated = Some(SystemTime::now() - Duration::from_secs(8 * 86400));
        assert!(entry.plays_due());
        entry.plays_attempt = Some(Instant::now());
        result.id = "other".into();
        result.plays = Some(123);
        assert!(!apply_plays(&mut index, vec![result, test_track("one")]));
        assert_eq!(index["one"].track().unwrap().plays, Some(180_358_674));
        assert_eq!(index.len(), 1);
    }

    #[test]
    fn old_downloads_fill_only_missing_duration_and_leave_unknown_plays_hidden() {
        let mut entry = Entry {
            path: "song.m4a".into(), saved_file: None, duration_ms: 165_900, loudness_db: None,
            stands_for: None, song: Some(test_track("one")), plays_updated: None, plays_attempt: None,
        };
        let track = entry.track().unwrap();
        assert_eq!(track.duration, Some(165));
        assert_eq!(track.plays, None);
        let saved = entry.song.as_mut().unwrap();
        saved.plays = Some(1_100_000_000);
        saved.duration = Some(166);
        let track = entry.track().unwrap();
        assert_eq!(track.duration, Some(166));
        assert_eq!(track.plays, Some(1_100_000_000));
        entry.song = Some(test_track("two"));
        entry.duration_ms = 0;
        assert_eq!(entry.track().unwrap().duration, None);
    }

    #[test]
    fn cover_lookup_handles_resized_and_shared_album_art() {
        let mut covers = HashMap::new();
        let mut track = test_track("one");
        let url = "https://lh3.googleusercontent.com/cover=s120";
        track.thumbs.push(crate::model::Thumb { url: url.into(), width: 120, height: 120 });
        index_cover(&mut covers, &track);
        track.id = "two".into();
        index_cover(&mut covers, &track);
        let resized = crate::model::sized(url, 544);
        assert_eq!(covers[&crate::model::sized(&resized, 1200)], ["one", "two"]);
    }

    #[tokio::test]
    async fn offline_files_preserve_word_timing_and_do_not_modify_audio() {
        use crate::lyrics::{Line, Part, Provider};
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("dawnfm-offline-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let audio = dir.join("song.webm");
        std::fs::write(&audio, b"original").unwrap();
        let part = Part { start: 150, dur: 900, text: "Hello".into(), bg: false };
        let line = Line { start: 150, dur: 900, text: part.text.clone(), parts: vec![part.clone()], ..Default::default() };
        let lyrics = Lyrics::from_raw(Provider::Spotify, vec![line], None, vec![]).unwrap();
        let id = "spotify:track:one";
        save_lyrics(audio.clone(), id, &LyricsSet { sources: vec![lyrics] }).await;
        let saved = read_lyrics(&audio, id).unwrap();
        assert_eq!(saved.sources[0].sync, Sync::Word);
        assert_eq!(saved.sources[0].lines[0].parts, [part]);
        assert!(read_lyrics(&audio, "another").is_none());
        let mut webp = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(8, 8).write_to(&mut webp, image::ImageFormat::WebP).unwrap();
        save_cover(&audio, webp.get_ref());
        assert_eq!(image::guess_format(&read_cover(&audio).unwrap()).unwrap(), image::ImageFormat::Jpeg);
        assert_eq!(std::fs::read(audio).unwrap(), b"original");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn m4a_embeds_webp_as_jpeg() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("dawnfm-cover-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let audio = dir.join("song.m4a");
        let wav = dir.join("silence.wav");
        // 100 ms of mono 16-bit PCM at 8 kHz.
        let mut pcm = b"RIFF\x64\x06\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x40\x06\0\0".to_vec();
        pcm.resize(44 + 1600, 0);
        std::fs::write(&wav, pcm).unwrap();
        assert!(std::process::Command::new("/usr/bin/afconvert").args(["-f", "m4af", "-d", "aac"])
            .arg(&wav).arg(&audio).status().unwrap().success());
        let mut webp = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(8, 8).write_to(&mut webp, image::ImageFormat::WebP).unwrap();
        tag(&audio, &test_track("one"), Some(webp.get_ref())).unwrap();
        let bytes = read_cover(&audio).unwrap();
        assert_eq!(image::guess_format(&bytes).unwrap(), image::ImageFormat::Jpeg);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelling_removes_active_entry_without_clobbering_restart() {
        let t = test_track("cancel-test-track");
        let first = DownloadJob::start(&t).expect("starts");
        assert!(active().iter().any(|d| d.track.id == t.id));
        assert!(active_singles().iter().any(|d| d.track.id == t.id));
        assert!(cancel(&t.id));
        assert!(first.is_cancelled());
        assert!(!active().iter().any(|d| d.track.id == t.id));

        // Restarting before the cancelled task drops keeps the new entry intact.
        let second = DownloadJob::start(&t).expect("restarts");
        drop(first);
        assert!(active().iter().any(|d| d.track.id == t.id));
        assert!(!second.is_cancelled());
        drop(second);
        assert!(!active().iter().any(|d| d.track.id == t.id));
    }

    #[test]
    fn batch_downloads_track_progress_and_completion() {
        assert_eq!(start_batch("Empty", 0), 0);

        let batch = start_batch("Album", 2);
        assert_ne!(batch, 0);
        let t1 = test_track("batch-done-1");
        let t2 = test_track("batch-done-2");
        let j1 = DownloadJob::start_in_batch(&t1, Some(batch)).expect("j1");
        let j2 = DownloadJob::start_in_batch(&t2, Some(batch)).expect("j2");

        assert!(!active_singles().iter().any(|d| d.track.id == t1.id));
        let bp = active_batches().into_iter().find(|b| b.id == batch).expect("batch active");
        assert_eq!(bp.title, "Album");
        assert_eq!(bp.total, 2);
        assert_eq!(bp.done, 0);
        assert_eq!(bp.items.len(), 2);

        // Mark done before dropping (matches Req::Download flow) and after dropping.
        mark_batch_done(batch);
        drop(j1);
        let bp = active_batches().into_iter().find(|b| b.id == batch).expect("batch still active");
        assert_eq!(bp.done, 1);
        assert_eq!(bp.items.len(), 1);

        mark_batch_done(batch);
        // j2 still active until dropped, so batch stays visible until j2 drops.
        assert!(active_batches().iter().any(|b| b.id == batch));
        drop(j2);
        assert!(!active_batches().iter().any(|b| b.id == batch));
    }

    #[test]
    fn cancel_updates_batch_counts_and_cancel_batch_clears_all() {
        let b1 = start_batch("Playlist A", 2);
        let a1 = test_track("batch-cancel-a1");
        let a2 = test_track("batch-cancel-a2");
        let ja1 = DownloadJob::start_in_batch(&a1, Some(b1)).expect("ja1");
        let ja2 = DownloadJob::start_in_batch(&a2, Some(b1)).expect("ja2");

        assert!(cancel(&a1.id));
        assert!(ja1.is_cancelled());
        let bp = active_batches().into_iter().find(|b| b.id == b1).expect("batch remains for a2");
        assert_eq!(bp.total, 1);
        assert_eq!(bp.done, 0);
        assert_eq!(bp.items.len(), 1);

        assert!(cancel(&a2.id));
        assert!(ja2.is_cancelled());
        assert!(!active_batches().iter().any(|b| b.id == b1));
        drop(ja1);
        drop(ja2);

        let b2 = start_batch("Playlist B", 2);
        let b_t1 = test_track("batch-cancel-b1");
        let b_t2 = test_track("batch-cancel-b2");
        let jb1 = DownloadJob::start_in_batch(&b_t1, Some(b2)).expect("jb1");
        let jb2 = DownloadJob::start_in_batch(&b_t2, Some(b2)).expect("jb2");
        assert!(cancel_batch(b2));
        assert!(!cancel_batch(b2));
        assert!(jb1.is_cancelled());
        assert!(jb2.is_cancelled());
        assert!(!active().iter().any(|d| d.track.id == b_t1.id || d.track.id == b_t2.id));
        assert!(!active_batches().iter().any(|b| b.id == b2));
    }
}
