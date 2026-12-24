//! Playing the queue: starting songs, Next and Back, pausing and seeking, picking up
//! after a dropped download, the art and lyrics that follow a song, and
//! the session kept across launches and devices.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::audio::AudioCmd;
use crate::backend::{self, Req};
use crate::lyrics::Lyrics;
use crate::model::Track;
use crate::sync::MutexExt;

use super::queue::QueueFill;
use super::{App, MixFrom, PlayingAs, Session, jam, lyric_prefs};

/// Where in the blend the two songs trade places: the outgoing one holds its level for
/// the first 30% (see `audio::mix_handoff`) and the curves are mirrors, so the next song
/// becomes the louder of the two at 65% of the mix. That's when the player follows it.
const MIX_SWITCH: f32 = 0.65;

impl Session {
    /// Older queues may include videos that were never matched. Restore the
    /// actual song when available, and never apply a seek to a different row.
    fn restore_songs(&mut self, backend: &backend::Backend) {
        let mut position = 0;
        let mut selected = false;
        let mut row = 0;
        self.queue.retain_mut(|track| {
            let i = row;
            row += 1;
            if track.music_video {
                let playing = (i == self.index).then(|| self.playing_as.take()).flatten();
                let Some(song) = playing.filter(|s| !s.music_video).or_else(|| backend.known_song(track)) else {
                    return false;
                };
                *track = song;
            }
            position += usize::from(i < self.index);
            selected |= i == self.index;
            true
        });
        self.index = position.min(self.queue.len().saturating_sub(1));
        if !selected {
            self.position_ms = 0;
            self.duration_ms = 0;
            self.playing_as = None;
        }
    }
}

impl App {
    pub fn current(&self) -> Option<&Track> {
        self.queue.current()
    }

    /// The lyrics shown for the current song: the song's pick, then the listener's order.
    fn lyric_choice(&self) -> Option<&Lyrics> {
        let (id, set) = self.lyrics.as_ref()?;
        set.get(self.lyric_prefs.choose(id, set)?)
    }

    /// Lyrics have loaded, and no enabled source has any.
    pub(super) fn no_lyrics(&self) -> bool {
        self.lyrics.is_some() && self.lyric_choice().is_none()
    }

    /// Ask for romanization/translation of the shown source once, when they're switched on
    /// and some line needs one the lyrics don't ship.
    pub(super) fn request_lyric_extras(&mut self) {
        if !(self.show_roman || self.show_trans) {
            return;
        }
        let Some(l) = self.lyric_choice() else { return };
        // A Sinhala song is shown as written: nothing to ask for.
        if l.lines.iter().any(|x| crate::translate::sinhala(&x.text)) {
            return;
        }
        let Some((id, _)) = &self.lyrics else { return };
        let target = self.lyric_prefs.target.clone();
        let want = (id.clone(), l.provider.key().to_owned(), target.clone());
        if self.extras_asked.as_ref() == Some(&want) {
            return;
        }
        let needs = l.lines.iter().any(|x| {
            !x.instrumental
                && !x.text.trim().is_empty()
                && ((self.show_roman && x.romanization.is_none() && crate::translate::non_latin(&x.text))
                    || (self.show_trans && lyric_prefs::shipped_translation(x, &target).is_none()))
        });
        let req = needs.then(|| Req::LyricsExtras {
            video_id: id.clone(),
            source: l.provider.key().to_owned(),
            lines: l.lines.iter().map(|x| if x.instrumental { String::new() } else { x.text.clone() }).collect(),
            lang: l.language.clone(),
            target,
        });
        self.extras_asked = Some(want);
        if let Some(r) = req {
            self.backend.request(r);
        }
    }

    pub(super) fn current_id(&self) -> Option<&str> {
        self.current().map(|t| t.id.as_str())
    }

    /// The song version standing in for the current music video. Only for the play it
    /// came with: a new play, or a queue that changed under it, leaves it behind.
    pub(super) fn playing_as(&self) -> Option<&Track> {
        self.playing_as.as_ref().filter(|p| p.generation == self.generation && self.current_id() == Some(p.listed.as_str())).map(|p| &p.song)
    }

    /// What actually plays: the current track, or the song version standing in for it.
    /// Lyrics, Last.fm, Discord, media controls and Now playing's actions go
    /// by this (timing, length and title are the upload's own); lists and the queue keep
    /// the track as listed.
    pub(super) fn playing_track(&self) -> Option<&Track> {
        self.playing_as().or(self.current())
    }

    pub(super) fn playing_id(&self) -> Option<&str> {
        self.playing_track().map(|t| t.id.as_str())
    }

