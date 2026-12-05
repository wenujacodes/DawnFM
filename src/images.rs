//! egui loaders for `https://` thumbnails: the download (on the backend runtime), and
//! the textures made from them, kept under a memory budget.
//!
//! Reusing the backend's reqwest client avoids a second HTTP/TLS stack in the binary.

use crate::sync::MutexExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::load::{Bytes, BytesLoadResult, BytesLoader, BytesPoll, ImagePoll, LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
use egui::{TextureHandle, TextureOptions, Vec2};

use crate::backend::Backend;

/// A failed download is tried again when it's next needed after this long.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// Thumbnails up to this size are also kept on disk, so the next launch shows them at
/// once (the account picture, playlist covers, the home feed).
const DISK_MAX_FILE: usize = 4 * 1024 * 1024;
/// The disk cache is trimmed to this, oldest first, at launch.
const DISK_BUDGET: u64 = 256 * 1024 * 1024;
/// Maximum number of raw image byte entries kept in memory cache.
pub const HTTP_CACHE_MAX_ENTRIES: usize = 40;
/// Maximum bytes of raw image data kept in memory cache.
pub const HTTP_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Keep textures warm across brief periods when a different native viewport is active.
/// Egui's pass index advances for every viewport, so it is not a reliable measure of
/// how recently an image was used by the main window.
const TEXTURE_EVICTION_GRACE: Duration = Duration::from_secs(5);
const TEXTURE_IDLE_TTL: Duration = Duration::from_secs(30);

enum Entry {
    Pending,
    Ready(Arc<[u8]>, Option<String>),
    Failed(String, Instant),
}

struct CacheEntry {
    entry: Entry,
    last_used: Instant,
}

impl CacheEntry {
    fn byte_size(&self) -> usize {
        match &self.entry {
            Entry::Ready(b, _) => b.len(),
            _ => 0,
        }
    }
}

fn trim_cache(cache: &mut HashMap<String, CacheEntry>) {
    let mut total_bytes: usize = cache.values().map(|e| e.byte_size()).sum();
    if cache.len() <= HTTP_CACHE_MAX_ENTRIES && total_bytes <= HTTP_CACHE_MAX_BYTES {
        return;
    }
    // Collect candidates for eviction, oldest first (excluding in-flight requests).
    let mut candidates: Vec<(Instant, String)> = cache
        .iter()
        .filter(|(_, e)| !matches!(e.entry, Entry::Pending))
        .map(|(k, e)| (e.last_used, k.clone()))
        .collect();
    candidates.sort_unstable_by_key(|&(t, _)| t);

    for (_, uri) in candidates {
        if cache.len() <= HTTP_CACHE_MAX_ENTRIES && total_bytes <= HTTP_CACHE_MAX_BYTES {
            break;
        }
        if let Some(removed) = cache.remove(&uri) {
            total_bytes = total_bytes.saturating_sub(removed.byte_size());
        }
    }
}

fn is_http(uri: &str) -> bool {
    uri.starts_with("https://") || uri.starts_with("http://")
}

pub struct HttpImages {
    backend: Backend,
    cache: Arc<Mutex<HashMap<String, CacheEntry>>>,
    dir: std::path::PathBuf,
}

impl HttpImages {
    pub fn new(backend: Backend) -> Self {
        let dir = backend.data_dir().join("thumbs");
        let _ = std::fs::create_dir_all(&dir);
        trim(&dir);
        Self { backend, cache: Default::default(), dir }
    }

    /// Prunes ready raw byte entries from memory (already cached on disk or GPU).
    pub fn prune_unseen(&self) {
        let mut cache = self.cache.lock_unpoisoned();
        cache.retain(|_, e| matches!(e.entry, Entry::Pending));
    }
}

/// Prefetch thumbnail URLs in parallel and cache them to disk so they are immediately available.
pub fn prefetch_thumbs(backend: &Backend, urls: Vec<String>) {
    if urls.is_empty() {
        return;
    }
    let mut unique = Vec::with_capacity(urls.len());
    let mut seen = std::collections::HashSet::with_capacity(urls.len());
    for url in urls {
        if seen.insert(url.clone()) {
            unique.push(url);
        }
    }
    let dir = backend.data_dir().join("thumbs");
    let http = backend.http();
    let wake_backend = backend.clone();
    backend.spawn(async move {
        let sem = Arc::new(tokio::sync::Semaphore::new(12));
        let mut handles = Vec::with_capacity(unique.len());
        for url in unique {
            let file = disk_path(&dir, &url);
            if file.exists() {
                continue;
            }
            let sem = sem.clone();
            let http = http.clone();
            handles.push(tokio::spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else { return false };
                if file.exists() {
                    return false;
                }
                if let Ok(resp) = http.get(&url).send().await
                    && let Ok(resp) = resp.error_for_status()
                    && let Ok(bytes) = resp.bytes().await
                    && bytes.len() <= DISK_MAX_FILE
                {
                    return std::fs::write(&file, &bytes).is_ok();
                }
                false
            }));
        }
        let mut wrote_any = false;
        for h in handles {
            if let Ok(true) = h.await {
                wrote_any = true;
            }
        }
        if wrote_any {
            wake_backend.wake();
        }
    });
}

