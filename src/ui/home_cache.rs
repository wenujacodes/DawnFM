//! First-page Home snapshots share the artwork cache's size limit, expiry and
//! Clear cache action. Every launch still requests a fresh feed.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{App, HomeState};
use crate::backend::Backend;
use crate::model::{Chip, Shelf, ShelfKind};

// Bound the synchronous work before the first frame.
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// Only display data and navigation targets travel across launches. Pagination
/// and recommendation feedback tokens belong to the live session.
#[derive(serde::Serialize, serde::Deserialize)]
struct Snapshot {
    chips: Vec<Chip>,
    shelves: Vec<Shelf>,
}

fn cache_path(root: &Path, spotify: bool, account: &str) -> PathBuf {
    let service = if spotify { "spotify" } else { "ytm" };
    crate::images::disk_path(&root.join("thumbs"), &format!("{service}:home-feed:v1:{account}"))
}

pub(super) fn has_content(shelves: &[Shelf]) -> bool {
    shelves.iter().any(|s| match &s.kind {
        ShelfKind::Cards(cards) => !cards.is_empty(),
        ShelfKind::Songs { tracks, .. } => !tracks.is_empty(),
    })
}

fn load(path: &Path, days: u64) -> Option<HomeState> {
    let meta = fs::metadata(path).ok()?;
    // The background expiry scan may not have reached this file yet.
    if meta.len() > MAX_BYTES as u64
        || (days != 0 && meta.modified().ok()?.elapsed().ok()? >= Duration::from_secs(days * 86_400))
    {
        return None;
    }
    let Snapshot { chips, shelves } = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    if !has_content(&shelves) || chips.iter().any(|chip| chip.selected) {
        return None;
    }
    Some(HomeState { chips, shelves, ..Default::default() })
}

impl App {
    pub(super) fn restore_home(&mut self) {
        let account = if self.spotify_mode {
            let Some(id) = self.backend.spotify_account_id() else { return };
            id
        } else {
            self.backend.ytm_home_id()
        };
        let path = cache_path(self.backend.data_dir(), self.spotify_mode, &account);
        if let Some(home) = load(&path, self.disk_cache.days()) {
            self.home = Some(home);
            self.home_backdrop.refresh(self.home_art_candidates());
        }
    }
}

pub(super) fn save(backend: &Backend, spotify: bool, account: &str, home: &HomeState) {
    if !has_content(&home.shelves) {
        return;
    }
    let path = cache_path(backend.data_dir(), spotify, account);
    let snapshot = Snapshot { chips: home.chips.clone(), shelves: home.shelves.clone() };
    backend.spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(error) = store(&path, &snapshot) {
                log::debug!("Couldn't cache Home: {error}");
            }
        }).await;
    });
}

