//! Discord, Last.fm, the system media controls, the app icon, updates and the tray.

use crate::sync::MutexExt;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::backend;

use super::{Action, App, NpTab, Page, dev_var, notes, updatable};

impl App {
    fn spawn_discord(&self) -> Option<crate::discord::Discord> {
        let backend = self.backend.clone();
        crate::discord::Discord::spawn_with_wake(std::sync::Arc::new(move || backend.wake()))
    }

    pub(in crate::ui) fn set_discord_enabled(&mut self, enabled: bool) {
        self.discord_enabled = enabled;
        if enabled {
            if self.discord.is_none() {
                self.discord = self.spawn_discord();
            } else if self.discord_status() != crate::discord::Status::Connected
                && let Some(d) = &self.discord
            {
                d.reconnect();
            }
            self.sync_discord();
        } else {
            if let Some(discord) = self.discord.take() {
                discord.set(None);
            }
            self.discord_sent = None;
        }
    }

    pub(in crate::ui) fn discord_status(&self) -> crate::discord::Status {
        self.discord
            .as_ref()
            .map(|d| d.status())
            .unwrap_or(crate::discord::Status::Disconnected)
    }

    pub(in crate::ui) fn reconnect_discord(&mut self) {
        if !self.discord_enabled {
            return;
        }
        if let Some(d) = &self.discord {
            d.reconnect();
            self.discord_sent = None;
            self.sync_discord();
        } else {
            self.discord = self.spawn_discord();
            self.sync_discord();
        }
    }