/// Where `uri` is kept on disk. Thumbnail URLs change when the picture does.
fn disk_path(dir: &std::path::Path, uri: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut h);
    dir.join(format!("{:016x}", h.finish()))
}

/// Keep the disk cache under its budget, dropping the least recently used files.
fn trim(dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = rd
        .flatten()
        .filter_map(|f| {
            let m = f.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), f.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, len, path) in files {
        if total <= DISK_BUDGET {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= len;
        }
    }
}

impl BytesLoader for HttpImages {
    fn id(&self) -> &str {
        egui::generate_loader_id!(HttpImages)
    }

    fn load(&self, _ctx: &egui::Context, uri: &str) -> BytesLoadResult {
        if !is_http(uri) {
            return Err(LoadError::NotSupported);
        }
        let mut cache = self.cache.lock_unpoisoned();
        if let Some(item) = cache.get_mut(uri) {
            item.last_used = Instant::now();
            match &item.entry {
                Entry::Ready(bytes, mime) => {
                    return Ok(BytesPoll::Ready {
                        size: None,
                        bytes: Bytes::Shared(bytes.clone()),
                        mime: mime.clone(),
                    });
                }
                Entry::Pending => return Ok(BytesPoll::Pending { size: None }),
                Entry::Failed(e, at) if at.elapsed() < RETRY_AFTER => return Err(LoadError::Loading(e.clone())),
                Entry::Failed(..) => {}
            }
        }
        let file = disk_path(&self.dir, uri);
        if let Ok(bytes) = std::fs::read(&file) {
            let shared: Arc<[u8]> = Arc::from(bytes);
            cache.insert(
                uri.to_owned(),
                CacheEntry {
                    entry: Entry::Ready(shared.clone(), None),
                    last_used: Instant::now(),
                },
            );
            trim_cache(&mut cache);
            let file_clone = file.clone();
            self.backend.spawn(async move {
                let _ = std::fs::File::options().write(true).open(&file_clone).and_then(|f| f.set_modified(std::time::SystemTime::now()));
            });
            return Ok(BytesPoll::Ready {
                size: None,
                bytes: Bytes::Shared(shared),
                mime: None,
            });
        }

        cache.insert(
            uri.to_owned(),
            CacheEntry {
                entry: Entry::Pending,
                last_used: Instant::now(),
            },
        );
        trim_cache(&mut cache);
        drop(cache);

        let (http, cache, uri, backend) =
            (self.backend.http(), self.cache.clone(), uri.to_owned(), self.backend.clone());
        self.backend.spawn(async move {
            let res = async {
                let resp = http.get(&uri).send().await?.error_for_status()?;
                let mime = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                Ok::<_, reqwest::Error>((resp.bytes().await?, mime))
            }
            .await;
            let entry = match res {
                Ok((bytes, mime)) => {
                    if bytes.len() <= DISK_MAX_FILE {
                        let _ = std::fs::write(&file, &bytes);
                    }
                    Entry::Ready(Arc::from(&bytes[..]), mime)
                }
                Err(e) => Entry::Failed(e.to_string(), Instant::now()),
            };
            // Only store if not forgotten while in flight.
            let mut cache = cache.lock_unpoisoned();
            if let Some(slot) = cache.get_mut(&uri) {
                slot.entry = entry;
                slot.last_used = Instant::now();
                trim_cache(&mut cache);
            }
            drop(cache);
            backend.wake();
        });
        Ok(BytesPoll::Pending { size: None })
    }

