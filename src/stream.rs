//! Parallel, seek-aware HTTP audio buffer.
//!
//! The file is split into fixed blocks fetched by a few concurrent range requests.
//! Workers always claim the first missing block at or after the one a reader is
//! waiting on, so playback start and seeks are served first and the rest fills in
//! around them. A block's bytes can be read as they arrive, so the decoder opens on the
//! first few kilobytes rather than a whole block; reads past them wait for more (or for
//! the download to fail).
//!
//! Several readers may share one buffer (the audio engine opens a second, seekable
//! decoder when the user seeks); the download stops once the last reader is dropped.

use crate::sync::MutexExt;
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use bytes::Bytes;

pub const BLOCK: u64 = 64 * 1024;
const WORKERS: usize = 4;
/// Tries per block before the download gives up, waiting a little longer each time
/// (about half a minute in all): long enough to ride out a dropped connection.
const RETRIES: u32 = 6;
/// A response that delivers nothing for this long is dead; a slow one that keeps
/// delivering is fine, however long the block takes.
const STALL: Duration = Duration::from_secs(10);
/// Allow one prompt retry for a stalled opening range, then use the normal
/// timeout so genuinely slow connections still have time to make progress.
const OPENING_STALL: Duration = Duration::from_secs(2);
/// With no connection at all, a block waits this long for it to come back before the
/// usual tries count, asking again every `OFFLINE_POLL`. Playback carries on from what's
/// buffered and picks up here by itself.
const OFFLINE_LIMIT: Duration = Duration::from_secs(600);
const OFFLINE_POLL: Duration = if cfg!(test) { Duration::from_millis(10) } else { Duration::from_secs(2) };
/// googlevideo occasionally starts rejecting a URL partway through (HTTP 403);
/// a freshly resolved URL for the same video resumes the download.
const MAX_REFRESHES: u32 = 2;
/// A prefetch only fetches this much (~16 s of audio) until playback actually opens it:
/// enough to start at once, without holding a whole extra song in memory.
pub const HEAD_BLOCKS: usize = 8;
const STARTUP_BUFFER_MS: u64 = 4_000;
const FAST_START_MS: u64 = 1_500;
const STARTUP_DEFAULT_BLOCKS: u64 = 2;
/// Files larger than this (about 6 minutes at 256 kbps: long tracks, mixes, albums in
/// one video) aren't kept whole. Each reader keeps a window around where it reads,
/// `AHEAD` blocks forward (about 1.5 minutes at 256 kbps) and `BEHIND` back; the rest is dropped and
/// fetched again if a seek goes back to it.
pub const WINDOWED_FROM: u64 = 12 * 1024 * 1024;
pub const AHEAD: usize = 48;
pub const BEHIND: usize = 16;

/// Resolves a fresh stream URL for the same video.
pub type Refresh = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = anyhow::Result<String>> + Send>> + Send + Sync>;

/// Tells a lost connection from a stream that's refused or broken.
type Online = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// The container and codec a stream carries.
#[derive(Clone, Debug, PartialEq)]
pub enum Format {
    /// AAC in MP4: YouTube's streams, and saved songs.
    Aac,
    /// Opus in WebM: YouTube without Premium, and addons that serve it.
    Opus,
    /// A file rodio opens with a hint and MIME type: FLAC, ALAC, WAV, MP3, Vorbis.
    File { hint: &'static str, mime: Option<String> },
    /// Interleaved signed 16-bit little-endian PCM (decoded in-process, e.g. Atmos).
    Pcm { rate: u32, channels: u16 },
}

impl Format {
    pub fn from_opus(opus: bool) -> Self {
        if opus { Self::Opus } else { Self::Aac }
    }
}

/// How a source takes byte ranges: YouTube's URLs carry them in the query string,
/// addon servers expect the standard `Range` header.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ranging {
    Query,
    Header,
}

struct Inner {
    blocks: Vec<Option<Bytes>>,
    in_flight: Vec<bool>,
    /// What has arrived so far of each block in flight (empty otherwise).
    partial: Vec<Vec<u8>>,
    /// Block a reader most recently needed; workers prioritize from here.
    want: usize,
    error: Option<String>,
    readers: usize,
    /// Set once a reader existed and all were dropped.
    cancelled: bool,
    /// Blocks the workers may fetch; lifted to all of them when a reader opens.
    limit: usize,
    /// Each open reader's id and the block it last read (windowed files keep only
    /// what's near these).
    wants: Vec<(u64, usize)>,
    /// This reader may inspect the buffered header, but never drive the download.
    preview_reader: Option<u64>,
    windowed: bool,
    /// Blocks fetched at least once, and how many: the download counts as finished
    /// once each was, even if a windowed file has dropped some since.
    ever: Vec<bool>,
    fetched: usize,
}

impl Inner {
    /// Whether block `i` belongs in memory now.
    fn in_window(&self, i: usize) -> bool {
        !self.windowed || self.wants.is_empty() || self.wants.iter().any(|&(_, w)| i + BEHIND >= w && i < w + AHEAD)
    }
}

enum Claim {
    Block(usize),
    /// Everything allowed so far is fetched or in flight; wait for the limit to lift.
    Wait,
    Done,
}

pub struct Shared {
    inner: Mutex<Inner>,
    ready: Condvar,
    pub total: u64,
    /// Track length reported by the stream metadata (0 if unknown).
    pub duration_ms: u64,
    /// YouTube's loudness for this stream, in dB above its -14 LUFS target.
    pub loudness_db: Option<f32>,
    pub tempo: Arc<std::sync::OnceLock<Option<f32>>>,
    /// The container and codec this buffer holds.
    pub format: Format,
    /// What the player can say about this stream, when its source reported it (addons).
    pub info: Option<crate::hires::Info>,
    /// Flips to true once the download task has stopped (complete, failed or cancelled).
    done: tokio::sync::watch::Sender<bool>,
    /// Wakes waiting workers: `limit` lifted, a reader moved or left, or cancelled.
    changed: tokio::sync::Notify,
}