    /// The outgoing song of an Automix handoff, while it is still the louder of the
    /// two: its tail keeps the player until the next song has taken over.
    pub(super) fn mix_hold(&self) -> Option<&MixFrom> {
        self.mix_from.as_ref().filter(|h| !h.released)
    }

    /// The blend is under way: the handoff exists until both of its halves have played.
    pub(super) fn mixing(&self) -> bool {
        self.mix_from.as_ref().is_some_and(|h| h.started && self.audio.status.mixing())
    }

    /// That song's progress, in seconds: its tail runs out as the mix goes on.
    pub(super) fn mix_hold_pos(&self, h: &MixFrom) -> f32 {
        self.audio.status.outgoing_position().as_secs_f32().min(h.total)
    }

    /// Note where the handoff has got to; true on the frame the next song becomes the
    /// louder one and takes the screen over (see `MIX_SWITCH`).
    pub(super) fn watch_mix(&mut self) -> bool {
        let pos = self.audio.status.position().as_secs_f32();
        let Some(h) = &mut self.mix_from else { return false };
        if let Some(duration) = self.audio.status.mix_duration(self.generation) {
            h.started = true;
            h.mix = duration;
        }
        let switch = h.started && !h.released && pos >= h.mix * MIX_SWITCH;
        if switch {
            h.released = true;
        }
        switch
    }

    /// The handoff's whole blend has played: the transition is over.
    pub(super) fn mix_over(&self) -> bool {
        self.mix_from.as_ref().is_some_and(|h| h.started && !self.audio.status.mixing())
    }

    /// The song the player shows: a handoff's outgoing one while it's still the louder,
    /// then whatever actually plays.
    pub(super) fn shown(&self) -> Option<&Track> {
        self.mix_hold().map(|h| &h.track).or_else(|| self.playing_track())
    }

    /// The next song has taken the blend over: its art, lyrics and media info follow.
    pub(super) fn release_mix(&mut self) {
        if let Some(track) = self.playing_track().cloned() {
            self.show_in_media(&track);
            self.request_art();
            self.refresh_lyrics(track);
        }
    }

    /// A music video is only playable as its matching song version.
    pub(super) fn song_of(&self, t: &Track) -> Option<Track> {
        t.music_video.then(|| t.clone())
    }

    /// The song is waiting for audio: still opening, or its buffer ran dry.
    pub(super) fn loading_audio(&self) -> bool {
        self.buffering || self.audio.status.starved()
    }

    pub fn playing(&self) -> bool {
        self.audio.status.playing.load(Ordering::Relaxed)
    }

    /// Fetch the current song's art for the background and accent, plus hi-res cover for sharp Now Playing / fullscreen.
    pub(super) fn request_art(&mut self) {
        let Some(track) = self.current().cloned() else { return };
        self.prefetch_hi_res_cover(&track);
        if self.art_key.as_deref() == Some(track.id.as_str()) {
            return;
        }
        if let Some(url) = backend::art_url(&track) {
            let key = track.id.clone();
            self.backend.request(Req::Art { key, url });
        }
    }

    fn prefetch_hi_res_cover(&self, track: &Track) {
        // Local covers are loaded directly by the image loader and backdrop.
        if crate::downloads::path(&track.id).is_some() {
            return;
        }
        let mut seen = std::collections::HashSet::new();
        let mut urls = Vec::new();
        for px in [1600, 1200, 960, 720, 544] {
            if let Some(t) = crate::model::pick_thumb(&track.thumbs, px) {
                let url = crate::model::sized(&t.url, px);
                if seen.insert(url.clone()) {
                    urls.push(url);
                }
            }
        }
        if !urls.is_empty() {
            crate::images::prefetch_thumbs(&self.backend, urls);
        }
    }

    pub(super) fn play_list(&mut self, tracks: Vec<Track>, start: usize) {
        self.play_list_filling(tracks, start, None, false);
    }

    /// `fill`: the queue is a playlist still coming in, and its other songs follow.
    pub(super) fn play_list_filling(&mut self, tracks: Vec<Track>, start: usize, fill: Option<QueueFill>, shuffled: bool) {
        let started = if shuffled {
            self.queue.replace_shuffled(tracks, fill)
        } else {
            self.queue.replace(tracks, start, fill)
        };
        if !started {
            return;
        }
        // Whatever was about to play doesn't.
        self.play_pending = None;
        self.play_current();
    }