    fn forget(&self, uri: &str) {
        self.cache.lock_unpoisoned().remove(uri);
    }

    fn forget_all(&self) {
        self.cache.lock_unpoisoned().clear();
    }

    fn byte_size(&self) -> usize {
        self.cache
            .lock_unpoisoned()
            .values()
            .map(|e| e.byte_size())
            .sum()
    }

    fn has_pending(&self) -> bool {
        self.cache.lock_unpoisoned().values().any(|e| matches!(e.entry, Entry::Pending))
    }
}

/// GPU memory the thumbnails may keep before the least recently drawn are dropped.
pub const TEXTURE_BUDGET: usize = 36 * 1024 * 1024;

struct Texture {
    reflection: [egui::Color32; 16],
    reflection_texture: Option<TextureHandle>,
    handle: TextureHandle,
    options: TextureOptions,
    size: Vec2,
    last_used: Instant,
}

#[derive(Default)]
struct TextureState {
    cache: HashMap<String, Texture>,
    pinned: bool,
}

/// Texture loader for `https://` images (and bundled previews). Unlike egui's default one it drops the
/// downloaded and decoded copies once the texture exists (only the GPU copy is
/// needed), and it keeps the textures under [`TEXTURE_BUDGET`] by evicting the ones
/// not drawn for longest, so browsing for hours doesn't grow without bound and nothing
/// on screen is ever thrown away.
#[derive(Default)]
pub struct Textures {
    state: Mutex<TextureState>,
}

impl TextureLoader for Textures {
    fn id(&self) -> &str {
        egui::generate_loader_id!(Textures)
    }

    fn load(&self, ctx: &egui::Context, uri: &str, options: TextureOptions, size_hint: SizeHint) -> TextureLoadResult {
        // Also the bundled theme covers and icon previews: egui's own loader would keep
        // each one decoded, as well as its texture, until the app closes.
        if !is_http(uri) && !uri.starts_with("bytes://theme-cover/") && !uri.starts_with("bytes://app-icon/") {
            return Err(LoadError::NotSupported);
        }
        {
            let mut state = self.state.lock_unpoisoned();
            if let Some(t) = state.cache.get_mut(uri).filter(|t| t.options == options) {
                t.last_used = Instant::now();
                return Ok(TexturePoll::Ready { texture: SizedTexture::new(t.handle.id(), t.size) });
            }
        }
        match ctx.try_load_image(uri, size_hint)? {
            ImagePoll::Pending { size } => Ok(TexturePoll::Pending { size }),
            ImagePoll::Ready { image } => {
                let size = image.source_size;
                // A small box-filtered copy keeps shelf reflections soft at any UI scale.
                let reflection = std::array::from_fn(|cell| {
                    let mut rgb = [0u32; 3];
                    for y in 0..4 {
                        for x in 0..4 {
                            let col = (cell % 4 * 8 + 2 * x + 1) * image.size[0] / 32;
                            let row = (cell / 4 * 8 + 2 * y + 1) * image.size[1] / 32;
                            let pixel = image[(col, row)];
                            rgb[0] += u32::from(pixel.r());
                            rgb[1] += u32::from(pixel.g());
                            rgb[2] += u32::from(pixel.b());
                        }
                    }
                    egui::Color32::from_rgb((rgb[0]/16) as u8, (rgb[1]/16) as u8, (rgb[2]/16) as u8)
                });
                let handle = ctx.load_texture(uri, image, options);
                let texture = SizedTexture::new(handle.id(), size);
                let loaders = ctx.loaders();
                for l in loaders.bytes.lock().iter() {
                    l.forget(uri);
                }
                for l in loaders.image.lock().iter() {
                    l.forget(uri);
                }
                let mut state = self.state.lock_unpoisoned();
                let last_used = Instant::now();
                state.cache.insert(uri.to_owned(), Texture { handle, options, size, last_used, reflection, reflection_texture: None });
                Ok(TexturePoll::Ready { texture })
            }
        }
    }