    /// Mirror playback into Discord. Cheap enough to run every frame: it only sends on a
    /// new song, play/pause, a seek, or a newly learned duration.
    pub(super) fn sync_discord(&mut self) {
        let Some(d) = &self.discord else { return };
        let track = self.playing_track().filter(|_| self.playing() && !self.buffering);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
        let start_ms = now - self.audio.status.position().as_millis() as i64;
        let dur = self.audio.status.duration_ms.load(Ordering::Relaxed) as i64;
        // Position ticks every 100 ms; only a jump of 2 s or more is a real seek.
        let same = match (track, &self.discord_sent) {
            (Some(t), Some(b)) => b.video_id == t.id && (start_ms - b.start_ms).abs() < 2000 && b.end_ms.is_some() == (dur > 0),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let want = track.map(|t| crate::discord::Presence {
            video_id: t.id.clone(),
            title: t.title.clone(),
            artist: t.artist_line(),
            album: t.album.as_ref().map(|a| a.name.clone()),
            art: backend::art_url(t),
            start_ms,
            end_ms: (dur > 0).then_some(start_ms + dur),
        });
        d.set(want.clone());
        self.discord_sent = want;
    }

    /// Tell Last.fm what's playing, and scrobble it once it has played half its length
    /// or 4 minutes (songs under 30 s don't count). Runs every frame, like Discord's.
    pub(super) fn sync_lastfm(&mut self, ctx: &egui::Context) {
        let result = self.lastfm_result.lock_unpoisoned().take();
        if let Some(r) = result {
            match r {
                Ok(name) => {
                    self.lastfm_error = None;
                    let settings_open = self.page == Page::Settings || {
                        #[cfg(target_os = "macos")]
                        {
                            self.settings_window_open
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            false
                        }
                    };
                    if !settings_open {
                        self.toast(format!("Scrobbling to Last.fm as {name}"));
                    }
                    self.lastfm_user = Some(name);
                    self.scrobble = None;
                }
                Err(e) => {
                    self.lastfm_error = Some(e);
                }
            }
            #[cfg(target_os = "macos")]
            if self.settings_window_open {
                ctx.request_repaint_of(super::pages::settings_workspace::viewport_id());
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = ctx;
        if self.lastfm_user.is_none() {
            return;
        }
        let Some(t) = self.playing_track().filter(|_| self.playing() && !self.buffering) else { return };
        let pos = self.audio.status.position();
        let dur = Duration::from_millis(self.audio.status.duration_ms.load(Ordering::Relaxed));
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let play = crate::lastfm::Scrobble {
            artist: t.artists.first().map(|a| a.name.clone()).unwrap_or_default(),
            track: t.title.clone(),
            album: t.album.as_ref().map(|a| a.name.clone()),
            duration: (!dur.is_zero()).then_some(dur.as_secs() as u32),
            timestamp: now - pos.as_secs() as i64,
        };
        if play.artist.is_empty() {
            return;
        }
        let http = self.backend.http();
        if self.scrobble.is_none_or(|(g, _)| g != self.generation) {
            self.scrobble = Some((self.generation, false));
            let p = play.clone();
            self.backend.spawn(async move { crate::lastfm::now_playing(&http, &p).await });
            return;
        }
        if dur >= Duration::from_secs(30) && pos >= (dur / 2).min(Duration::from_secs(240)) && self.scrobble.is_some_and(|(_, done)| !done) {
            self.scrobble = Some((self.generation, true));
            self.backend.spawn(async move { crate::lastfm::scrobble(&http, play).await });
        }
    }

    /// The Dock menu: show what's playing, and act on its clicks like the media keys.
    /// The menu bar's commands (`menubar`).
    pub(super) fn sync_menubar(&mut self, ctx: &egui::Context) {
        use crate::menubar::Cmd;
        for cmd in crate::menubar::take() {
            match cmd {
                Cmd::Settings => self.go(Page::Settings),
                Cmd::Quit => self.quit(ctx),
                Cmd::Toggle => self.toggle(),
                Cmd::Next => self.next(),
                Cmd::Prev => self.prev(),
                Cmd::VolumeUp | Cmd::VolumeDown => {
                    let step = if cmd == Cmd::VolumeUp { 0.05 } else { -0.05 };
                    self.audio.set_volume((self.audio.volume() + step).clamp(0.0, 1.0));
                }
                Cmd::Lyrics => self.toggle_lyrics(),
                Cmd::UpNext => {
                    if self.np_open {
                        self.np_tab = if self.np_tab == NpTab::UpNext { NpTab::Art } else { NpTab::UpNext };
                    } else {
                        self.queue_open = !self.queue_open;
                        if self.queue_open {
                            self.lyrics_drawer = false;
                        }
                    }
                }
                Cmd::Mini => self.actions.push(Action::Mini(!self.mini.target())),
            }
        }
    }

    pub(super) fn sync_dock(&mut self, ctx: &egui::Context) {
        crate::dock::set_state(self.playing_track().map(|t| t.title.as_str()), self.playing() || self.buffering);
        for cmd in crate::dock::take() {
            match cmd {
                crate::dock::Cmd::Toggle => self.toggle(),
                crate::dock::Cmd::Next => self.next(),
                crate::dock::Cmd::Prev => self.prev(),
                crate::dock::Cmd::Show => self.show_window(ctx),
            }
        }
    }

    pub(in crate::ui) fn lastfm_sign_in(&mut self) {
        if self.lastfm_busy.swap(true, Ordering::Relaxed) {
            return;
        }
        self.lastfm_error = None;
        let (busy, result, http, backend) = (self.lastfm_busy.clone(), self.lastfm_result.clone(), self.backend.http(), self.backend.clone());
        self.backend.spawn(async move {
            let r = crate::lastfm::sign_in(&http).await.map_err(|e| format!("{e:#}"));
            *result.lock_unpoisoned() = Some(r);
            busy.store(false, Ordering::Relaxed);
            backend.wake();
        });
    }

    pub(in crate::ui) fn lastfm_sign_out(&mut self) {
        crate::lastfm::sign_out();
        self.lastfm_user = None;
        self.lastfm_error = None;
        self.scrobble = None;
    }

    /// Update checks: a few seconds after launch, then every six hours. A downloaded update is
    /// only offered as a notice; nothing installs until the user restarts for it.
    pub(super) fn tick_updates(&mut self, ctx: &egui::Context, now: f64) {
        use crate::update::{State, Updater};
        if self.updater.is_none() {
            let c = ctx.clone();
            self.updater = Some(Updater::new(self.backend.data_dir(), move || {
                c.request_repaint_of(egui::ViewportId::ROOT);
                #[cfg(target_os = "macos")]
                {
                    let settings = super::pages::settings_workspace::viewport_id();
                    if c.input(|input| input.raw.viewports.contains_key(&settings)) {
                        c.request_repaint_of(settings);
                    }
                }
            }));
        }
        let Some(u) = self.updater.clone() else { return };
        let due = match self.update_checked {
            None => now > 3.0,
            Some(t) => now - t > 6.0 * 3600.0 && !matches!(u.state(), State::Ready { .. }),
        };
        let enabled = updatable() && dev_var("YTM_BACKGROUND").is_none_or(|_| dev_var("YTM_UPDATE_FORCE").is_some() || dev_var("YTM_UPDATE_FEED").is_some());
        if enabled && due {
            self.update_checked = Some(now);
            u.check();
        } else if enabled {
            // An idle app doesn't repaint on its own: wake up when the next check is due.
            let next = self.update_checked.map_or(3.0, |t| t + 6.0 * 3600.0);
            ctx.request_repaint_after(Duration::from_secs_f64((next - now).max(0.5) + 0.1));
        }
        if let State::Ready { version, .. } = u.state()
            && !self.update_announced
        {
            self.update_announced = true;
            self.notes_dialog = Some(notes::NotesDialog { version, ready: true });
        }
    }

    /// Close the app so the downloaded update installs, then relaunch it.
    pub(super) fn restart_to_update(&mut self, ctx: &egui::Context) {
        self.restart_for_update = true;
        self.quit(ctx);
    }

    /// Close and start again, e.g. so a new proxy setting takes effect.
    pub(super) fn restart(&mut self, ctx: &egui::Context) {
        self.restart_app = true;
        self.quit(ctx);
    }

    /// Stop playback and close the app.
    pub(super) fn quit(&mut self, ctx: &egui::Context) {
        crate::dock::stop_activity();
        self.audio.send(crate::audio::AudioCmd::Stop);
        self.exiting = true;
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
    }

    /// On macOS, clicking the window close button hides the window to the background
    /// like native apps (e.g. Apple Music / Spotify), keeping playback alive.
    /// On Windows and other non-macOS platforms, closing the window quits the application.
    pub(super) fn tray_window(&mut self, ctx: &egui::Context) {
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && !self.exiting {
            #[cfg(target_os = "macos")]
            {
                let root = egui::ViewportId::ROOT;
                ctx.send_viewport_cmd_to(root, egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd_to(root, egui::ViewportCommand::Visible(false));
                self.window_hidden = true;
            }
            #[cfg(not(target_os = "macos"))]
            {
                self.quit(ctx);
            }
        }
    }

    /// Bring the window back (from hidden) and to the front.
    pub(super) fn show_window(&mut self, ctx: &egui::Context) {
        self.window_hidden = false;
        let root = egui::ViewportId::ROOT;
        ctx.send_viewport_cmd_to(root, egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd_to(root, egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd_to(root, egui::ViewportCommand::Focus);
    }

    /// Download the media controls' cover through our own client, into a file.
    pub(super) fn fetch_media_cover(&self, video_id: String, url: String) {
        let (slot, b) = (self.media_cover.clone(), self.backend.clone());
        let dir = self.backend.data_dir().join("media-cover");
        let generation = crate::downloads::cache_generation();
        self.backend.spawn(async move {
            let res = async {
                let bytes = b.http().get(&url).send().await?.error_for_status()?.bytes().await?;
                // A new name per song, so Windows doesn't show a cached older cover.
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir)?;
                let path = dir.join(format!("{video_id}.jpg"));
                anyhow::ensure!(crate::downloads::write_cache(generation, &path, &bytes), "media cover not cached");
                anyhow::Ok(path)
            }
            .await;
            match res {
                Ok(path) => {
                    *slot.lock_unpoisoned() = Some((video_id, format!("file://{}", path.display())));
                    b.wake();
                }
                Err(e) => log::debug!("media cover: {e:#}"),
            }
        });
    }
}