    /// Put last session's queue back, paused at the saved position, without loading audio.
    pub(super) fn restore_session(&mut self, json: &str) {
        let Ok(mut s) = serde_json::from_str::<Session>(json) else { return };
        if s.index >= s.queue.len() {
            return;
        }
        s.restore_songs(&self.backend);
        let Some(track) = s.queue.get(s.index).cloned() else { return };
        self.queue.adopt(s.queue, s.index);
        let shown = s.playing_as.clone().unwrap_or_else(|| track.clone());
        self.playing_as = s.playing_as.map(|song| PlayingAs { generation: self.generation, listed: track.id.clone(), song });
        let dur = shown.duration.map_or(s.duration_ms, |d| d as u64 * 1000);
        self.audio.status.duration_ms.store(dur, Ordering::Relaxed);
        self.audio.status.position_ms.store(s.position_ms, Ordering::Relaxed);
        self.resume_at = Some(Duration::from_millis(s.position_ms));
        self.listened_at = s.listened_at;
        self.request_art();
        self.backend.request(Req::Lyrics(Box::new(shown)));
    }

    /// Ask for the queue YouTube Music keeps across devices when the app starts and
    /// whenever its window comes back into focus with nothing playing, so a song
    /// started on the phone is here to carry on with.
    pub(super) fn sync_server_queue(&mut self, ctx: &egui::Context, now: f64) {
        if self.playing() {
            self.listened_at = unix_now();
        }
        let focused = ctx.input(|i| i.focused);
        let refocused = focused && !std::mem::replace(&mut self.was_focused, focused);
        let idle = !self.playing() && !self.buffering && !self.jam.active() && self.smoke.is_none();
        let due = self.queue_checked.is_none_or(|t| refocused && now - t > 60.0);
        if self.logged_in && idle && due && std::env::var_os("YTM_SMOKE").is_none() {
            self.queue_checked = Some(now);
            self.backend.request(Req::ServerQueue);
        }
    }

    /// Take up what another device was playing, paused at its start like a restored
    /// session, when it played there after anything played here.
    pub(super) fn adopt_server_queue(&mut self, q: crate::ytm::ServerQueue) {
        let Some(track) = q.tracks.get(q.index).cloned() else { return };
        let idle = !self.playing() && !self.buffering && !self.jam.active();
        // A minute's slack: this app's own plays reach that queue too.
        if !idle || q.watched_at <= self.listened_at + 60 || self.current_id() == Some(track.id.as_str()) {
            return;
        }
        log::info!("picking up {} from another device ({} in its queue)", track.id, q.tracks.len());
        self.queue.adopt(q.tracks, q.index);
        // Not a new play: an old song version mustn't come back with its video.
        self.playing_as = None;
        self.queue_source = None;
        self.listened_at = q.watched_at;
        self.audio.send(AudioCmd::Stop);
        self.audio.status.duration_ms.store(track.duration.map_or(0, |d| d as u64 * 1000), Ordering::Relaxed);
        self.audio.status.position_ms.store(0, Ordering::Relaxed);
        self.resume_at = Some(Duration::ZERO);
        self.resume_counts = true;
        self.request_art();
        self.backend.request(Req::Lyrics(Box::new(track.clone())));
        self.toast(format!("Picked up \"{}\" from your other device. Press play to carry on.", track.title));
    }

    pub(super) fn session_json(&self) -> Option<String> {
        let (queue, index) = self.queue.saved()?;
        let from = self.queue.index? - index;
        let queue = queue.iter().enumerate()
            .filter(|(i, _)| *i <= index || !self.queue.is_recommendation(from + i))
            // Save matches with the queue so a cold start needs no searches.
            .map(|(i, track)| {
                if i == index && self.playing_as().is_some() {
                    track.clone()
                } else {
                    self.backend.known_song(track).unwrap_or_else(|| track.clone())
                }
            })
            .collect();
        serde_json::to_string(&Session {
            queue,
            index,
            position_ms: self.audio.status.position().as_millis() as u64,
            duration_ms: self.audio.status.duration_ms.load(Ordering::Relaxed),
            listened_at: if self.playing() { unix_now() } else { self.listened_at },
            playing_as: self.playing_as().cloned(),
        })
        .ok()
    }