    fn forget(&self, uri: &str) {
        self.state.lock_unpoisoned().cache.remove(uri);
    }

    fn forget_all(&self) {
        self.state.lock_unpoisoned().cache.clear();
    }

    fn end_pass(&self, _pass_index: u64) {
        let mut state = self.state.lock_unpoisoned();
        if state.pinned {
            return;
        }
        let mut total = state.cache.values().map(|t| t.handle.byte_size()).sum::<usize>();
        if total <= TEXTURE_BUDGET {
            return;
        }
        // Viewport passes share this cache but not their visible content. Use elapsed
        // time rather than egui's pass count so an open Settings window cannot age out
        // album covers that remain visible in the main window behind it.
        let now = Instant::now();
        let mut old: Vec<(Instant, String)> = state.cache.iter()
            .filter(|(_, t)| now.duration_since(t.last_used) >= TEXTURE_EVICTION_GRACE)
            .map(|(k, t)| (t.last_used, k.clone()))
            .collect();
        old.sort_unstable();
        for (_, uri) in old {
            if total <= TEXTURE_BUDGET * 3 / 4 {
                break;
            }
            if let Some(t) = state.cache.remove(&uri) {
                total -= t.handle.byte_size();
            }
        }
    }

    fn byte_size(&self) -> usize {
        self.state.lock_unpoisoned().cache.values().map(|t| t.handle.byte_size()).sum()
    }
}

impl Textures {
    /// Prunes GPU textures that have not been used recently.
    pub fn prune_unseen(&self) {
        let mut state = self.state.lock_unpoisoned();
        if state.pinned {
            return;
        }
        let now = Instant::now();
        state.cache.retain(|_, t| now.duration_since(t.last_used) < TEXTURE_IDLE_TTL);
    }

    fn set_pinned(&self, pinned: bool) {
        self.state.lock_unpoisoned().pinned = pinned;
    }
}

static TEXTURES: std::sync::OnceLock<Arc<Textures>> = std::sync::OnceLock::new();
static HTTP_IMAGES: std::sync::OnceLock<Arc<HttpImages>> = std::sync::OnceLock::new();

pub fn shelf_reflection(ctx: &egui::Context, uri: &str) -> Option<egui::TextureId> {
    let mut state = TEXTURES.get()?.state.lock_unpoisoned();
    let texture = state.cache.get_mut(uri)?;
    texture.last_used = Instant::now();
    let handle = texture.reflection_texture.get_or_insert_with(|| {
        ctx.load_texture("shelf-reflection", egui::ColorImage::new([4, 4], texture.reflection.to_vec()), TextureOptions::LINEAR)
    });
    Some(handle.id())
}

pub fn register_textures(t: Arc<Textures>) {
    let _ = TEXTURES.set(t);
}

/// Keep artwork in the main window's last rendered frame alive while the separate
/// Settings viewport is open. Its frame loop may outpace the main window and never
/// request those same covers itself.
pub fn pin_textures(pinned: bool) {
    if let Some(textures) = TEXTURES.get() {
        textures.set_pinned(pinned);
    }
}

pub fn register_http_images(h: Arc<HttpImages>) {
    let _ = HTTP_IMAGES.set(h);
}

pub fn prune_image_caches() {
    if let Some(t) = TEXTURES.get() {
        t.prune_unseen();
    }
    if let Some(h) = HTTP_IMAGES.get() {
        h.prune_unseen();
    }
}