impl Shared {
    /// A buffer for `total` bytes. `head_only` (a prefetch) fetches just the start until
    /// a reader opens it.
    pub fn new(total: u64, duration_ms: u64, loudness_db: Option<f32>, format: Format, info: Option<crate::hires::Info>, head_only: bool) -> Arc<Self> {
        let n = total.div_ceil(BLOCK) as usize;
        let limit = if head_only { HEAD_BLOCKS.min(n) } else { n };
        Arc::new(Self {
            inner: Mutex::new(Inner {
                blocks: vec![None; n],
                in_flight: vec![false; n],
                partial: vec![Vec::new(); n],
                want: 0,
                error: None,
                readers: 0,
                cancelled: false,
                limit,
                wants: Vec::new(),
                preview_reader: None,
                windowed: total > WINDOWED_FROM,
                ever: vec![false; n],
                fetched: 0,
            }),
            ready: Condvar::new(),
            total,
            duration_ms,
            loudness_db,
            tempo: Arc::new(std::sync::OnceLock::new()),
            format,
            info,
            done: tokio::sync::watch::Sender::new(false),
            changed: tokio::sync::Notify::new(),
        })
    }

    /// A buffer that already holds the whole file (a downloaded song).
    pub fn from_bytes(data: Vec<u8>, duration_ms: u64, loudness_db: Option<f32>) -> Arc<Self> {
        // Saved songs are AAC (downloads take that stream).
        Self::from_bytes_with_format(data, duration_ms, loudness_db, Format::Aac, None)
    }

    /// A buffer that's already whole, in whatever container it was decoded to.
    pub fn from_bytes_with_format(data: Vec<u8>, duration_ms: u64, loudness_db: Option<f32>, format: Format, info: Option<crate::hires::Info>) -> Arc<Self> {
        let total = data.len() as u64;
        let data = Bytes::from(data);
        let blocks: Vec<Option<Bytes>> =
            (0..total.div_ceil(BLOCK)).map(|i| Some(data.slice(i as usize * BLOCK as usize..((i + 1) * BLOCK).min(total) as usize))).collect();
        let n = blocks.len();
        let shared = Self::new(total, duration_ms, loudness_db, format, info, false);
        {
            let mut inner = shared.inner.lock_unpoisoned();
            inner.blocks = blocks;
            inner.windowed = false;
            inner.ever = vec![true; n];
            inner.fetched = n;
        }
        shared.done.send_replace(true);
        shared
    }

    /// The whole file, once every block has arrived (a download nobody's reading).
    pub fn bytes(&self) -> Option<Vec<u8>> {
        let inner = self.inner.lock_unpoisoned();
        let mut out = Vec::with_capacity(self.total as usize);
        for b in &inner.blocks {
            out.extend_from_slice(b.as_ref()?);
        }
        Some(out)
    }

    /// Every block is in memory: readers never wait and the buffer can be replayed.
    pub fn is_complete(&self) -> bool {
        self.inner.lock_unpoisoned().blocks.iter().all(Option::is_some)
    }

    fn startup_blocks(&self, elapsed: Duration) -> usize {
        // Start with a smaller cushion only when it arrived at least twice as
        // fast as real time. Slow and unknown-rate streams keep the full buffer.
        let ms = if elapsed <= Duration::from_millis(FAST_START_MS / 2) { FAST_START_MS } else { STARTUP_BUFFER_MS };
        let bytes = self.total.saturating_mul(ms).checked_div(self.duration_ms)
            .unwrap_or(STARTUP_DEFAULT_BLOCKS * BLOCK);
        bytes.div_ceil(BLOCK).clamp(1, HEAD_BLOCKS as u64) as usize
    }

