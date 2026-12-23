//! Optional anonymous monthly totals. Only `Report` is serialized on the wire.
use crate::{backend::Backend, sync::MutexExt};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf, sync::Mutex, time::Duration};

pub(crate) fn origin() -> Option<&'static str> {
    let origin = option_env!("DAWNFM_REPORTS_ORIGIN")?.trim_end_matches('/');
    let url = url::Url::parse(origin).ok()?;
    (url.scheme() == "https" && url.origin().ascii_serialization() == origin).then_some(origin)
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Report {
    month: String,
    nonce: String,
    version: String,
    os: String,
    arch: String,
    ytm_starts: u32,
    ytm_failures: u32,
    spotify_starts: u32,
    spotify_failures: u32,
    unexpected_exits: u32,
}

impl Report {
    fn new(month: String) -> Self {
        Self {
            month,
            nonce: crate::spotify::auth::random_uuid_v4(),
            version: env!("CARGO_PKG_VERSION").into(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            ytm_starts: 0,
            ytm_failures: 0,
            spotify_starts: 0,
            spotify_failures: 0,
            unexpected_exits: 0,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct State {
    consent_origin: String,
    running: bool,
    current: Report,
    pending: Option<Report>,
    last_attempt: Option<String>,
}

impl State {
    fn advance(&mut self, month: &str) {
        if self.current.month.as_str() < month {
            self.pending = Some(std::mem::replace(
                &mut self.current,
                Report::new(month.into()),
            ));
            self.last_attempt = None;
        }
    }

    fn resume(&mut self, month: &str) {
        if self.running {
            self.current.unexpected_exits = self.current.unexpected_exits.saturating_add(1);
        }
        self.advance(month);
        self.current.version = env!("CARGO_PKG_VERSION").into();
        self.running = true;
    }

    fn count(&mut self, spotify: bool, failed: bool) {
        let count = match (spotify, failed) {
            (false, false) => &mut self.current.ytm_starts,
            (false, true) => &mut self.current.ytm_failures,
            (true, false) => &mut self.current.spotify_starts,
            (true, true) => &mut self.current.spotify_failures,
        };
        *count = count.saturating_add(1);
    }

    fn due(&mut self, day: String) -> Option<Report> {
        self.advance(&day[..7]);
        if self.last_attempt.as_ref() == Some(&day) {
            return None;
        }
        let report = self.pending.clone()?;
        self.last_attempt = Some(day);
        Some(report)
    }
}

struct Session {
    path: PathBuf,
    state: State,
    stop: tokio::sync::oneshot::Sender<()>,
}

impl Session {
    fn save(&self) -> io::Result<()> {
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(&self.state)?)?;
        fs::rename(tmp, &self.path)
    }
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

fn today() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%d").to_string()
}

pub fn start(backend: &Backend) {
    let Some(origin) = origin() else { return };
    let path = backend.data_dir().join("monthly-statistics.json");
    let Ok(bytes) = fs::read(&path) else { return };
    let Ok(mut state) = serde_json::from_slice::<State>(&bytes) else {
        return;
    };
    // Changing the receiver requires fresh consent.
    if state.consent_origin == origin {
        state.resume(&today()[..7]);
        let _ = activate(backend, path, state);
    }
}

fn activate(backend: &Backend, path: PathBuf, state: State) -> io::Result<()> {
    let (stop, cancelled) = tokio::sync::oneshot::channel();
    let session = Session { path, state, stop };
    session.save()?;
    *SESSION.lock_unpoisoned() = Some(session);
    backend.spawn(async move {
        tokio::select! {
            biased;
            _ = cancelled => (),
            _ = send_months() => (),
        }
    });
    Ok(())
}

pub(crate) fn enabled() -> bool {
    SESSION.lock_unpoisoned().is_some()
}

pub(crate) fn set_enabled(backend: &Backend, enabled: bool) -> io::Result<()> {
    let path = backend.data_dir().join("monthly-statistics.json");
    if !enabled {
        if let Some(session) = SESSION.lock_unpoisoned().take() {
            let _ = session.stop.send(());
        }
        let _ = fs::remove_file(path.with_extension("tmp"));
        return match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    let origin = origin().ok_or(io::ErrorKind::Unsupported)?;
    activate(
        backend,
        path,
        State {
            consent_origin: origin.into(),
            running: true,
            current: Report::new(today()[..7].into()),
            pending: None,
            last_attempt: None,
        },
    )
}

pub(crate) fn playback(spotify: bool, failed: bool) {
    if let Some(s) = SESSION.lock_unpoisoned().as_mut() {
        s.state.advance(&today()[..7]);
        s.state.count(spotify, failed);
    }
}

pub fn finish() {
    if let Some(mut s) = SESSION.lock_unpoisoned().take() {
        s.state.running = false;
        let _ = s.save();
        let _ = s.stop.send(());
    }
}

fn checkpoint() -> Option<Report> {
    let mut guard = SESSION.lock_unpoisoned();
    let s = guard.as_mut()?;
    let due = s.state.due(today());
    s.save().ok()?;
    due
}

async fn send_months() {
    let Some(origin) = origin() else { return };
    loop {
        if let Some(report) = checkpoint()
            && let Ok(client) = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
            && let Ok(response) = client
                .post(format!("{origin}/monthly"))
                .json(&report)
                .send()
                .await
            && response.status().is_success()
            && let Some(s) = SESSION.lock_unpoisoned().as_mut()
            && s.state
                .pending
                .as_ref()
                .is_some_and(|p| p.nonce == report.nonce)
        {
            s.state.pending = None;
            let _ = s.save();
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monthly_totals_rotate_without_linking_months() {
        let mut state = State {
            consent_origin: "https://example.org".into(),
            running: false,
            current: Report::new("2026-12".into()),
            pending: None,
            last_attempt: None,
        };
        state.resume("2026-12");
        state.count(true, false);
        state.count(false, true);
        assert!(state.pending.is_none());
        state.resume("2027-01");
        let p = state.pending.as_ref().unwrap();
        assert_ne!(p.nonce, state.current.nonce);
        assert_eq!(
            (p.spotify_starts, p.ytm_failures, p.unexpected_exits),
            (1, 1, 1)
        );
        assert_eq!(state.current.spotify_starts, 0);
        let wire = serde_json::to_value(p).unwrap();
        assert_eq!(wire.as_object().unwrap().len(), 10);
        assert!(wire.get("consent_origin").is_none());
        let sent = state.due("2027-01-01".into()).unwrap();
        assert!(state.due("2027-01-01".into()).is_none());
        let retry = state.due("2027-01-02".into()).unwrap();
        assert_eq!(sent.nonce, retry.nonce);
        state.pending = None;
        assert!(state.due("2027-01-03".into()).is_none());
        state.running = false;
        state.resume("2027-01");
        assert_eq!(state.current.unexpected_exits, 0);
        assert_eq!(today().len(), 10);
    }
}
