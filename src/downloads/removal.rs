//! Delete only files associated with indexed downloads. Users can choose arbitrary
//! folders, including Music itself, so never recursively delete a download folder.
use super::*;
use std::{collections::HashSet, fs, io};

// A thumbnail/translation fetched before deletion must not recreate a deleted file.
static CACHE_GENERATION: RwLock<u64> = RwLock::new(0);

pub(crate) fn cache_generation() -> u64 {
    *CACHE_GENERATION.read_unpoisoned()
}

pub(crate) fn write_cache(generation: u64, path: &Path, bytes: &[u8]) -> bool {
    let current = CACHE_GENERATION.read_unpoisoned();
    *current == generation && fs::write(path, bytes).is_ok()
}

pub fn delete_download(id: &str) -> anyhow::Result<()> {
    remove(Some(id))
}

#[cfg(any(windows, target_os = "macos"))]
pub fn uninstall_downloads() -> anyhow::Result<()> {
    remove(None)
}

fn remove(only: Option<&str>) -> anyhow::Result<()> {
    let _save = SAVE.lock_unpoisoned();
    remove_from(&STATE, only)
}

fn remove_from(state: &RwLock<State>, only: Option<&str>) -> anyhow::Result<()> {
    let (file, index) = {
        let st = state.read_unpoisoned();
        (st.file.clone(), st.index.clone())
    };
    let root = file.parent().ok_or_else(|| anyhow::anyhow!("Missing download index"))?;
    let mut deleted = HashSet::new();
    let mut failures = Vec::new();
    for (id, entry) in &index {
        if only.is_some_and(|wanted| wanted != id) {
            continue;
        }
        if ACTIVE.lock_unpoisoned().iter().any(|job| job.track.id == *id) {
            failures.push("A download is still in progress".to_owned());
            continue;
        }
        match remove_song(id, entry) {
            Ok(()) => {
                deleted.insert(id.clone());
                for kind in ["lyrics.json", "cover.jpg"] {
                    if let Err(e) = unlink(&companion(&entry.path, kind)) {
                        failures.push(format!("{}: {e}", entry.path.display()));
                    }
                }
            }
            Err(e) => failures.push(format!("{}: {e}", entry.path.display())),
        }
    }
    if !deleted.is_empty() {
        let mut generation = CACHE_GENERATION.write_unpoisoned();
        *generation = generation.wrapping_add(1);
        drop(generation);
        if let Err(e) = clean_caches(root, &index, &deleted) {
            failures.push(format!("Cache cleanup: {e}"));
        }
        let mut st = state.write_unpoisoned();
        st.index.retain(|id, _| !deleted.contains(id));
        st.covers.retain(|_, ids| {
            ids.retain(|id| !deleted.contains(id));
            !ids.is_empty()
        });
        write_companion(&file, &serde_json::to_vec(&st.index)?)?;
    }
    if let Some(first) = failures.first() {
        anyhow::bail!("Could not remove everything: {first}");
    }
    Ok(())
}

fn remove_song(id: &str, entry: &Entry) -> anyhow::Result<()> {
    let audio = &entry.path;
    // An audio file already removed in Finder/Explorer can leave companions behind.
    // Don't forget an unavailable external drive.
    let meta = match fs::symlink_metadata(audio) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && audio.parent().is_some_and(Path::is_dir) => None,
        result => Some(result?),
    };
    let song = entry.song.as_ref().filter(|t| t.id == id).ok_or_else(|| anyhow::anyhow!("Unknown download"))?;
    let stem = file_stem(song);
    let name = audio.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    // save() appends a number when two tracks have the same artist and title.
    let numbered = name.strip_prefix(&stem).and_then(|s| s.strip_prefix(" ("))
        .and_then(|s| s.strip_suffix(')')).and_then(|s| s.parse::<u32>().ok()).is_some_and(|n| n >= 2);
    anyhow::ensure!(audio.is_absolute() && !stem.is_empty() && (name == stem || numbered)
        && matches!(audio.extension().and_then(|s| s.to_str()), Some("m4a" | "webm")), "Unrecognized download path");
    let Some(meta) = meta else { return Ok(()) };
    anyhow::ensure!(meta.is_file(), "Not a regular audio file");
    if let Some(stamp) = entry.saved_file {
        anyhow::ensure!(stamp == (meta.len(), meta.modified()?), "File changed since download; kept for safety");
    } else {
        // Old indexes have no file stamp. Check the container before removing anything.
        use std::io::Read;
        let mut header = [0; 8];
        fs::File::open(audio)?.read_exact(&mut header)?;
        anyhow::ensure!(&header[4..] == b"ftyp" || header.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]), "Unrecognized audio file");
    }
    fs::remove_file(audio)?;
    Ok(())
}