    /// Wait for a contiguous head before starting playback from the beginning.
    /// Only completed blocks count, since a partial block can be discarded on retry.
    pub(crate) fn wait_for_startup(&self, mut still_wanted: impl FnMut() -> bool) -> io::Result<()> {
        let started = std::time::Instant::now();
        let mut inner = self.inner.lock_unpoisoned();
        loop {
            if !still_wanted() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "playback superseded"));
            }
            let blocks = self.startup_blocks(started.elapsed()).min(inner.blocks.len());
            if inner.blocks[..blocks].iter().all(Option::is_some) {
                return Ok(());
            }
            if inner.cancelled {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "download cancelled"));
            }
            if let Some(error) = &inner.error {
                return Err(io::Error::other(error.clone()));
            }
            // A track change can happen while the connection isn't delivering bytes.
            inner = self.ready.wait_timeout(inner, Duration::from_millis(100)).unwrap().0;
        }
    }

    /// Bytes received so far (complete + partial blocks) and the expected total size, if known.
    pub fn download_bytes(&self) -> (u64, Option<u64>) {
        let inner = self.inner.lock_unpoisoned();
        let complete: u64 = inner.blocks.iter().flatten().map(|block| block.len() as u64).sum();
        let partial: u64 = inner.partial.iter().map(|block| block.len() as u64).sum();
        let received = complete + partial;
        let received = if self.total > 0 { received.min(self.total) } else { received };
        (received, (self.total > 0).then_some(self.total))
    }

    /// Fraction received by a standalone download, including partial blocks.
    pub fn download_fraction(&self) -> Option<f32> {
        let (received, total) = self.download_bytes();
        total.map(|total| (received as f32 / total as f32).min(1.0))
    }

    /// Wait until the download stops, however it ends.
    pub async fn finished(&self) {
        let _ = self.done.subscribe().wait_for(|d| *d).await;
    }

    /// A windowed stream may have downloaded every block once, then sought back
    /// into a region that needs to be fetched again.
    pub(crate) fn buffered_to_end(&self) -> bool {
        let inner = self.inner.lock_unpoisoned();
        let first = inner.wants.iter().map(|&(_, block)| block).min().unwrap_or(0);
        inner.error.is_none() && inner.blocks.get(first..).is_some_and(|tail| tail.iter().all(Option::is_some))
    }

    pub(crate) async fn head_ready(&self) -> bool {
        loop {
            let changed = self.changed.notified();
            {
                let inner = self.inner.lock_unpoisoned();
                if inner.cancelled || inner.error.is_some() {
                    return false;
                }
                if inner.blocks.iter().take(HEAD_BLOCKS).all(Option::is_some) {
                    return true;
                }
            }
            changed.await;
        }
    }

    pub(crate) fn activate_preview(&self) {
        let mut inner = self.inner.lock_unpoisoned();
        inner.preview_reader = None;
        inner.limit = inner.blocks.len();
        self.changed.notify_waiters();
    }

    // Don't start a whole-file transfer for a speculative, head-only request.
    async fn allow_whole(&self) -> bool {
        loop {
            let changed = self.changed.notified();
            {
                let inner = self.inner.lock_unpoisoned();
                if inner.cancelled {
                    return false;
                }
                if inner.limit > HEAD_BLOCKS || inner.limit == inner.blocks.len() {
                    return true;
                }
            }
            changed.await;
        }
    }

    /// Why the download stopped early, if it failed.
    pub fn error(&self) -> Option<String> {
        self.inner.lock_unpoisoned().error.clone()
    }

    /// Stop downloading (e.g. a prefetch that was superseded).
    pub fn cancel(&self) {
        self.inner.lock_unpoisoned().cancelled = true;
        self.ready.notify_all();
        self.changed.notify_waiters();
    }

    /// Let a prefetch fetch past its head: the whole file, or for one too large to keep
    /// whole, as much as a reader would hold ahead.
    pub fn fetch_ahead(&self) {
        {
            let mut inner = self.inner.lock_unpoisoned();
            let n = inner.blocks.len();
            let ahead = if inner.windowed { AHEAD.min(n) } else { n };
            inner.limit = inner.limit.max(ahead);
        }
        self.changed.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.lock_unpoisoned().cancelled
    }

    fn claim(&self) -> Claim {
        let mut inner = self.inner.lock_unpoisoned();
        if inner.cancelled || inner.error.is_some() {
            return Claim::Done;
        }
        let n = inner.blocks.len();
        let start = inner.want.min(n.saturating_sub(1));
        let mut missing = false;
        for i in (start..n).chain(0..start) {
            if inner.blocks[i].is_some() || inner.in_flight[i] {
                continue;
            }
            missing = true;
            if i < inner.limit && inner.in_window(i) {
                inner.in_flight[i] = true;
                return Claim::Block(i);
            }
        }
        // A windowed file may need dropped blocks again while it's being read.
        if missing || (inner.windowed && inner.readers > 0) { Claim::Wait } else { Claim::Done }
    }

    /// The start of block `idx` arriving: readers may take it already.
    pub fn grow(&self, idx: usize, chunk: &[u8]) {
        let mut inner = self.inner.lock_unpoisoned();
        let p = &mut inner.partial[idx];
        if p.capacity() == 0 {
            p.reserve_exact(BLOCK as usize);
        }
        p.extend_from_slice(chunk);
        self.ready.notify_all();
    }

    /// Block `idx` starts over (a retry fetches it from its start again).
    pub fn restart(&self, idx: usize) {
        self.inner.lock_unpoisoned().partial[idx].clear();
    }

    /// Block `idx` has fully arrived through `grow`.
    pub fn complete(&self, idx: usize) {
        let data = std::mem::take(&mut self.inner.lock_unpoisoned().partial[idx]);
        self.put(idx, Bytes::from(data));
    }

    pub fn put(&self, idx: usize, data: Bytes) {
        let mut inner = self.inner.lock_unpoisoned();
        inner.blocks[idx] = Some(data);
        if idx < HEAD_BLOCKS {
            self.changed.notify_waiters();
        }
        inner.in_flight[idx] = false;
        inner.partial[idx] = Vec::new();
        if !std::mem::replace(&mut inner.ever[idx], true) {
            inner.fetched += 1;
            if inner.fetched == inner.blocks.len() {
                self.done.send_replace(true);
            }
        }
        if inner.windowed && !inner.wants.is_empty() {
            for i in 0..inner.blocks.len() {
                if inner.blocks[i].is_some() && !inner.in_window(i) {
                    inner.blocks[i] = None;
                }
            }
        }
        self.ready.notify_all();
    }

    pub fn is_block_present(&self, idx: usize) -> bool {
        let inner = self.inner.lock_unpoisoned();
        inner.blocks.get(idx).map_or(false, |b| b.is_some())
    }

    pub fn block_count(&self) -> usize {
        self.inner.lock_unpoisoned().blocks.len()
    }

    pub fn is_windowed(&self) -> bool {
        self.inner.lock_unpoisoned().windowed
    }

    pub fn fetched_count(&self) -> usize {
        self.inner.lock_unpoisoned().fetched
    }

    pub fn in_flight_count(&self) -> usize {
        self.inner.lock_unpoisoned().in_flight.iter().filter(|&&f| f).count()
    }

    pub fn limit(&self) -> usize {
        self.inner.lock_unpoisoned().limit
    }

    fn fail(&self, err: String) {
        log::error!("download failed: {err}");
        FAIL_FROM.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
        self.inner.lock_unpoisoned().error = Some(err);
        self.ready.notify_all();
        self.changed.notify_waiters();
    }

    fn range(&self, idx: usize) -> (u64, u64) {
        let start = idx as u64 * BLOCK;
        (start, (start + BLOCK).min(self.total) - 1)
    }
}

/// The current URL plus how many times it has been replaced.
struct UrlSlot {
    url: tokio::sync::Mutex<(String, u32)>,
    refresh: Option<Refresh>,
}

impl UrlSlot {
    /// Replace the URL if `seen` is still current; returns false when out of refreshes.
    async fn renew(&self, seen: u32) -> bool {
        let mut slot = self.url.lock().await;
        if slot.1 != seen {
            return true; // another worker already refreshed it
        }
        let Some(refresh) = self.refresh.as_ref().filter(|_| slot.1 < MAX_REFRESHES) else { return false };
        match refresh().await {
            Ok(url) => {
                log::info!("stream URL refreshed (attempt {})", slot.1 + 1);
                *slot = (url, slot.1 + 1);
                true
            }
            Err(e) => {
                log::warn!("stream URL refresh failed: {e:#}");
                false
            }
        }
    }
}

/// Download into `shared` with parallel range requests; returns when complete,
/// failed, or every reader was dropped.
pub async fn download(http: reqwest::Client, url: String, ua: String, shared: Arc<Shared>, refresh: Option<Refresh>, ranging: Ranging) {
    download_with(http, url, ua, shared, refresh, ranging, Arc::new(|| Box::pin(crate::proxy::online()))).await;
}

