//! Keep the displayed gradient until another usable cover is ready.

use std::path::{Path, PathBuf};

use egui::{Color32, load::BytesPoll};
use tokio::sync::oneshot;

use super::{App, is_blue_hue};
use crate::art::{self, Art};

const STARTUP: &str = "spotify:home-backdrop";
const PIXELS: usize = (art::SIZE * art::SIZE * 4) as usize;

#[derive(Default)]
pub(super) struct Backdrop {
    pub(super) current: Option<String>,
    pub(super) previous: Option<(String, f64)>,
    cache: Option<PathBuf>,
    candidates: Vec<(String, String)>,
    decoding: Option<(String, oneshot::Receiver<Option<Art>>)>,
    fallback: Option<String>,
}

impl Backdrop {
    pub(super) fn refresh(&mut self, candidates: Vec<(String, String)>) {
        self.candidates = candidates;
        self.decoding = None;
        self.fallback = None;
    }
}

// Store only the two colors and the 64x64 blur. The thumbnail cache supplies
// account-specific filenames, expiry, a size budget and manual clearing.
fn cache_path(root: &Path, account: &str) -> PathBuf {
    crate::images::disk_path(&root.join("thumbs"), &format!("spotify:home-blur:v1:{account}"))
}

fn encode(dominant: Color32, accent: Color32, rgba: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(10 + PIXELS);
    bytes.extend_from_slice(b"DFM1");
    bytes.extend_from_slice(&dominant.to_array()[..3]);
    bytes.extend_from_slice(&accent.to_array()[..3]);
    bytes.extend_from_slice(rgba);
    bytes
}

fn load(path: &Path) -> Option<(Color32, Color32, Vec<u8>)> {
    if std::fs::metadata(path).ok()?.len() != (10 + PIXELS) as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let [b'D', b'F', b'M', b'1', r, g, b, x, y, z, rgba @ ..] = bytes.as_slice() else { return None };
    let dominant = Color32::from_rgb(*r, *g, *b);
    if rgba.len() != PIXELS || is_blue_hue(dominant) {
        return None;
    }
    Some((dominant, Color32::from_rgb(*x, *y, *z), rgba.to_vec()))
}

impl App {
    pub(super) fn reset_home_backdrop(&mut self) {
        self.home_backdrop = Backdrop::default();
        if !self.spotify_mode {
            return;
        }
        let cache = self.backend.spotify_account_id().map(|account| cache_path(self.backend.data_dir(), &account));
        self.restore_spotify_backdrop(cache);
    }

    fn restore_spotify_backdrop(&mut self, cache: Option<PathBuf>) {
        self.home_backdrop.cache = cache;
        let (dominant, accent, rgba) = self.home_backdrop.cache.as_deref().and_then(load).unwrap_or_else(|| {
            let art = art::idle();
            (art.dominant, art.accent, art.rgba)
        });
        self.art_colors.insert(STARTUP.into(), dominant);
        self.art_accents.insert(STARTUP.into(), accent);
        self.art_blurs.insert(STARTUP.into(), rgba);
        self.art_blur_tex.remove(STARTUP);
        self.home_backdrop.current = Some(STARTUP.into());
    }

    pub(super) fn request_home_art(&mut self, ctx: &egui::Context, now: f64) {
        if let Some((key, mut rx)) = self.home_backdrop.decoding.take() {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => {
                    self.home_backdrop.decoding = Some((key, rx));
                    return;
                }
                Ok(Some(art)) => {
                    self.art_colors.insert(key.clone(), art.dominant);
                    self.art_accents.insert(key.clone(), art.accent);
                    self.art_blurs.insert(key, art.rgba);
                }
                _ => self.home_backdrop.candidates.retain(|(k, _)| k != &key),
            }
        }

