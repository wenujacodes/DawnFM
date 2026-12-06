//! Discord Rich Presence: "Listening to <song>" with cover art and a progress bar.
//!
//! A worker thread owns the IPC pipe so a missing or restarting Discord never blocks the
//! UI. The UI sends the wanted state whenever it changes; the worker coalesces bursts
//! (Discord rate-limits activity updates). While Discord is closed it only looks for
//! Discord's socket every 15 s, and backs off when the socket is there but won't connect.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use discord_rich_presence::activity::{Activity, ActivityType, Assets, Button, StatusDisplayType, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};

use crate::sync::MutexExt;

/// Application ID from the Discord Developer Portal. Its name is what Discord shows
/// as "Listening to <name>" in the profile card.
const CLIENT_ID: &str = "1521756469433991299";

/// The name the profile card shows, in place of the Discord app's registered name.
const APP_NAME: &str = "Dawn FM";

const RETRY: Duration = Duration::from_secs(15);
/// The longest wait between failed connects to a socket that exists.
const MAX_RETRY: Duration = Duration::from_secs(300);

/// Where the crate looks for `discord-ipc-0`..`9`, so we can skip `connect` (and its
/// warning) while Discord isn't running.
#[cfg(not(windows))]
const ENV_KEYS: [&str; 4] = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"];
#[cfg(not(windows))]
const APP_SUBPATHS: [&str; 7] = [
    "",
    "app/com.discordapp.Discord/",
    "app/dev.vencord.Vesktop/",
    ".flatpak/com.discordapp.Discord/xdg-run/",
    ".flatpak/dev.vencord.Vesktop/xdg-run/",
    "snap.discord-canary/",
    "snap.discord/",
];