async fn download_with(http: reqwest::Client, url: String, ua: String, shared: Arc<Shared>, refresh: Option<Refresh>, ranging: Ranging, online: Online) {
    // Addon servers may ignore ranges and answer 200 with the whole file: then one
    // sequential download fills the buffer, rather than every worker pulling the file.
    if ranging == Ranging::Header && !ranges_supported(&http, &url, &ua).await {
        if shared.allow_whole().await {
            download_whole(&http, url, ua, shared, online).await;
        }
        return;
    }
    let slot = Arc::new(UrlSlot { url: tokio::sync::Mutex::new((url, 0)), refresh });
    let active_trial: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..WORKERS {
        let (http, ua, shared, slot, active_trial, online) = (http.clone(), ua.clone(), shared.clone(), slot.clone(), active_trial.clone(), online.clone());
        set.spawn(async move {
            loop {
                // Registered before claiming, so a change in between isn't missed.
                let changed = shared.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                let idx = match shared.claim() {
                    Claim::Block(idx) => idx,
                    Claim::Wait => {
                        changed.await;
                        continue;
                    }
                    Claim::Done => break,
                };
                let (a, b) = shared.range(idx);
                let mut attempt = 0;
                let mut fast_retry = idx < HEAD_BLOCKS && ranging == Ranging::Query;
                let mut outage = Outage::default();
                loop {
                    if shared.inner.lock_unpoisoned().cancelled {
                        return;
                    }
                    shared.restart(idx);
                    let (url, version) = slot.url.lock().await.clone();
                    // A refreshed URL or retry uses the current shared client (a proxy,
                    // VPN exit, or IPv4 trial may have switched since the stream started).
                    let client = if version > 0 || attempt > 0 || outage.0.is_some() {
                        if ranging == Ranging::Query { crate::proxy::youtube_http() } else { crate::proxy::http() }
                    } else {
                        http.clone()
                    };
                    let sink = |chunk: &[u8]| shared.grow(idx, chunk);
                    let res = if idx >= FAIL_FROM.load(std::sync::atomic::Ordering::Relaxed) {
                        Err(anyhow::anyhow!("simulated network failure"))
                    } else {
                        match ranging {
                            Ranging::Query => {
                                let stall = if fast_retry { OPENING_STALL } else { STALL };
                                fetch(&client, &format!("{url}&range={a}-{b}"), &ua, b - a + 1, &sink, stall).await
                            }
                            Ranging::Header => fetch_range(&client, &url, &ua, a, b, &shared, &sink).await,
                        }
                    };
                    match res {
                        Ok(()) => {
                            if let Some(trial_key) = active_trial.lock_unpoisoned().take() {
                                crate::proxy::end_ipv4_trial(&trial_key, true);
                            }
                            shared.complete(idx);
                            break;
                        }
                        Err(_e) if shared.inner.lock_unpoisoned().cancelled => return,
                        Err(e) if fast_retry && e.is::<tokio::time::error::Elapsed>() => {
                            // Do not wait on a connectivity probe for a single slow
                            // range. Other workers may still be receiving audio.
                            fast_retry = false;
                            log::debug!("opening range {a}-{b} stalled; retrying once immediately");
                        }
                        Err(e) if is_forbidden(&e) => {
                            if let Some(trial_key) = active_trial.lock_unpoisoned().take() {
                                crate::proxy::end_ipv4_trial(&trial_key, false);
                            } else if ranging == Ranging::Query
                                && let Some(trial_key) = crate::proxy::begin_ipv4_trial()
                            {
                                *active_trial.lock_unpoisoned() = Some(trial_key);
                            }
                            if slot.renew(version).await {
                                attempt = 0;
                            } else if outage.waits(&online).await {
                                tokio::time::sleep(OFFLINE_POLL).await;
                            } else {
                                if let Some(trial_key) = active_trial.lock_unpoisoned().take() {
                                    crate::proxy::end_ipv4_trial(&trial_key, false);
                                }
                                shared.fail(format!("range {a}-{b}: {e:#}"));
                                return;
                            }
                        }
                        Err(e) if !has_status(&e) && outage.waits(&online).await => {
                            log::debug!("range {a}-{b}: {e:#}; waiting for the connection");
                            tokio::time::sleep(OFFLINE_POLL).await;
                        }
                        Err(e) if attempt < RETRIES => {
                            if ranging == Ranging::Query && is_connect(&e) {
                                crate::proxy::on_ipv4_connect_failed("googlevideo.com");
                            }
                            attempt += 1;
                            log::warn!("range {a}-{b}: {e:#} (retry {attempt})");
                            tokio::time::sleep(Duration::from_millis(400 * (attempt * attempt) as u64)).await;
                        }
                        Err(e) if slot.renew(version).await => {
                            attempt = 0;
                            log::warn!("range {a}-{b}: {e:#}; refreshed stream URL");
                        }
                        Err(e) => {
                            if let Some(trial_key) = active_trial.lock_unpoisoned().take() {
                                crate::proxy::end_ipv4_trial(&trial_key, false);
                            }
                            shared.fail(format!("range {a}-{b}: {e:#}"));
                            return;
                        }
                    }
                }
            }
        });
    }
    while set.join_next().await.is_some() {}
    shared.done.send_replace(true);
}

/// When the connection a block is waiting for went away.
#[derive(Default)]
struct Outage(Option<std::time::Instant>);

impl Outage {
    /// Whether a failure is the connection being gone, and still worth waiting out.
    async fn waits(&mut self, online: &Online) -> bool {
        if online().await {
            return false;
        }
        let since = *self.0.get_or_insert_with(|| {
            log::warn!("stream: connection lost; waiting for it to come back");
            std::time::Instant::now()
        });
        since.elapsed() < OFFLINE_LIMIT
    }
}

/// The server answered, with an error: the connection itself works.
fn has_status(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.downcast_ref::<reqwest::Error>().is_some_and(|e| e.status().is_some()))
}

fn is_forbidden(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        cause.downcast_ref::<reqwest::Error>()
            .and_then(reqwest::Error::status)
            .is_some_and(|s| matches!(s, reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::GONE))
    })
}

fn is_connect(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_connect))
}

/// Dev hook: YTM_STREAM_FAIL=<block> makes the first download fail from that block on,
/// as if the connection died mid-song; later downloads work.
static FAIL_FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