    /// The song's download failed partway: pick it up where it stopped from a fresh
    /// stream, rather than letting it end early and skip to the next one. If that keeps
    /// failing, stay on the song, ready to resume from there.
    pub(super) fn recover(&mut self, at: Duration, reason: &str) {
        const MAX_RECOVERIES: u32 = 3;
        if self.recoveries < MAX_RECOVERIES {
            self.recoveries += 1;
            let delay = Duration::from_millis(500 * u64::from(self.recoveries));
            log::warn!(
                "playback interrupted at {at:?} ({reason}); reopening in {delay:?} (try {})",
                self.recoveries
            );
            crate::proxy::rebuild_http();
            self.audio.status.position_ms.store(at.as_millis() as u64, Ordering::Relaxed);
            self.buffering = true;
            self.pending_recover = Some((at, std::time::Instant::now() + delay));
            return;
        }
        self.pending_recover = None;
        log::warn!("playback interrupted at {at:?} ({reason}); giving up");
        // The player has already run dry; Stop would also reset the position to 0:00.
        self.audio.status.position_ms.store(at.as_millis() as u64, Ordering::Relaxed);
        self.resume_at = Some(at);
        self.buffering = false;
        let title = self.current().map(|t| t.title.clone()).unwrap_or_default();
        self.toast(format!("Lost the connection while playing \"{title}\". Press play to pick up where it stopped."));
    }

    /// The song can't start without a connection. A downloaded song further on plays
    /// meanwhile; otherwise this one starts by itself when the connection is back.
    pub(super) fn wait_for_connection(&mut self) {
        let (at, _) = self.last_play;
        let title = self.current().map(|t| t.title.clone()).unwrap_or_default();
        let saved = |t: &Track| crate::downloads::path(&t.id).is_some() || crate::downloads::song_for(&t.id).is_some();
        // Partway through a song, or in a jam, stay with it.
        if at.is_zero() && !self.jam.active() && self.queue.advance_to(saved) {
            self.toast("You're offline. Playing the next downloaded song.");
            return self.play_current();
        }
        self.audio.status.position_ms.store(at.as_millis() as u64, Ordering::Relaxed);
        self.buffering = true;
        self.waiting_online = Some(at);
        self.backend.request(Req::WaitOnline { generation: self.generation });
        self.toast(format!("You're offline. \"{title}\" will play when the connection is back."));
    }

    pub(super) fn on_online(&mut self, generation: u64) {
        if generation == self.generation
            && let Some(at) = self.waiting_online.take()
        {
            log::info!("connection back; playing from {at:?}");
            self.recoveries = 0;
            self.play_current_at(at, self.last_play.1);
        }
    }

    pub(super) fn play_current(&mut self) {
        self.recoveries = 0;
        self.pending_recover = None;
        self.play_current_at(Duration::ZERO, true);
    }

    /// Start the current track, opened directly at `at` so nothing plays from 0:00 first.
    /// `report`: a new play for the account's history (not picking up last session's song).
    pub(super) fn play_current_at(&mut self, at: Duration, report: bool) {
        self.pending_recover = None;
        self.waiting_online = None;
        let Some(track) = self.current().cloned() else { return };
        self.last_play = (at, report);
        // A natural Automix handoff keeps the outgoing song on screen until the next one
        // is louder (see `MixFrom`); any other play switches at once.
        let mixing = self.pending_mix.is_some();
        if !mixing {
            self.mix_from = None;
        }
        // Picking up mid-song (a resume, a download that broke off): keep the matching
        // song version and its position.
        let carried = if at.is_zero() || self.jam.active() { None } else { self.playing_as().cloned() };
        self.queue.started();
        self.resume_at = None;
        self.resume_counts = false;
        self.generation += 1;
        self.audio.status.wanted_gen.store(self.generation, Ordering::Relaxed);
        self.audio_info = None;
        let shown = carried.clone().unwrap_or_else(|| track.clone());
        self.audio.status.duration_ms.store(shown.duration.map_or(0, |d| d as u64 * 1000), Ordering::Relaxed);
        // A song running into the next crossfades (so does Next, when that's switched
        // on); going back or picking a song cuts over.
        self.audio.send(if self.handoff && at.is_zero() { AudioCmd::Handoff } else { AudioCmd::Stop });
        self.buffering = true;
        self.seek_drag = None;
        // A carried song version goes with its listed music-video track.
        let song_of = if carried.is_none() { self.song_of(&track) } else { None };
        self.playing_as = carried.clone().map(|song| PlayingAs { generation: self.generation, listed: track.id.clone(), song });
        self.backend.request(Req::Play {
            video_id: track.id.clone(),
            generation: self.generation,
            at,
            report,
            extra: Box::new(crate::backend::PlayExtra {
                song_of,
                song: carried,
                track: Some(track.clone()),
            }),
        });
        if mixing {
            // The outgoing song keeps the art, lyrics and media info it still deserves.
        } else {
            self.show_in_media(&shown);
            // Background art follows the track; lyrics and segments, what plays.
            self.request_art();
            self.refresh_lyrics(shown);
        }
        if !mixing && let Some(m) = &mut self.media {
            m.set_playback(true, at);
        }
        self.top_up();
    }