fn store(path: &Path, snapshot: &Snapshot) -> io::Result<()> {
    let bytes = serde_json::to_vec(snapshot)?;
    if bytes.len() > MAX_BYTES {
        return Ok(());
    }
    // Leave the previous feed intact if writing fails or Dawn FM quits mid-write.
    fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!("{}.part", std::process::id()));
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = file.write_all(&bytes);
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Resp;
    use crate::model::{Card, Target, Thumb};
    use crate::ui::{Action, pages};
    use crate::webmusic::Session;
    use crate::ytm::HomePage;

    fn snapshot() -> Snapshot {
        let album = Card {
            title: "Cached album".into(),
            subtitle: "An artist".into(),
            thumbs: vec![Thumb { url: "https://example.invalid/cover".into(), width: 360, height: 360 }],
            target: Target::Album("album-id".into()),
            round: false,
            links: vec![],
        };
        Snapshot {
            chips: vec![Chip { title: "Focus".into(), params: Some("focus".into()), selected: false }],
            shelves: vec![Shelf {
                title: "Last visit".into(),
                strapline: None,
                strap_thumb: None,
                kind: ShelfKind::Cards(vec![album]),
            }],
        }
    }

    #[test]
    fn first_frame_has_albums_and_late_refresh_respects_mood() {
        let root = std::env::temp_dir().join(format!("dawnfm-home-start-{}", std::process::id()));
        let path = cache_path(&root, false, "guest");
        let saved = snapshot();
        store(&path, &saved).unwrap();
        let mut app = App::mock_headless_in(root.clone());
        let ctx = egui::Context::default();
        assert!(app.home_loading);
        let home = app.home.as_ref().unwrap();
        assert_eq!(home.shelves, saved.shelves);
        assert_eq!(home.chips, saved.chips);
        assert!(home.continuation.is_none() && home.feedback.is_empty());
        let mut out = ctx.run_ui(Default::default(), |ui| pages::page(&mut app, ui, 0.0));
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "Cached album")));

        let (tx, rx) = crossbeam_channel::unbounded();
        app.ch.resp_rx = rx;
        let response = |params, shelves| Resp::Home {
            account: "guest".into(),
            params,
            page: HomePage { chips: vec![], shelves, continuation: None, feedback: Default::default() },
        };
        tx.send(response(None, vec![])).unwrap();
        app.pump(&ctx, 1.0);
        assert!(!app.home_loading);
        assert_eq!(app.home.as_ref().unwrap().shelves, saved.shelves);
        app.home_loading = true;
        tx.send(Resp::Error("Loading home failed: connection interrupted".into())).unwrap();
        app.pump(&ctx, 2.0);
        assert_eq!(app.home.as_ref().unwrap().shelves, saved.shelves);
        let visit = app.page_visit;
        app.refresh();
        assert!(app.home_loading && !app.scroll_top);
        assert_eq!(app.page_visit, visit);

        app.apply(Action::HomeChip(Some("focus".into())));
        tx.send(response(None, saved.shelves.clone())).unwrap();
        app.pump(&ctx, 3.0);
        assert!(app.home_loading);
        let mut mood = snapshot();
        mood.shelves[0].title = "Focus music".into();
        tx.send(response(Some("focus".into()), mood.shelves)).unwrap();
        app.pump(&ctx, 4.0);
        assert_eq!(app.home.as_ref().unwrap().shelves[0].title, "Focus music");
        assert_eq!(load(&path, 30).unwrap().shelves, saved.shelves);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn snapshots_are_isolated_and_survive_routine_cookie_updates() {
        let root = Path::new("profile");
        let session = Session::new("SAPISID=first; SIDCC=old".into(), 0, None);
        let path = |s: &Session| cache_path(root, false, &s.home_cache_id());
        let first = path(&session);
        assert!(crate::images::is_thumbnail(&first));
        assert_eq!(first, path(&session.updated(["SIDCC=new; Domain=.youtube.com"]).unwrap()));
        assert_ne!(first, path(&session.on_channel(Some("brand".into()))));
        assert_ne!(first, path(&Session::new(session.cookie.clone(), 1, None)));
        assert_ne!(first, path(&Session::new("SAPISID=other".into(), 0, None)));
        assert_ne!(first, cache_path(root, false, "guest"));
        assert_ne!(first, cache_path(root, true, &session.home_cache_id()));
        assert_ne!(cache_path(root, true, "one"), cache_path(root, true, "two"));
    }

    #[test]
    fn missing_expired_and_damaged_snapshots_are_cache_misses() {
        let root = std::env::temp_dir().join(format!("dawnfm-home-read-{}", std::process::id()));
        let path = cache_path(&root, true, "listener");
        assert!(load(&path, 0).is_none());
        store(&path, &snapshot()).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() - Duration::from_secs(172_800)).unwrap();
        assert!(load(&path, 1).is_none());
        assert!(load(&path, 0).is_some());
        file.set_len(MAX_BYTES as u64 + 1).unwrap();
        drop(file);
        assert!(load(&path, 0).is_none());
        fs::write(&path, b"{").unwrap();
        assert!(load(&path, 0).is_none());
        let _ = fs::remove_dir_all(root);
    }
}