pub fn init_dev_hooks() {
    if let Some(b) = std::env::var("YTM_STREAM_FAIL").ok().and_then(|v| v.parse().ok()) {
        FAIL_FROM.store(b, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Fetch `expect` bytes, handing each piece to `sink` as it arrives.
async fn fetch(http: &reqwest::Client, url: &str, ua: &str, expect: u64, sink: &(dyn Fn(&[u8]) + Sync), stall: Duration) -> anyhow::Result<()> {
    let stalled = || format!("no data for {} s", stall.as_secs());
    // Errors leave the URL out: it carries the client's IP address and signatures (logs).
    let mut resp = tokio::time::timeout(stall, http.get(url).header("User-Agent", ua).send())
        .await
        .with_context(stalled)?
        .and_then(reqwest::Response::error_for_status)
        .map_err(reqwest::Error::without_url)?;
    let mut got = 0u64;
    while let Some(chunk) = tokio::time::timeout(stall, resp.chunk()).await
        .with_context(stalled)?.map_err(reqwest::Error::without_url)? {
        anyhow::ensure!(got + chunk.len() as u64 <= expect, "long read: more than {expect} bytes");
        got += chunk.len() as u64;
        sink(&chunk);
    }
    anyhow::ensure!(got == expect, "short read: {got} of {expect} bytes");
    Ok(())
}

/// A block from a server that takes standard `Range` headers. A 200 (the server ignored
/// the range) still yields this block out of the whole body, once it's all in.
async fn fetch_range(http: &reqwest::Client, url: &str, ua: &str, a: u64, b: u64, shared: &Shared, sink: &(dyn Fn(&[u8]) + Sync)) -> anyhow::Result<()> {
    let stalled = || anyhow::anyhow!("no data for {} s", STALL.as_secs());
    let mut resp = tokio::time::timeout(
        STALL,
        http.get(url)
            .header("User-Agent", ua)
            .header("Range", format!("bytes={a}-{b}"))
            .header("Accept-Encoding", "identity")
            .send(),
    )
    .await
    .map_err(|_| stalled())?
    .and_then(reqwest::Response::error_for_status)
    .map_err(reqwest::Error::without_url)?;
    let partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    if !partial && shared.limit() <= HEAD_BLOCKS && shared.block_count() > HEAD_BLOCKS {
        // The probe succeeded but this request lost range support. Drop the
        // response before reading it and retry only once playback takes over.
        drop(resp);
        shared.allow_whole().await;
        anyhow::bail!("range ignored during prefetch");
    }
    let expect = if partial { b - a + 1 } else { shared.total };
    let mut buf = bytes::BytesMut::with_capacity(if partial { 0 } else { expect as usize });
    let mut got = 0u64;
    while let Some(chunk) = tokio::time::timeout(STALL, resp.chunk()).await.map_err(|_| stalled())?.map_err(reqwest::Error::without_url)? {
        anyhow::ensure!(got + chunk.len() as u64 <= expect, "long read: more than {expect} bytes");
        got += chunk.len() as u64;
        if partial {
            sink(&chunk);
        } else {
            buf.extend_from_slice(&chunk);
        }
    }
    anyhow::ensure!(got == expect, "short read: {got} of {expect} bytes");
    if !partial {
        sink(&buf[a as usize..=b as usize]);
    }
    Ok(())
}

/// Whether the server honours a `Range` header with a 206. A server that answers 200
/// gets one sequential download instead. A probe that can't connect leaves the workers
/// to try ranges themselves (a 200 there is still handled).
async fn ranges_supported(http: &reqwest::Client, url: &str, ua: &str) -> bool {
    match tokio::time::timeout(STALL, http.get(url).header("User-Agent", ua).header("Range", "bytes=0-0").header("Accept-Encoding", "identity").send()).await {
        Ok(Ok(r)) => r.status() == reqwest::StatusCode::PARTIAL_CONTENT,
        _ => true,
    }
}

/// One sequential download for a server that won't serve ranges, filling `shared` block
/// by block as bytes arrive so playback can start before the file is complete.
async fn download_whole(http: &reqwest::Client, url: String, ua: String, shared: Arc<Shared>, online: Online) {
    const MAX_WHOLE_RETRIES: u32 = 2;
    let stalled = || anyhow::anyhow!("no data for {} s", STALL.as_secs());
    let mut attempt = 0u32;
    let mut outage = Outage::default();
    loop {
        let mut idx = 0usize;
        let result = async {
            if shared.inner.lock_unpoisoned().cancelled {
                return anyhow::Ok(());
            }
            let client = if attempt > 0 || outage.0.is_some() { crate::proxy::http() } else { http.clone() };
            let mut resp = tokio::time::timeout(
                STALL,
                client.get(&url).header("User-Agent", &ua).header("Accept-Encoding", "identity").send(),
            )
            .await
            .map_err(|_| stalled())?
            .and_then(reqwest::Response::error_for_status)
            .map_err(reqwest::Error::without_url)?;
            let block = BLOCK as usize;
            let blocks = shared.inner.lock_unpoisoned().blocks.len();
            let mut buf = bytes::BytesMut::with_capacity(block);
            let mut received = 0u64;
            while let Some(chunk) = tokio::time::timeout(STALL, resp.chunk()).await.map_err(|_| stalled())?.map_err(reqwest::Error::without_url)? {
                if shared.inner.lock_unpoisoned().cancelled {
                    return anyhow::Ok(());
                }
                received += chunk.len() as u64;
                buf.extend_from_slice(&chunk);
                while buf.len() >= block && idx < blocks {
                    shared.put(idx, buf.split_to(block).freeze());
                    idx += 1;
                }
                if shared.inner.lock_unpoisoned().cancelled {
                    return anyhow::Ok(());
                }
            }
            if shared.inner.lock_unpoisoned().cancelled {
                return anyhow::Ok(());
            }
            anyhow::ensure!(received == shared.total, "short read: {received} of {} bytes", shared.total);
            if idx < blocks {
                shared.put(idx, buf.split().freeze());
            }
            anyhow::Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                shared.done.send_replace(true);
                return;
            }
            Err(_e) if shared.inner.lock_unpoisoned().cancelled => return,
            // The server only sends the file from its start: blocks already here arrive again.
            Err(e) if !has_status(&e) && outage.waits(&online).await => {
                log::debug!("stream: {e:#}; waiting for the connection");
                tokio::time::sleep(OFFLINE_POLL).await;
            }
            Err(e) if attempt < MAX_WHOLE_RETRIES && idx == 0 && !is_forbidden(&e) => {
                attempt += 1;
                log::warn!("stream: {e:#} (retry {attempt})");
                tokio::time::sleep(Duration::from_millis(400 * (attempt * attempt) as u64)).await;
            }
            Err(e) => {
                shared.fail(format!("stream: {e:#}"));
                return;
            }
        }
    }
}

pub struct StreamReader {
    shared: Arc<Shared>,
    pos: u64,
    id: u64,
    /// The block this reader last read.
    block: usize,
}

impl StreamReader {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self::open(shared, false)
    }

    fn open(shared: Arc<Shared>, preview: bool) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut inner = shared.inner.lock_unpoisoned();
            inner.readers += 1;
            if preview {
                inner.preview_reader = Some(id);
            } else {
                inner.limit = inner.blocks.len();
            }
            inner.wants.push((id, 0));
        }
        shared.changed.notify_waiters();
        Self { shared, pos: 0, id, block: 0 }
    }
}

