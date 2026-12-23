//! Disk storage for replaceable artwork, motion covers, and lyric translations.

use std::{
    ffi::OsStr,
    fs, io,
    path::Path,
    time::{Duration, Instant},
};

use tokio::sync::{oneshot, watch};

use crate::backend::Backend;

pub(super) const DEFAULT_RETENTION: u64 = 30;
pub(super) const RETENTION: [(u64, &str); 4] = [
    (0, "Never"),
    (1, "After 1 day"),
    (7, "After 7 days"),
    (30, "After 30 days"),
];

const DIRS: [&str; 3] = ["thumbs", "motion", "translations"];
const SIZE_REFRESH: Duration = Duration::from_secs(3);

pub(super) struct DiskCache {
    retention: watch::Sender<u64>,
    pub bytes: Option<u64>,
    pub error: bool,
    pub clearing: bool,
    pending: Option<oneshot::Receiver<io::Result<u64>>>,
    next_scan: Instant,
}

impl DiskCache {
    pub fn new(backend: &Backend, days: u64) -> Self {
        let days = if RETENTION.iter().any(|&(value, _)| value == days) {
            days
        } else {
            0
        };
        let (retention, mut changes) = watch::channel(days);
        let dir = backend.data_dir().to_owned();
        backend.spawn(async move {
            loop {
                let days = *changes.borrow_and_update();
                if days != 0 {
                    let dir = dir.clone();
                    let age = Duration::from_secs(days * 86_400);
                    if let Err(error) =
                        tokio::task::spawn_blocking(move || scan(&dir, Operation::Expire(age)))
                            .await
                            .map_err(io::Error::other)
                            .and_then(|result| result)
                    {
                        log::warn!("could not expire disk cache: {error}");
                    }
                }
                tokio::select! {
                    result = changes.changed() => {
                        if result.is_err() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(3600)), if days != 0 => {}
                }
            }
        });
        Self {
            retention,
            bytes: None,
            error: false,
            clearing: false,
            pending: None,
            next_scan: Instant::now(),
        }
    }

    pub fn days(&self) -> u64 {
        *self.retention.borrow()
    }

    pub fn set_days(&self, days: u64) {
        self.retention.send_replace(days);
    }

    pub fn update(&mut self, backend: &Backend, ctx: &egui::Context) {
        if let Some(reply) = &mut self.pending {
            match reply.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return,
                result => {
                    self.pending = None;
                    self.clearing = false;
                    match result {
                        Ok(Ok(bytes)) => {
                            self.bytes = Some(bytes);
                            self.error = false;
                        }
                        _ => {
                            self.bytes = None;
                            self.error = true;
                        }
                    }
                    self.next_scan = Instant::now() + SIZE_REFRESH;
                }
            }
        }
        if Instant::now() >= self.next_scan {
            self.start(backend, ctx, Operation::Measure);
        } else {
            ctx.request_repaint_after(self.next_scan.saturating_duration_since(Instant::now()));
        }
    }

    pub fn clear(&mut self, backend: &Backend, ctx: &egui::Context) {
        self.clearing = true;
        self.error = false;
        self.start(backend, ctx, Operation::Clear);
    }

    fn start(&mut self, backend: &Backend, ctx: &egui::Context, operation: Operation) {
        let (send, reply) = oneshot::channel();
        self.pending = Some(reply);
        let dir = backend.data_dir().to_owned();
        let ctx = ctx.clone();
        let viewport = ctx.viewport_id();
        backend.spawn(async move {
            let result = tokio::task::spawn_blocking(move || scan(&dir, operation))
                .await
                .map_err(io::Error::other)
                .and_then(|result| result);
            let _ = send.send(result);
            ctx.request_repaint_of(viewport);
        });
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Measure,
    Clear,
    Expire(Duration),
}

fn scan(root: &Path, operation: Operation) -> io::Result<u64> {
    let mut bytes = 0u64;
    let mut error = None;
    for name in DIRS {
        let dir = root.join(name);
        let entries = match fs::symlink_metadata(&dir).and_then(|meta| {
            if !meta.is_dir() {
                return Err(io::Error::other("cache path is not a directory"));
            }
            fs::read_dir(&dir)
        }) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                error = Some(e);
                continue;
            }
        };
        for entry in entries {
            let result = entry.and_then(|entry| {
                let path = entry.path();
                if !is_cache_file(name, &path) {
                    return Ok(0);
                }
                let meta = fs::symlink_metadata(&path)?;
                if !meta.is_file() {
                    return Ok(0);
                }
                let delete = match operation {
                    Operation::Measure => false,
                    Operation::Clear => true,
                    Operation::Expire(age) => meta
                        .modified()?
                        .elapsed()
                        .is_ok_and(|elapsed| elapsed >= age),
                };
                if delete {
                    fs::remove_file(path)?;
                    return Ok(0);
                }
                Ok(meta.len())
            });
            match result {
                Ok(len) => bytes = bytes.saturating_add(len),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => error = Some(e),
            }
        }
    }
    error.map_or(Ok(bytes), Err)
}

fn is_cache_file(dir: &str, path: &Path) -> bool {
    let hashed = |name: Option<&OsStr>, length| {
        name.and_then(OsStr::to_str)
            .is_some_and(|s| s.len() == length && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    match dir {
        "thumbs" => crate::images::is_thumbnail(path),
        "motion" => path.extension() == Some(OsStr::new("mp4")) && hashed(path.file_stem(), 32),
        "translations" => path.extension() == Some(OsStr::new("json"))
            && !path.as_os_str().to_string_lossy().ends_with(".dawnfm.lyrics.json"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_expiry_and_clear_preserve_downloads_and_new_files() {
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path =
            std::env::temp_dir().join(format!("dawnfm-disk-cache-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let root = Temp(path);
        let thumbs = root.0.join("thumbs");
        let motion = root.0.join("motion");
        fs::create_dir(&thumbs).unwrap();
        fs::create_dir(&motion).unwrap();
        let old = thumbs.join("0123456789abcdef");
        let fresh = motion.join("0123456789abcdef0123456789abcdef.mp4");
        let download = thumbs.join("track.m4a");
        let translations = root.0.join("translations");
        fs::create_dir(&translations).unwrap();
        let lyrics = translations.join("track.m4a.dawnfm.lyrics.json");
        fs::write(&lyrics, b"offline lyrics").unwrap();
        let partial = fresh.with_extension("part");
        fs::write(&old, b"old artwork").unwrap();
        fs::write(&fresh, b"motion").unwrap();
        fs::write(&download, b"download").unwrap();
        fs::write(&partial, b"in-progress motion").unwrap();
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(172_800))
            .unwrap();

        assert_eq!(scan(&root.0, Operation::Measure).unwrap(), 17);
        assert_eq!(
            scan(&root.0, Operation::Expire(Duration::from_secs(86_400))).unwrap(),
            6
        );
        assert!(!old.exists());
        assert!(fresh.is_file());
        assert_eq!(scan(&root.0, Operation::Clear).unwrap(), 0);
        assert!(!fresh.exists());
        assert!(download.is_file());
        assert!(lyrics.is_file());
        assert!(partial.is_file());
    }
}