        // Share pending requests and cached bytes with visible thumbnails. Let
        // one more cover progress if the first is slow, decoding one at a time.
        let mut pending = 0;
        while let Some((key, url)) = self.home_backdrop.candidates.get(pending) {
            if self.art_blurs.contains_key(key) {
                let key = key.clone();
                if self.is_vibrant_art(&key) {
                    self.show_home_art(key, now);
                    return;
                }
                if self.art_colors.get(&key).is_some_and(|&c| !is_blue_hue(c)) {
                    self.home_backdrop.fallback.get_or_insert(key);
                }
            } else {
                match ctx.try_load_bytes(&crate::model::sized(url, 2 * art::SIZE)) {
                    Ok(BytesPoll::Pending { .. }) => {
                        pending += 1;
                        if pending == 2 {
                            return;
                        }
                        continue;
                    }
                    Ok(BytesPoll::Ready { bytes, .. }) => {
                        let (tx, rx) = oneshot::channel();
                        self.home_backdrop.decoding = Some((key.clone(), rx));
                        let ctx = ctx.clone();
                        self.backend.spawn(async move {
                            let art = tokio::task::spawn_blocking(move || art::process(bytes.as_ref()).ok()).await;
                            let _ = tx.send(art.ok().flatten());
                            ctx.request_repaint();
                        });
                        return;
                    }
                    Err(_) => {} // Skip failed covers until the next feed refresh.
                }
            }
            self.home_backdrop.candidates.remove(pending);
        }
        if pending == 0 && let Some(key) = self.home_backdrop.fallback.take() {
            self.show_home_art(key, now);
        }
    }

    fn show_home_art(&mut self, key: String, now: f64) {
        self.home_backdrop.candidates.clear();
        self.home_backdrop.fallback = None;
        let old = self.home_backdrop.current.replace(key.clone());
        if old.as_ref() == Some(&key) {
            return;
        }
        let rgba = &self.art_blurs[&key];
        if let Some(old) = old {
            if self.art_blurs.get(&old) != Some(rgba) {
                self.home_backdrop.previous = Some((old, now));
            }
        } else {
            self.art_loaded_at.insert(key.clone(), now);
        }
        if let Some(path) = self.home_backdrop.cache.clone() {
            let bytes = encode(self.art_colors[&key], self.art_accents[&key], rgba);
            let generation = crate::downloads::cache_generation();
            self.backend.spawn(async move {
                crate::downloads::write_cache(generation, &path, &bytes);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_frame_paints_spotify_home_offline_unless_disabled() {
        for enabled in [true, false] {
            let mut app = App::mock_headless();
            app.spotify_mode = true;
            app.home_gradient = enabled;
            app.reset_home_backdrop();
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let area = ui.max_rect();
                app.paint_page_backdrop(&ctx, ui.painter(), area, area, 0.0);
            });
            let drawn = output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Mesh(m)
                if app.art_blur_tex.get(STARTUP).is_some_and(|tex| tex.id() == m.texture_id)
                    && m.vertices.iter().any(|v| v.color.a() > 0)));
            output.textures_delta.clear();
            assert_eq!(drawn, enabled);
        }
    }

    #[test]
    fn spotify_restores_an_account_specific_blur_before_home_arrives() {
        let mut app = App::mock_headless();
        app.spotify_mode = true;
        let root = app.backend.data_dir();
        let path = cache_path(root, "listener-one");
        assert_ne!(path, cache_path(root, "listener-two"));
        assert!(crate::images::is_thumbnail(&path));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let color = Color32::from_rgb(165, 63, 20);
        let rgba = [165, 63, 20, 255].repeat(PIXELS / 4);
        let bytes = encode(color, Color32::GOLD, &rgba);
        std::fs::write(&path, &bytes).unwrap();
        app.restore_spotify_backdrop(Some(path.clone()));
        assert_eq!(app.home_backdrop.current.as_deref(), Some(STARTUP));
        assert_eq!(app.art_blurs[STARTUP], rgba);
        assert_eq!(app.art_colors[STARTUP], color);
        assert_eq!(app.art_accents[STARTUP], Color32::GOLD);
        assert!(!app.art_loaded_at.contains_key(STARTUP));

        std::fs::write(&path, &bytes[..16]).unwrap();
        app.restore_spotify_backdrop(Some(path.clone()));
        assert_eq!(app.art_blurs[STARTUP], art::idle().rgba);
        std::fs::remove_file(path).unwrap();
        app.spotify_mode = false;
        app.reset_home_backdrop();
        assert!(app.home_backdrop.current.is_none());
        assert!(app.home_backdrop.cache.is_none());
    }

    #[test]
    fn failed_covers_keep_the_gradient_until_a_replacement_is_ready() {
        let mut app = App::mock_headless();
        app.spotify_mode = true;
        app.reset_home_backdrop();
        let ctx = egui::Context::default();
        let candidate = |name: &str| (name.to_owned(), format!("unavailable://{name}"));
        app.home_backdrop.refresh(vec![candidate("missing")]);
        app.request_home_art(&ctx, 1.0);
        assert!(app.home_backdrop.candidates.is_empty());
        assert_eq!(app.home_backdrop.current.as_deref(), Some(STARTUP));

        app.home_backdrop.refresh(vec![candidate("corrupt"), candidate("fresh")]);
        let (tx, rx) = oneshot::channel();
        app.home_backdrop.decoding = Some(("corrupt".into(), rx));
        app.request_home_art(&ctx, 2.0);
        assert!(app.home_backdrop.previous.is_none());
        assert_eq!(app.home_backdrop.current.as_deref(), Some(STARTUP));
        tx.send(None).ok().unwrap();
        app.art_blurs.insert("fresh".into(), [155, 30, 20, 255].repeat(PIXELS / 4));
        app.art_colors.insert("fresh".into(), Color32::from_rgb(155, 30, 20));
        app.request_home_art(&ctx, 3.0);
        assert_eq!(app.home_backdrop.current.as_deref(), Some("fresh"));
        assert_eq!(app.home_backdrop.previous, Some((STARTUP.into(), 3.0)));
        app.home_backdrop.refresh(vec![candidate("fresh")]);
        app.request_home_art(&ctx, 3.2);
        assert_eq!(app.home_backdrop.previous, Some((STARTUP.into(), 3.0)));
    }
}