fn socket_exists() -> bool {
    #[cfg(windows)]
    {
        // `discord-rich-presence` uses Windows named pipes (`\\?\pipe\discord-ipc-{i}`),
        // not files in %TEMP%. Return true so `c.connect()` actually runs and probes them.
        true
    }
    #[cfg(not(windows))]
    {
        ENV_KEYS.iter().filter_map(std::env::var_os).map(std::path::PathBuf::from).filter(|b| b.is_dir()).any(|base| {
            (0..10).any(|i| APP_SUBPATHS.iter().any(|sub| base.join(sub).join(format!("discord-ipc-{i}")).exists()))
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Disconnected,
    Connecting,
    Connected,
    NotRunning,
    Error(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Presence {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub art: Option<String>,
    /// Unix ms when the song (virtually) started, so Discord draws elapsed time.
    pub start_ms: i64,
    pub end_ms: Option<i64>,
}

enum Msg {
    Set(Option<Presence>),
    Reconnect,
}

pub struct Discord {
    tx: Sender<Msg>,
    status: Arc<Mutex<Status>>,
}

impl Discord {
    pub fn spawn() -> Option<Self> {
        Self::spawn_with_wake(Arc::new(|| {}))
    }

    pub fn spawn_with_wake(wake: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let id = std::env::var("YTM_DISCORD_ID").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| CLIENT_ID.to_owned());
        let (tx, rx) = crossbeam_channel::unbounded();
        let status = Arc::new(Mutex::new(Status::Disconnected));
        let worker_status = status.clone();
        std::thread::Builder::new()
            .name("discord".into())
            .spawn(move || run(&id, rx, worker_status, Some(wake)))
            .ok()?;
        Some(Self { tx, status })
    }

    /// `None` clears the status (paused / stopped).
    pub fn set(&self, p: Option<Presence>) {
        let _ = self.tx.send(Msg::Set(p));
    }

    pub fn status(&self) -> Status {
        self.status.lock_unpoisoned().clone()
    }

    /// Reset retry backoff and wake the worker to attempt connecting immediately.
    pub fn reconnect(&self) {
        let _ = self.tx.send(Msg::Reconnect);
    }
}

fn set_status(status: &Arc<Mutex<Status>>, wake: &Option<Arc<dyn Fn() + Send + Sync>>, next: Status) {
    let changed = {
        let mut guard = status.lock_unpoisoned();
        if *guard == next {
            false
        } else {
            *guard = next;
            true
        }
    };
    if changed {
        if let Some(w) = wake {
            w();
        }
    }
}

fn classify_connect_error(msg: &str) -> Status {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("couldn't connect")
        || lower.contains("could not connect")
        || lower.contains("not found")
        || lower.contains("cannot find")
        || lower.contains("refused")
        || lower.contains("no such file")
        || lower.contains("os error 2")
    {
        Status::NotRunning
    } else {
        Status::Error(msg.to_owned())
    }
}

fn run(id: &str, rx: Receiver<Msg>, status: Arc<Mutex<Status>>, wake: Option<Arc<dyn Fn() + Send + Sync>>) {
    let mut client: Option<DiscordIpcClient> = None;
    let mut want: Option<Presence> = None;
    let mut dirty = false;
    // Connect once on startup even while idle so Settings shows immediate status.
    let mut need_connect = true;
    let mut next_try = Instant::now();
    let mut backoff = RETRY;
    loop {
        if client.is_none() && (need_connect || dirty) && Instant::now() >= next_try {
            if !socket_exists() {
                set_status(&status, &wake, Status::NotRunning);
                next_try = Instant::now() + RETRY;
            } else {
                set_status(&status, &wake, Status::Connecting);
                let mut c = DiscordIpcClient::new(id);
                match c.connect() {
                    Ok(()) => {
                        log::info!("discord: connected");
                        client = Some(c);
                        backoff = RETRY;
                        need_connect = false;
                        set_status(&status, &wake, Status::Connected);
                    }
                    Err(e) => {
                        log::warn!("discord: connect failed: {e}");
                        set_status(&status, &wake, classify_connect_error(&e.to_string()));
                        // The socket is there or unreachable (Discord closed, starting, or stale).
                        next_try = Instant::now() + backoff;
                        backoff = (backoff * 2).min(MAX_RETRY);
                    }
                }
            }
        }

        if dirty {
            if let Some(c) = client.as_mut() {
                let res = match &want {
                    Some(p) => c.set_activity(activity(p)),
                    None => c.clear_activity(),
                };
                // Read Discord's reply: it reports rejected payloads there, and leaving
                // replies unread would fill the pipe over a long session.
                let res = res.and_then(|()| c.recv());
                match res {
                    Ok((_, reply)) => {
                        if reply["evt"] == "ERROR" {
                            let msg = reply["data"]["message"]
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| reply["data"].to_string());
                            log::warn!("discord rejected activity: {msg}");
                            set_status(&status, &wake, Status::Error(msg));
                        } else {
                            log::debug!("discord: activity set");
                            set_status(&status, &wake, Status::Connected);
                        }
                        dirty = false;
                    }
                    Err(e) => {
                        log::warn!("discord: {e}; reconnecting");
                        let _ = c.close();
                        client = None;
                        next_try = Instant::now() + RETRY;
                        let next = if !socket_exists() { Status::NotRunning } else { Status::Disconnected };
                        set_status(&status, &wake, next);
                    }
                }
            }
        }

        let wait = if client.is_none() && (need_connect || dirty) {
            next_try.saturating_duration_since(Instant::now()).max(Duration::from_millis(50))
        } else {
            RETRY
        };
        match rx.recv_timeout(wait) {
            Ok(msg) => {
                let mut reconnecting = matches!(msg, Msg::Reconnect);
                if let Msg::Set(p) = msg {
                    want = p;
                    dirty = true;
                }
                if !reconnecting {
                    // Let a burst (skip, skip, seek) settle, then send only the last state.
                    std::thread::sleep(Duration::from_millis(400));
                }
                for m in rx.try_iter() {
                    match m {
                        Msg::Set(p) => {
                            want = p;
                            dirty = true;
                        }
                        Msg::Reconnect => {
                            reconnecting = true;
                        }
                    }
                }
                if reconnecting {
                    if let Some(mut c) = client.take() {
                        let _ = c.close();
                    }
                    backoff = RETRY;
                    next_try = Instant::now();
                    need_connect = true;
                    if want.is_some() {
                        dirty = true;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Some(mut c) = client {
        let _ = c.close();
    }
}

fn activity(p: &Presence) -> Activity<'_> {
    let mut ts = Timestamps::new().start(p.start_ms);
    if let Some(end) = p.end_ms {
        ts = ts.end(end);
    }
    let mut assets = Assets::new();
    if let Some(art) = p.art.as_deref().filter(|u| u.len() <= 256) {
        assets = assets.large_image(art);
        if let Some(album) = &p.album {
            assets = assets.large_text(field(album));
        }
    }
    let url = format!("https://music.youtube.com/watch?v={}", p.video_id);
    Activity::new()
        // What the profile card calls the app: the Discord app's own name is fixed by
        // the client ID, so the activity overrides it.
        .name(APP_NAME)
        .activity_type(ActivityType::Listening)
        .status_display_type(StatusDisplayType::Details)
        .details(field(&p.title))
        .details_url(url.clone())
        .state(field(&p.artist))
        .timestamps(ts)
        .assets(assets)
        .buttons(vec![Button::new("Listen on YouTube Music", url)])
}

/// Discord rejects text fields shorter than 2 or longer than 128 characters.
fn field(s: &str) -> String {
    let mut out: String = s.chars().take(128).collect();
    while out.chars().count() < 2 {
        out.push('\u{2800}');
    }
    out
}