impl Drop for StreamReader {
    fn drop(&mut self) {
        let mut inner = self.shared.inner.lock_unpoisoned();
        inner.readers -= 1;
        inner.wants.retain(|&(id, _)| id != self.id);
        if inner.preview_reader == Some(self.id) {
            inner.preview_reader = None;
        } else if inner.readers == 0 {
            // Stops the workers once their current request finishes.
            inner.cancelled = true;
        }
        self.shared.changed.notify_waiters();
    }
}

impl Read for StreamReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.pos >= self.shared.total {
            return Ok(0);
        }
        let idx = (self.pos / BLOCK) as usize;
        let mut inner = self.shared.inner.lock_unpoisoned();
        if inner.preview_reader == Some(self.id) && inner.blocks[idx].is_none() {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "outside prefetched audio"));
        }
        inner.want = idx;
        if idx != self.block {
            self.block = idx;
            if let Some(w) = inner.wants.iter_mut().find(|(id, _)| *id == self.id) {
                w.1 = idx;
            }
            if inner.windowed {
                self.shared.changed.notify_waiters();
            }
        }
        let off = (self.pos - idx as u64 * BLOCK) as usize;
        // The whole block, or as much of its start as has arrived past `off`.
        while inner.blocks[idx].is_none() && inner.partial[idx].len() <= off {
            if let Some(e) = &inner.error {
                return Err(io::Error::other(e.clone()));
            }
            if inner.cancelled {
                return Err(io::Error::other("download cancelled"));
            }
            inner = self.shared.ready.wait(inner).unwrap();
        }
        let block: &[u8] = match &inner.blocks[idx] {
            Some(b) => b,
            None => &inner.partial[idx],
        };
        let n = out.len().min(block.len() - off);
        out[..n].copy_from_slice(&block[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for StreamReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let total = self.shared.total as i64;
        let new = match to {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::End(off) => total + off,
            SeekFrom::Current(off) => self.pos as i64 + off,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// Open a decoder over `shared`. Non-seekable AAC decoders start after the first
/// fragment; seekable ones index every fragment first (i.e. effectively wait for the
/// download). Opus ones are always seekable: WebM's index is at the start. Raw PCM
/// (decoded in-process, e.g. Dolby Atmos) plays straight from the buffer.
pub fn decoder(shared: Arc<Shared>, seekable: bool) -> anyhow::Result<TrackDecoder> {
    open_decoder(shared, seekable, false)
}

pub(crate) fn preview_decoder(shared: Arc<Shared>) -> anyhow::Result<TrackDecoder> {
    open_decoder(shared, false, true)
}

fn open_decoder(shared: Arc<Shared>, seekable: bool, preview: bool) -> anyhow::Result<TrackDecoder> {
    let size = shared.total;
    match shared.format {
        Format::Opus => {
            let duration_ms = shared.duration_ms;
            Ok(TrackDecoder::Opus(Box::new(crate::opus::OpusSource::new(StreamReader::open(shared, preview), size, duration_ms)?)))
        }
        Format::Pcm { rate, channels } => Ok(TrackDecoder::Pcm(PcmSource::new(shared, rate, channels))),
        Format::Aac => {
            let builder = rodio::Decoder::builder()
                .with_data(StreamReader::open(shared.clone(), preview))
                .with_byte_len(size)
                .with_seekable(seekable)
                .with_mime_type("audio/mp4")
                .with_hint("m4a");
            Ok(TrackDecoder::Rodio(builder.build()?))
        }
        Format::File { hint, ref mime } => {
            let mime = mime.clone();
            let builder = rodio::Decoder::builder()
                .with_data(StreamReader::open(shared, preview))
                .with_byte_len(size)
                .with_seekable(seekable)
                .with_hint(hint);
            let builder = match mime.as_deref() {
                Some(mime) => builder.with_mime_type(mime),
                None => builder,
            };
            Ok(TrackDecoder::Rodio(builder.build()?))
        }
    }
}

/// A song's decoder: Opus (our own), in-process PCM (decoded Atmos), or a file
/// rodio decodes (AAC/MP4 included).
pub enum TrackDecoder {
    Rodio(rodio::Decoder<StreamReader>),
    /// Boxed: its decoder state is about 11 KB.
    Opus(Box<crate::opus::OpusSource>),
    Pcm(PcmSource),
}

impl Iterator for TrackDecoder {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<rodio::Sample> {
        match self {
            Self::Rodio(d) => d.next(),
            Self::Opus(d) => d.next(),
            Self::Pcm(d) => d.next(),
        }
    }
}

impl rodio::Source for TrackDecoder {
    fn current_span_len(&self) -> Option<usize> {
        match self {
            Self::Rodio(d) => d.current_span_len(),
            Self::Opus(d) => d.current_span_len(),
            Self::Pcm(d) => d.current_span_len(),
        }
    }
    fn channels(&self) -> rodio::ChannelCount {
        match self {
            Self::Rodio(d) => d.channels(),
            Self::Opus(d) => d.channels(),
            Self::Pcm(d) => d.channels(),
        }
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        match self {
            Self::Rodio(d) => d.sample_rate(),
            Self::Opus(d) => d.sample_rate(),
            Self::Pcm(d) => d.sample_rate(),
        }
    }
    fn total_duration(&self) -> Option<Duration> {
        match self {
            Self::Rodio(d) => d.total_duration(),
            Self::Opus(d) => d.total_duration(),
            Self::Pcm(d) => d.total_duration(),
        }
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        match self {
            Self::Rodio(d) => d.try_seek(pos),
            Self::Opus(d) => d.try_seek(pos),
            Self::Pcm(d) => d.try_seek(pos),
        }
    }
}

/// Interleaved signed 16-bit little-endian PCM read from the stream buffer.
pub struct PcmSource {
    reader: StreamReader,
    rate: u32,
    channels: u16,
    duration: Option<Duration>,
}

impl PcmSource {
    fn new(shared: Arc<Shared>, rate: u32, channels: u16) -> Self {
        let duration_ms = shared.duration_ms;
        Self { reader: StreamReader::new(shared), rate, channels, duration: (duration_ms > 0).then(|| Duration::from_millis(duration_ms)) }
    }
}

impl Iterator for PcmSource {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<rodio::Sample> {
        let mut buf = [0u8; 2];
        if self.reader.read_exact(&mut buf).is_err() {
            return None;
        }
        Some(i16::from_le_bytes(buf) as f32 / 32768.0)
    }
}

impl rodio::Source for PcmSource {
    fn current_span_len(&self) -> Option<usize> { None }
    fn channels(&self) -> rodio::ChannelCount { std::num::NonZeroU16::new(self.channels).unwrap_or(std::num::NonZeroU16::MIN) }
    fn sample_rate(&self) -> rodio::SampleRate { std::num::NonZeroU32::new(self.rate).unwrap_or(std::num::NonZeroU32::MIN) }
    fn total_duration(&self) -> Option<Duration> { self.duration }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        let frame = (pos.as_secs_f64() * self.rate as f64) as u64;
        let byte = frame * self.channels as u64 * 2;
        self.reader.seek(SeekFrom::Start(byte)).map_err(|e| rodio::source::SeekError::Other(std::sync::Arc::new(e)))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_start_needs_less_audio_but_slow_or_unknown_streams_keep_their_cushion() {
        let fast = Duration::from_millis(100);
        let slow = Duration::from_secs(1);
        let song = Shared::new(60 * BLOCK, 120_000, None, Format::Aac, None, false);
        assert_eq!(song.startup_blocks(fast), 1);
        assert_eq!(song.startup_blocks(slow), 2);
        let unknown = Shared::new(60 * BLOCK, 0, None, Format::Opus, None, false);
        assert_eq!(unknown.startup_blocks(fast), STARTUP_DEFAULT_BLOCKS as usize);
        let lossless = Shared::new(240 * BLOCK, 120_000, None, Format::File { hint: "flac", mime: None }, None, false);
        assert_eq!(lossless.startup_blocks(fast), 3);
        assert_eq!(lossless.startup_blocks(slow), HEAD_BLOCKS);
    }

    #[test]
    fn startup_waits_for_completed_contiguous_blocks() {
        let shared = Shared::new(4 * BLOCK, 0, None, Format::Aac, None, true);
        let (buffered, ready) = std::sync::mpsc::channel();
        let (waiting, entered) = std::sync::mpsc::sync_channel(0);
        let stream = shared.clone();
        let worker = std::thread::spawn(move || {
            let mut waiting = Some(waiting);
            buffered.send(stream.wait_for_startup(|| {
                // Signal once we've reached the wait, and unregister on the next check.
                if let Some(waiting) = waiting.take() {
                    let _ = waiting.send(());
                }
                true
            })).unwrap();
        });
        entered.recv_timeout(Duration::from_secs(1)).unwrap();
        let block = vec![0; BLOCK as usize];
        shared.put(1, Bytes::copy_from_slice(&block));
        shared.grow(0, &block[..BLOCK as usize / 2]);
        assert!(ready.recv_timeout(Duration::from_millis(30)).is_err());
        shared.grow(0, &block[BLOCK as usize / 2..]);
        shared.complete(0);
        ready.recv_timeout(Duration::from_secs(1)).unwrap().unwrap();
        worker.join().unwrap();
    }

    #[tokio::test]
    async fn stalled_opening_range_retries_before_the_normal_timeout() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/audio?x=1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut request = [0; 1024];
            let (mut stalled, _) = listener.accept().await.unwrap();
            stalled.read(&mut request).await.unwrap();
            stalled.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nab").await.unwrap();
            let (mut retry, _) = listener.accept().await.unwrap();
            retry.read(&mut request).await.unwrap();
            retry.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd").await.unwrap();
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let shared = Shared::new(4, 1_000, None, Format::Aac, None, false);
        let online: Online = Arc::new(|| panic!("first stall should retry without an offline check"));
        let fetch = download_with(http, url, "test".into(), shared.clone(), None, Ranging::Query, online);
        tokio::time::timeout(STALL / 2, fetch).await.unwrap();
        server.await.unwrap();
        assert_eq!(shared.bytes().unwrap(), b"abcd");
    }

    /// Serves `range=a-b` from `data`, hanging up on the first `drops` connections.
    async fn flaky_server(data: Vec<u8>, drops: usize) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/audio?x=1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            for n in 0.. {
                let (mut sock, _) = listener.accept().await.unwrap();
                if n < drops {
                    continue;
                }
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(sock.read_u8().await.unwrap());
                }
                let head = String::from_utf8(head).unwrap();
                let range = head.split("range=").nth(1).unwrap().split(' ').next().unwrap();
                let (a, b) = range.split_once('-').unwrap();
                let body = &data[a.parse().unwrap()..=b.parse::<usize>().unwrap()];
                sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await.unwrap();
                sock.write_all(body).await.unwrap();
            }
        });
        url
    }

    /// Far more failures than `RETRIES` allows, but the connection was gone: the download
    /// picks up where it was instead of failing the song.
    #[tokio::test]
    async fn an_outage_is_waited_out() {
        let data: Vec<u8> = (0..3 * BLOCK + 100).map(|i| (i % 251) as u8).collect();
        let url = flaky_server(data.clone(), 60).await;
        let shared = Shared::new(data.len() as u64, 0, None, Format::Aac, None, false);
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let offline: Online = Arc::new(|| Box::pin(async { false }));
        tokio::time::timeout(Duration::from_secs(30), download_with(http, url, "test".into(), shared.clone(), None, Ranging::Query, offline)).await.unwrap();
        assert_eq!(shared.error(), None);
        assert!(shared.bytes() == Some(data), "the bytes differ");
    }

    #[tokio::test]
    async fn prefetch_stops_after_the_head_then_reuses_it_on_play() {
        let data = vec![0; (BLOCK * 15) as usize];
        let url = flaky_server(data.clone(), 0).await;
        let shared = Shared::new(data.len() as u64, 60_000, None, Format::Aac, None, true);
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let task = tokio::spawn(download(http, url, "test".into(), shared.clone(), None, Ranging::Query));
        assert!(tokio::time::timeout(Duration::from_secs(5), shared.head_ready()).await.unwrap());
        assert_eq!(shared.fetched_count(), HEAD_BLOCKS);
        assert!(!shared.buffered_to_end());
        let mut preview = StreamReader::open(shared.clone(), true);
        preview.seek(SeekFrom::Start(HEAD_BLOCKS as u64 * BLOCK)).unwrap();
        assert_eq!(preview.read(&mut [0]).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(matches!(shared.claim(), Claim::Wait));
        shared.activate_preview();
        tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
        assert!(shared.buffered_to_end());
        assert_eq!(shared.bytes().unwrap(), data);
        preview.read_exact(&mut [0]).unwrap();
    }

    #[tokio::test]
    async fn whole_file_prefetch_waits_for_play_or_cancellation() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/audio", listener.local_addr().unwrap());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for play in [true, false] {
            let s = Shared::new(20 * BLOCK, 0, None, Format::Aac, None, true);
            let task = tokio::spawn(download(http.clone(), url.clone(), "test".into(), s.clone(), None, Ranging::Header));
            let accept = || tokio::time::timeout(Duration::from_secs(3), listener.accept());
            let (mut probe, _) = accept().await.unwrap().unwrap();
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                headers.push(probe.read_u8().await.unwrap());
            }
            assert!(std::str::from_utf8(&headers).unwrap().contains("range: bytes=0-0"));
            probe.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(50), listener.accept()).await.is_err());
            if play {
                s.fetch_ahead();
                let (mut socket, _) = accept().await.unwrap().unwrap();
                headers.clear();
                while !headers.ends_with(b"\r\n\r\n") {
                    headers.push(socket.read_u8().await.unwrap());
                }
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", s.total).as_bytes()).await.unwrap();
                socket.write_all(&vec![0; s.total as usize]).await.unwrap();
            } else {
                s.cancel();
            }
            tokio::time::timeout(Duration::from_secs(3), task).await.unwrap().unwrap();
            assert_eq!(s.is_complete(), play);
        }
    }

    #[test]
    fn failed_preview_leaves_the_stream_available_for_normal_playback() {
        let s = Shared::new(20 * BLOCK, 0, None, Format::Aac, None, true);
        drop(StreamReader::open(s.clone(), true));
        assert!(!s.is_cancelled());
        assert_eq!(s.limit(), HEAD_BLOCKS);
        let _reader = StreamReader::new(s.clone());
        assert_eq!(s.limit(), 20);
    }

    #[test]
    fn fetch_ahead_lifts_a_prefetch_to_the_whole_song_but_not_a_long_mix() {
        let song = Shared::new(60 * BLOCK, 0, None, Format::Aac, None, true);
        assert_eq!(song.limit(), HEAD_BLOCKS);
        song.fetch_ahead();
        assert_eq!(song.limit(), 60);
        let mix = Shared::new(WINDOWED_FROM * 4, 0, None, Format::Aac, None, true);
        mix.fetch_ahead();
        assert_eq!(mix.limit(), AHEAD);
    }

    #[test]
    fn startup_stops_when_superseded_and_can_replay_complete_audio() {
        let shared = Shared::new(BLOCK, 1_000, None, Format::Aac, None, false);
        assert_eq!(shared.wait_for_startup(|| false).unwrap_err().kind(), io::ErrorKind::Interrupted);
        let complete = Shared::from_bytes(vec![0; 8], 10, None);
        drop(StreamReader::new(complete.clone()));
        assert!(complete.wait_for_startup(|| true).is_ok());
    }

    #[test]
    fn download_progress_counts_partial_bytes_without_double_counting_retries() {
        let shared = Shared::new(8, 0, None, Format::Aac, None, false);
        assert_eq!(shared.download_fraction(), Some(0.0));
        shared.grow(0, b"abcd");
        assert_eq!(shared.download_fraction(), Some(0.5));
        shared.restart(0);
        assert_eq!(shared.download_fraction(), Some(0.0));
        shared.grow(0, b"abcdefgh");
        shared.complete(0);
        assert_eq!(shared.download_fraction(), Some(1.0));
    }

    #[test]
    fn download_bytes_tracks_complete_and_partial_bytes() {
        let unknown = Shared::new(0, 0, None, Format::Aac, None, false);
        assert_eq!(unknown.download_bytes(), (0, None));

        let shared = Shared::new(BLOCK + 8, 0, None, Format::Aac, None, false);
        assert_eq!(shared.download_bytes(), (0, Some(BLOCK + 8)));
        shared.grow(0, &[1u8; 1024]);
        assert_eq!(shared.download_bytes(), (1024, Some(BLOCK + 8)));
        shared.restart(0);
        assert_eq!(shared.download_bytes(), (0, Some(BLOCK + 8)));
        shared.put(0, Bytes::from(vec![2u8; BLOCK as usize]));
        shared.grow(1, b"abcd");
        assert_eq!(shared.download_bytes(), (BLOCK + 4, Some(BLOCK + 8)));
        shared.grow(1, b"efgh");
        shared.complete(1);
        assert_eq!(shared.download_bytes(), (BLOCK + 8, Some(BLOCK + 8)));
    }

    /// A reader takes a block's first bytes while the rest is still on its way, and a
    /// retry that starts the block over hands out the same bytes again.
    #[test]
    fn reads_a_block_as_it_arrives() {
        let total = BLOCK + 10;
        let shared = Shared::new(total, 0, None, Format::Opus, None, false);
        let mut r = StreamReader::new(shared.clone());
        shared.grow(0, b"abcd");
        let mut buf = [0u8; 16];
        assert_eq!(r.read(&mut buf).unwrap(), 4);
        assert_eq!(&buf[..4], b"abcd");
        // The rest arrives later, from another thread.
        let s = shared.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            s.restart(0);
            let mut block = b"abcd".to_vec();
            block.resize(BLOCK as usize, 7);
            s.grow(0, &block[..100]);
            s.grow(0, &block[100..]);
            s.complete(0);
        });
        assert_eq!(r.read(&mut buf).unwrap(), 16);
        assert_eq!(buf, [7u8; 16]);
        t.join().unwrap();
        r.seek(SeekFrom::Start(BLOCK - 2)).unwrap();
        assert_eq!(r.read(&mut buf).unwrap(), 2);
        assert!(shared.inner.lock_unpoisoned().partial[0].is_empty());
        assert!(shared.inner.lock_unpoisoned().blocks[0].is_some());
    }
}