    /// The playing track's title, artist and length for the system's media controls,
    /// with the listed track's art (what the app shows too).
    pub(super) fn show_in_media(&mut self, shown: &Track) {
        let Some(track) = self.current().cloned() else { return };
        let Some(m) = &mut self.media else { return };
        // Windows fetches a cover URL on its own, through its own proxy setting only.
        let by_url = matches!(crate::proxy::active(), crate::proxy::Setting::System);
        let art = backend::art_url(&track);
        m.set_track(&shown.title, &shown.artist_line(), shown.album.as_ref().map(|a| a.name.as_str()), art.as_deref().filter(|_| by_url), shown.duration);
        if !by_url && let Some(url) = art {
            self.fetch_media_cover(track.id.clone(), url);
        }
    }

    /// Lyrics for `playing`.
    pub(super) fn refresh_lyrics(&mut self, playing: Track) {
        self.lyrics = None;
        self.lyrics_extras = None;
        self.extras_asked = None;
        self.lyric_view.reset();
        self.backend.request(Req::Lyrics(Box::new(playing)));
    }

    /// Keep the queue topped up so autoplay never stalls at the end; a playlist still
    /// coming in goes first.
    pub(super) fn top_up(&mut self) {
        self.request_smart_shuffle();
        if self.autoplay && !self.radio_pending && !self.queue.smart_shuffle_pending()
            && !self.jam.guest() && self.queue.fill.is_none() && self.queue.at_end()
            && let Some(t) = self.current().cloned()
            // Spotify downloads still play after sign-out, but their radio requires a session.
            && (!crate::spotify::is_spotify_id(&t.id) || self.spotify_user.is_some())
        {
            self.radio_pending = true;
            self.backend.request(Req::Radio { song_of: self.song_of(&t).map(Box::new), seed: t.id });
        }
    }

    pub(crate) fn set_crossfade(&self) {
        // Automix is a crossfade with its own shape, so it needs the length too.
        self.audio.set_automix(self.automix);
        self.audio.set_crossfade(if self.crossfade || self.automix { self.crossfade_secs } else { 0 });
    }

    /// Leave a prepared stream alone while playback is taking ownership of it.
    pub(super) fn prefetch_next(&mut self) {
        if self.buffering {
            return;
        }
        let next = self.queue.upcoming().filter(|t| {
            self.current_id() != Some(t.id.as_str()) && !self.audio.status.starved()
        });
        let target = next.map(|t| (self.generation, t.id.as_str(), self.streaming_quality));
        if self.prefetch_target.as_ref().map(|(g, id, q)| (*g, id.as_str(), *q)) == target {
            return;
        }
        if next.is_some() && !self.playing() {
            if self.prefetch_target.take().is_some() {
                self.backend.prefetch_next(None, self.generation, self.streaming_quality);
            }
            return;
        }
        self.backend.prefetch_next(next, self.generation, self.streaming_quality);
        self.prefetch_target = target.map(|(g, id, q)| (g, id.to_owned(), q));
    }

    pub(super) fn next(&mut self) {
        if self.jam.guest() {
            return jam::request(self, crate::jam::Cmd::Skip);
        }
        if !self.queue.advance() {
            self.queue.wait_for_recommendations();
            return;
        }
        self.play_current();
    }

    pub(super) fn prev(&mut self) {
        if self.jam.guest() {
            return jam::request(self, crate::jam::Cmd::Prev);
        }
        if self.audio.status.position() > Duration::from_secs(3) {
            self.seek_to(Duration::ZERO);
            return;
        }
        if self.queue.back() {
            self.play_current();
        }
    }

    pub(super) fn seek_to(&mut self, at: Duration) {
        if let Some((_, due)) = &mut self.pending_recover {
            self.pending_recover = Some((at, *due));
            self.audio.status.position_ms.store(at.as_millis() as u64, Ordering::Relaxed);
        } else if let Some(start) = &mut self.waiting_online {
            *start = at;
            self.audio.status.position_ms.store(at.as_millis() as u64, Ordering::Relaxed);
        } else if self.resume_at.is_some() {
            // Restored but not loaded yet (nothing for the player to seek): move the start point instead.
            self.resume_at = Some(at);
            self.audio.status.position_ms.store(at.as_millis() as u64, Ordering::Relaxed);
        } else {
            self.audio.send(AudioCmd::Seek(at));
        }
    }