fn unlink(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn clean_caches(root: &Path, index: &HashMap<String, Entry>, deleted: &HashSet<String>) -> io::Result<()> {
    let mut ids = HashSet::new();
    let mut covers = HashSet::new();
    let mut shared = HashSet::new();
    for (id, entry) in index {
        let removing = deleted.contains(id);
        if removing {
            ids.insert(id.as_str());
            ids.extend(entry.stands_for.as_deref());
        }
        if let Some(track) = &entry.song {
            for t in &track.thumbs {
                let key = crate::model::sized(&t.url, 1200);
                if removing {
                    covers.insert((key, &t.url));
                } else {
                    shared.insert(key);
                }
            }
        }
    }
    let mut files = HashSet::new();
    let thumbs = root.join("thumbs");
    for (key, url) in covers {
        if !shared.contains(&key) {
            files.insert(crate::images::disk_path(&thumbs, url));
            for px in crate::model::COVER_SIZES.into_iter().chain([200]) {
                files.insert(crate::images::disk_path(&thumbs, &crate::model::sized(url, px)));
            }
        }
    }
    let mut prefixes = HashSet::new();
    for id in ids {
        for provider in crate::lyrics::Provider::ALL {
            prefixes.insert(crate::translate::safe_name(&format!("{id}_{}", provider.key())));
        }
        if !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') || (!cfg!(windows) && b == b':')) {
            files.insert(root.join("media-cover").join(format!("{id}.jpg")));
        }
    }
    let translations = root.join("translations");
    if translations.is_dir() && !translations.is_symlink() {
        for entry in fs::read_dir(&translations)? {
            let entry = entry?;
            if let Some(name) = entry.file_name().to_str()
                && let Some((prefix, _)) = name.strip_suffix(".json").and_then(|s| s.rsplit_once('_'))
                && prefixes.contains(prefix)
            {
                files.insert(entry.path());
            }
        }
    }
    let mut result = Ok(());
    for file in files {
        if !file.parent().is_some_and(|p| p.is_symlink()) && let Err(e) = unlink(&file) {
            result = Err(e);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Thumb;

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture() -> (Temp, RwLock<State>) {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("dawnfm-remove-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut st = State { index: HashMap::new(), covers: HashMap::new(), file: root.join("downloads.json"), folder: root.clone() };
        for name in ["thumbs", "translations", "media-cover", "old", "new"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        for (id, dir) in [("spotify:track:one", "old"), ("two", "new")] {
            let mut song = super::super::tests::test_track(id);
            song.thumbs.push(Thumb { url: "https://lh3.googleusercontent.com/shared=s120".into(), width: 120, height: 120 });
            index_cover(&mut st.covers, &song);
            let path = root.join(dir).join("Song.m4a");
            fs::write(&path, b"1234ftyp").unwrap();
            for kind in ["lyrics.json", "cover.jpg"] {
                fs::write(companion(&path, kind), b"test").unwrap();
            }
            st.index.insert(id.into(), Entry {
                path, saved_file: None, duration_ms: 1000, loudness_db: None, stands_for: None, song: Some(song),
                plays_updated: None, plays_attempt: None,
            });
        }
        fs::write(&st.file, serde_json::to_vec(&st.index).unwrap()).unwrap();
        (Temp(root), RwLock::new(st))
    }

    #[test]
    fn targeted_cleanup_and_uninstall_respect_shared_art_and_unrelated_files() {
        let (temp, state) = fixture();
        let root = &temp.0;
        let audio = root.join("old/Song.m4a");
        let art = crate::images::disk_path(&root.join("thumbs"), &crate::model::sized("https://lh3.googleusercontent.com/shared=s120", 544));
        let translation = root.join("translations/spotify_track_one_youtube-music_en.json");
        let unrelated = root.join("translations/spotify_track_one_more_youtube-music_en.json");
        let personal = root.join("old/unrelated.m4a");
        for path in [&art, &translation, &unrelated, &personal] {
            fs::write(path, b"file").unwrap();
        }
        let generation = cache_generation();
        remove_from(&state, Some("spotify:track:one")).unwrap();
        assert!(!write_cache(generation, &translation, b"late response"));
        assert!(!audio.exists() && !translation.exists());
        assert!(!companion(&audio, "lyrics.json").exists());
        assert!(!companion(&audio, "cover.jpg").exists());
        assert!(root.join("new/Song.m4a").exists() && art.exists());
        remove_from(&state, None).unwrap();
        assert!(!root.join("new/Song.m4a").exists() && !art.exists());
        assert!(personal.exists() && unrelated.exists());
        assert_eq!(fs::read(root.join("downloads.json")).unwrap(), b"{}");
    }

    #[test]
    fn changed_files_are_kept() {
        let (temp, state) = fixture();
        let path = temp.0.join("new/Song.m4a");
        state.write_unpoisoned().index.get_mut("two").unwrap().saved_file = Some((8, fs::metadata(&path).unwrap().modified().unwrap()));
        fs::write(&path, b"1234ftypdifferent").unwrap();
        assert!(remove_from(&state, Some("two")).is_err());
        assert!(path.exists() && companion(&path, "lyrics.json").exists());
        assert!(state.read_unpoisoned().index.contains_key("two"));
    }
}
