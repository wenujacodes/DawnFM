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

use serde::{Deserialize, Serialize};

use crate::model::Track;
use crate::stream::Shared;

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    duration_ms: u64,
    loudness_db: Option<f32>,
    /// A song version: the music video it was downloaded for, and the song, so that
    /// video plays it from this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stands_for: Option<String>,
    /// The song as it was downloaded, for the Downloads page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    song: Option<Track>,
}

struct State {
    index: HashMap<String, Entry>,
    /// Where the index is saved (the data dir's downloads.json).
    file: PathBuf,
    folder: PathBuf,
}

static STATE: LazyLock<RwLock<State>> =
    LazyLock::new(|| RwLock::new(State { index: HashMap::new(), file: PathBuf::new(), folder: default_folder() }));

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
    std::thread::spawn(move || {
        if let Some(dir) = rfd::FileDialog::new().set_title("Download folder").set_directory(folder()).pick_folder() {
            set_folder(dir);
            ctx.request_repaint();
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

/// The downloaded songs still on disk, newest first.
pub fn list() -> Vec<Track> {
    let st = STATE.read_unpoisoned();
    let mut out: Vec<(std::time::SystemTime, Track)> = st
        .index
        .values()
        .filter(|e| e.path.is_file())
        .filter_map(|e| {
            let modified = std::fs::metadata(&e.path).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            e.song.clone().map(|t| (modified, t))
        })
        .collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.0));
    out.into_iter().map(|(_, t)| t).collect()
}

/// The downloaded song version of the music video `video_id`, if its file is still there.
pub fn song_for(video_id: &str) -> Option<Track> {
    let st = STATE.read_unpoisoned();
    st.index.values().find(|e| e.stands_for.as_deref() == Some(video_id) && e.path.is_file()).and_then(|e| e.song.clone())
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
    static SAVE: Mutex<()> = Mutex::new(());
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
    if ext == "m4a"
        && let Err(e) = tag(&part, t, cover)
    {
        // Untagged audio still plays; keep it.
        log::warn!("couldn't tag {}: {e:#}", path.display());
    }
    std::fs::rename(&part, &path)?;
    let mut st = STATE.write_unpoisoned();
    // Every entry keeps its song, so the Downloads page can list it later.
    let song = Some(t.clone());
    st.index.insert(t.id.clone(), Entry { path: path.clone(), duration_ms, loudness_db, stands_for, song });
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

fn tag(path: &Path, t: &Track, cover: Option<Vec<u8>>) -> anyhow::Result<()> {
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
        Some([0xff, 0xd8, ..]) => Some(mp4ameta::Img::jpeg(c)),
        Some([0x89, b'P', b'N', b'G']) => Some(mp4ameta::Img::png(c)),
        _ => None,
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

    fn test_track(id: &str) -> Track {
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