    pub(super) fn toggle(&mut self) {
        if self.queue.index.is_none() {
            return;
        }
        if self.jam.guest() {
            return jam::request(self, crate::jam::Cmd::Toggle);
        }
        // Paused while offline: stay so when the connection returns.
        if let Some(at) = self.waiting_online.take() {
            self.buffering = false;
            self.resume_at = Some(at);
            self.resume_counts = self.last_play.1;
            return;
        }
        if let Some((at, _)) = self.pending_recover.take() {
            self.recoveries = 0;
            crate::proxy::rebuild_http();
            self.play_current_at(at, false);
            return;
        }
        if let Some(at) = self.resume_at {
            // Last session's song, already counted when it started then (unless it was
            // another device's), or a manual retry after losing connection.
            let report = std::mem::take(&mut self.resume_counts);
            self.recoveries = 0;
            crate::proxy::rebuild_http();
            self.play_current_at(at, report);
            return;
        }
        let playing = self.playing();
        // The media controls catch up in `logic` once the player has switched.
        self.audio.send(if playing { AudioCmd::Pause } else { AudioCmd::Resume });
    }

    pub(super) fn shuffle_upcoming(&mut self) {
        if self.jam.guest() {
            return self.toast("Only the host can shuffle the jam");
        }
        if self.can_smart_shuffle() && self.queue.shuffle_enabled() && !self.queue.smart_shuffle_enabled() {
            self.queue.enable_smart_shuffle();
            self.toast("Smart Shuffle on");
            self.request_smart_shuffle();
        } else if self.queue.shuffle_upcoming() {
            self.toast(if self.queue.shuffle_enabled() { "Shuffle on" } else { "Shuffle off" });
            self.prefetch_next();
            self.top_up();
        }
    }

    fn can_smart_shuffle(&self) -> bool {
        self.spotify_mode && self.current_id().is_some_and(|id| id.starts_with("spotify:track:"))
    }

    pub(super) fn shuffle_label(&self) -> &'static str {
        if self.queue.smart_shuffle_enabled() {
            "Smart Shuffle on · click to turn off"
        } else if self.queue.shuffle_enabled() && self.can_smart_shuffle() {
            "Shuffle on · click for Smart Shuffle"
        } else if self.queue.shuffle_enabled() {
            "Shuffle on · click to turn off"
        } else {
            "Shuffle off · click to turn on"
        }
    }

    /// Stop active playback and clear the current queue, track metadata, and Now Playing state.
    pub(in crate::ui) fn clear_playback(&mut self, ctx: &egui::Context) {
        self.backend.prefetch_next(None, self.generation, self.streaming_quality);
        self.prefetch_target = None;
        self.audio.send(AudioCmd::Stop);
        self.generation += 1;
        self.audio.status.wanted_gen.store(self.generation, Ordering::Relaxed);
        self.audio.status.playing.store(false, Ordering::Relaxed);
        self.audio.status.duration_ms.store(0, Ordering::Relaxed);
        self.audio.status.position_ms.store(0, Ordering::Relaxed);
        self.queue = super::queue::Queue::new(self.queue.repeat);
        self.playing_as = None;
        self.mix_from = None;
        self.pending_mix = None;
        self.handoff = false;
        self.resume_at = None;
        self.resume_counts = false;
        self.buffering = false;
        self.skip_streak = 0;
        self.recoveries = 0;
        self.pending_recover = None;
        self.waiting_online = None;
        self.radio_pending = false;
        self.smart_shuffle_round = self.smart_shuffle_round.wrapping_add(1);
        self.queue_source = None;
        self.play_pending = None;
        self.seek_drag = None;
        self.lyrics = None;
        self.lyrics_extras = None;
        self.extras_asked = None;
        self.lyric_view.reset();
        self.audio_info = None;
        self.art_key = None;
        self.accent = crate::theme::BLUE;
        self.dominant = egui::Color32::from_rgb(0x18, 0x14, 0x1c);
        // Drop the old track's cover dissolves and backdrop art so the next track
        // doesn't briefly show the previous song while its own art loads.
        for slot in ["player-bar-art", "np-art", "np-art-fade"] {
            super::widgets::reset_cover_dissolve(ctx, egui::Id::unique(slot));
        }
        if let Some(bg) = &self.bg {
            bg.set_art(crate::art::idle());
        }
        self.scrobble = None;
        if let Some(d) = &self.discord {
            d.set(None);
        }
        self.discord_sent = None;
        *self.media_cover.lock_unpoisoned() = None;
        if let Some(m) = &mut self.media {
            m.set_playback(false, Duration::ZERO);
        }
        self.np_open = false;
    }

    fn request_smart_shuffle(&mut self) {
        if !self.queue.smart_shuffle_enabled() || !self.can_smart_shuffle() || self.jam.guest() {
            return;
        }
        let Some(index) = self.queue.index else { return };
        if self.queue.at_end() && self.queue.is_recommendation(index) {
            return;
        }
        let Some(seed) = self.current_id().map(str::to_owned) else { return };
        let round = self.smart_shuffle_round.wrapping_add(1);
        if self.queue.request_recommendations(round, &seed) {
            self.smart_shuffle_round = round;
            self.backend.request(Req::SmartShuffle { round, seed });
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::model::Track;
    use crate::ui::App;

    fn dummy_track(id: &str) -> Track {
        Track {
            id: id.into(),
            title: "Go Easy".into(),
            artists: vec![],
            album: None,
            duration: Some(180),
            thumbs: vec![],
            track_nr: None,
            plays: None,
            music_video: false,
            explicit: false,
        }
    }

    #[test]
    fn restoring_skips_unmatched_videos_and_keeps_the_right_playhead() {
        let app = App::mock_headless();
        let video = |id| Track { music_video: true, ..dummy_track(id) };
        let mut saved = super::Session {
            queue: vec![video("unmatched"), video("paired"), dummy_track("next")],
            index: 1,
            position_ms: 7500,
            duration_ms: 180000,
            listened_at: 42,
            playing_as: Some(dummy_track("audio")),
        };
        saved.restore_songs(&app.backend);
        assert_eq!(saved.queue, [dummy_track("audio"), dummy_track("next")]);
        assert_eq!((saved.index, saved.position_ms), (0, 7500));
        saved.queue[0] = video("no-song");
        saved.restore_songs(&app.backend);
        assert_eq!(saved.queue, [dummy_track("next")]);
        assert_eq!((saved.index, saved.position_ms), (0, 0));
    }

    #[test]
    fn prefetch_follows_play_next_reordering_removal_and_repeat() {
        use crate::ui::{Action, Repeat};
        let mut app = App::mock_headless();
        app.audio.status.playing.store(true, std::sync::atomic::Ordering::Relaxed);
        app.queue.repeat = Repeat::Off;
        app.queue.replace(vec![dummy_track("one"), dummy_track("two")], 0, None);
        let check = |app: &mut App, expected: Option<&str>| {
            app.prefetch_next();
            assert_eq!(app.prefetch_target.as_ref().map(|(_, id, _)| id.as_str()), expected);
            assert_eq!(app.current_id(), Some("one"));
        };
        check(&mut app, Some("two"));
        app.apply(Action::PlayNext(dummy_track("three")));
        check(&mut app, Some("three"));
        app.queue.move_track(2, 1);
        check(&mut app, Some("two"));
        app.queue.remove(1);
        check(&mut app, Some("three"));
        app.queue.repeat = Repeat::One;
        check(&mut app, None);
        app.queue.repeat = Repeat::Off;
        app.queue.remove(1);
        check(&mut app, None);
        app.queue.enqueue(dummy_track("four"));
        check(&mut app, Some("four"));
    }

    #[test]
    fn system_playhead_sends_a_seek_to_the_active_audio_engine() {
        use crate::audio::{AudioCmd, AudioHandle};
        use souvlaki::{MediaControlEvent, MediaPosition};
        let mut app = App::mock_headless();
        let (tx, rx) = crossbeam_channel::unbounded();
        app.ch.media_rx = rx;
        let (audio, commands) = AudioHandle::dummy_with_commands();
        app.audio = audio;
        app.audio.status.playing.store(true, std::sync::atomic::Ordering::Relaxed);
        app.queue.replace(vec![dummy_track("one")], 0, None);
        let target = Duration::from_millis(120_500);
        tx.send(MediaControlEvent::SetPosition(MediaPosition(target))).unwrap();
        app.pump(&egui::Context::default(), 0.0);
        assert!(matches!(commands.try_recv(), Ok(AudioCmd::Seek(at)) if at == target));
        assert!(commands.is_empty());
    }

    #[test]
    fn system_scrubbing_updates_paused_resume_time_and_clamps_to_track() {
        use souvlaki::{MediaControlEvent, MediaPosition, SeekDirection};
        let mut app = App::mock_headless();
        let (tx, rx) = crossbeam_channel::unbounded();
        app.ch.media_rx = rx;
        app.queue.replace(vec![dummy_track("one")], 0, None);
        app.resume_at = Some(Duration::ZERO);
        let ctx = egui::Context::default();
        let mut send = |event, seconds| {
            tx.send(event).unwrap();
            app.pump(&ctx, 0.0);
            let expected = Duration::from_secs(seconds);
            assert_eq!(app.resume_at, Some(expected));
            assert_eq!(app.audio.status.position(), expected);
            assert!(!app.playing());
        };
        send(MediaControlEvent::SetPosition(MediaPosition(Duration::from_secs(120))), 120);
        send(MediaControlEvent::SeekBy(SeekDirection::Backward, Duration::from_secs(15)), 105);
        send(MediaControlEvent::Seek(SeekDirection::Forward), 115);
        send(MediaControlEvent::SetPosition(MediaPosition(Duration::from_secs(300))), 180);
        send(MediaControlEvent::SeekBy(SeekDirection::Backward, Duration::from_secs(300)), 0);
    }

    #[test]
    fn spotify_radio_requires_a_spotify_session_even_for_a_local_queue() {
        let mut app = App::mock_headless();
        app.autoplay = true;
        app.logged_in = true;
        app.spotify_user = None;
        let id = "spotify:track:6b5P51m8xx2XA6U7sdNZ5E";
        app.queue.replace(vec![dummy_track(id)], 0, None);
        app.top_up();
        assert!(!app.radio_pending);
        assert_eq!(app.current_id(), Some(id));

        app.logged_in = false;
        app.spotify_user = Some("listener".into());
        app.top_up();
        assert!(app.radio_pending);
    }

    #[test]
    fn going_offline_waits_on_the_song_instead_of_skipping_the_queue() {
        let mut app = App::mock_headless();
        app.play_list(vec![dummy_track("vid1"), dummy_track("vid2")], 0);
        let at = Duration::from_secs(75);
        app.play_current_at(at, false);

        app.on_play_error(app.generation, "error sending request".into(), true);
        assert_eq!(app.current_id(), Some("vid1"));
        assert_eq!(app.waiting_online, Some(at));
        assert!(app.buffering);
        assert_eq!(app.skip_streak, 0);

        // An answer for an older play changes nothing; this one's resumes the song.
        app.on_online(app.generation - 1);
        assert_eq!(app.waiting_online, Some(at));
        let waiting = app.generation;
        app.on_online(waiting);
        assert_eq!(app.generation, waiting + 1);
        assert_eq!(app.last_play, (at, false));
        assert!(app.waiting_online.is_none() && app.buffering);

        // Pausing during the wait holds: no music out of nowhere once it's back.
        app.on_play_error(app.generation, "error sending request".into(), true);
        app.toggle();
        assert_eq!(app.resume_at, Some(at));
        assert!(!app.buffering);
        let paused = app.generation;
        app.on_online(paused);
        assert_eq!(app.generation, paused);

        // Online, a song that can't play is still skipped.
        app.toggle();
        app.on_play_error(app.generation, "unavailable".into(), false);
        assert_eq!(app.current_id(), Some("vid2"));
    }

    #[test]
    fn toggle_after_lost_connection_resets_recoveries_and_clears_resume_at() {
        let mut app = App::mock_headless();
        app.play_list(vec![dummy_track("vid1")], 0);
        let at = Duration::from_secs(75);

        // Three automatic recoveries schedule staggered retries before giving up.
        for expected in 1..=3 {
            app.recover(at, "timeout");
            assert_eq!(app.recoveries, expected);
            assert!(app.pending_recover.is_some());
            assert!(app.resume_at.is_none());
        }

        // Fourth interruption exhausts MAX_RECOVERIES and parks on resume_at.
        app.recover(at, "timeout");
        assert_eq!(app.recoveries, 3);
        assert!(app.pending_recover.is_none());
        assert_eq!(app.resume_at, Some(at));
        assert!(!app.buffering);

        // Pressing play must reset the recovery budget instead of leaving recoveries == 3.
        app.toggle();
        assert_eq!(app.recoveries, 0);
        assert!(app.resume_at.is_none());
        assert!(app.buffering);

        // Another interruption gets a fresh recovery attempt rather than giving up immediately.
        app.recover(at, "timeout");
        assert_eq!(app.recoveries, 1);
        assert!(app.pending_recover.is_some());
        assert!(app.resume_at.is_none());

        // Pressing play while a staggered retry is pending retries immediately with reset budget.
        app.toggle();
        assert_eq!(app.recoveries, 0);
        assert!(app.pending_recover.is_none());
        assert!(app.buffering);
    }
}
