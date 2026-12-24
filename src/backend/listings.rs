//! Check YouTube Music videos before publishing a list. Preserve the listed IDs
//! for likes and playlist edits. Playback reuses the verified song.

use std::collections::HashSet;
use std::future::ready;

use futures_util::{Stream, StreamExt, stream};

use super::{Backend, Collection, Resp, Track, ytm};
use crate::sync::MutexExt;

const LOOKUPS: usize = 6;
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(LOOKUPS);

impl Backend {
    /// Older downloads can be indexed under the video itself. Use the local
    /// audio directly in that case, without asking YouTube for a match.
    pub(crate) fn known_song(&self, video: &Track) -> Option<Track> {
        if !video.music_video {
            return None;
        }
        if crate::downloads::path(&video.id).is_some() {
            return Some(Track { music_video: false, ..video.clone() });
        }
        if let Some(song) = crate::downloads::song_for(&video.id) {
            return Some(song);
        }
        let epoch = self.api.epoch();
        let songs = self.songs.lock_unpoisoned();
        [true, false].into_iter().find_map(|premium| songs.get(&(video.id.clone(), epoch, premium))?.get()?.clone())
    }

    /// Only official videos need a lookup. Ordinary songs don't need network
    /// checks. Failed lookups are omitted this time and remain retryable.
    async fn playable(&self, track: &Track) -> bool {
        if !track.music_video || self.known_song(track).is_some() {
            return true;
        }
        let Ok(_permit) = SLOTS.acquire().await else { return false };
        matches!(tokio::time::timeout(super::PLAY_SONG_WAIT, self.match_video(track)).await, Ok(Ok(Some(_))))
    }

    /// Keep each row's accompanying data (set ID, original position, etc.)
    /// attached while lookups run concurrently and finish out of order.
    fn checked_rows<'a, T: 'a>(
        &'a self,
        rows: impl Iterator<Item = (Track, T)> + 'a,
    ) -> impl Stream<Item = Option<(Track, T)>> + 'a {
        stream::iter(rows)
            .map(move |row| async move { self.playable(&row.0).await.then_some(row) })
            .buffered(LOOKUPS)
    }

    pub(super) async fn check_tracks(&self, tracks: &mut Vec<Track>) {
        if tracks.iter().any(|t| t.music_video) {
            let rows = std::mem::take(tracks).into_iter().zip(std::iter::repeat(()));
            *tracks = self.checked_rows(rows).filter_map(|r| ready(r.map(|(t, _)| t))).collect().await;
        }
    }

    pub(super) async fn check_queue(&self, queue: &mut ytm::ServerQueue) -> bool {
        if !queue.tracks.iter().any(|t| t.music_video) {
            return queue.index < queue.tracks.len();
        }
        let rows = std::mem::take(&mut queue.tracks).into_iter().zip(0..);
        let mut checked = self.checked_rows(rows).filter_map(ready);
        let mut index = None;
        while let Some((track, original)) = checked.next().await {
            if original == queue.index {
                index = Some(queue.tracks.len());
            }
            queue.tracks.push(track);
        }
        // Never pick up a different song in place of an unsupported selection.
        let Some(index) = index else { return false };
        queue.index = index;
        true
    }

    pub(super) async fn check_collection(&self, c: &mut Collection) {
        if c.is_album {
            self.check_tracks(&mut c.tracks).await;
        } else if c.tracks.iter().any(|t| t.music_video) {
            let rows = std::mem::take(&mut c.tracks).into_iter().zip(std::mem::take(&mut c.set_ids));
            (c.tracks, c.set_ids) = self.checked_rows(rows).filter_map(ready).unzip().await;
        }
        c.finish_filtering();
    }

    /// Send the first playable rows immediately, then append in playlist order.
    /// Use the source row count for pagination, even when a whole page is hidden.
    pub(super) async fn stream_playlist(&self, id: String, load: u64, me: bool) -> anyhow::Result<Resp> {
        let epoch = self.api.epoch();
        let start = ytm::playlist_start(&self.api, &id, me, None).await?;
        self.send_playlist(start, load, me, epoch).await
    }

    async fn send_playlist(
        &self,
        (mut c, mut token, limit): (Collection, Option<String>, usize),
        load: u64,
        me: bool,
        epoch: u64,
    ) -> anyhow::Result<Resp> {
        let id = c.id.clone();
        let mut tracks = std::mem::take(&mut c.tracks);
        let mut set_ids = std::mem::take(&mut c.set_ids);
        let mut header = Some(c);
        let mut have = 0;
        let mut seen = HashSet::new();
        loop {
            let rows = tracks.into_iter().zip(set_ids).take(limit - have);
            let mut left = rows.len();
            have += left;
            token = token.filter(|t| have < limit && seen.insert(t.clone()));
            let mut batches = self.checked_rows(rows).ready_chunks(100);
            loop {
                let batch = batches.next().await.unwrap_or_default();
                anyhow::ensure!(self.api.epoch() == epoch, "Your YouTube Music account changed");
                left -= batch.len();
                let more = left > 0 || token.is_some();
                let (tracks, set_ids): (Vec<_>, Vec<_>) = batch.into_iter().flatten().unzip();
                if !tracks.is_empty() || !more {
                    let response = if let Some(mut c) = header.take() {
                        c.tracks = tracks;
                        c.set_ids = set_ids;
                        if !more {
                            c.finish_filtering();
                        }
                        Resp::Collection { load, c, more }
                    } else {
                        Resp::CollectionMore { id: id.clone(), load, tracks, set_ids, more }
                    };
                    if !more {
                        return Ok(response);
                    }
                    let _ = self.tx.send(response);
                    self.wake();
                }
                if left == 0 {
                    break;
                }
            }
            let Some(next) = token.take() else { return Ok(Resp::ended(id, load)) };
            (tracks, set_ids, token) = ytm::playlist_more(&self.api, &next, me).await?;
        }
    }
}

impl Collection {
    pub(crate) fn finish_filtering(&mut self) {
        if self.count.is_some() {
            self.count = Some(self.tracks.len() as u64);
        }
        if !self.track_dates.is_empty() {
            let ids: HashSet<_> = self.tracks.iter().map(|t| &t.id).collect();
            self.track_dates.retain(|id, _| ids.contains(id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::TrackDates;
    use crate::model::Link;
    use std::sync::Arc;

    fn backend() -> (Backend, crossbeam_channel::Receiver<Resp>) {
        let dir = std::env::temp_dir().join(format!("dawnfm-listing-test-{}", std::process::id()));
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut backend = Backend::new(dir.clone(), tx, crate::audio::AudioHandle::dummy(), Arc::new(|| {})).unwrap();
        backend.api = Arc::new(crate::ytmapi::Api::anonymous(&dir));
        (backend, rx)
    }

    fn track(id: &str, music_video: bool) -> Track {
        Track {
            id: id.into(), title: id.into(), artists: vec![Link { name: "Artist".into(), id: None }],
            album: None, duration: Some(201), thumbs: vec![], track_nr: None, plays: None, music_video, explicit: false,
        }
    }

    #[test]
    fn playlist_and_queue_keep_verified_videos_and_original_positions() {
        let (backend, rx) = backend();
        let epoch = backend.api.epoch();
        for (id, song) in [("no-song", None), ("paired", Some(track("audio", false)))] {
            backend.songs.lock_unpoisoned().insert((id.into(), epoch, false), Arc::new(tokio::sync::OnceCell::new_with(Some(song))));
        }
        let tracks = vec![track("no-song", true), track("paired", true), track("song", false), track("paired", true)];
        let collection = || Collection {
            id: "PL".into(), title: "Playlist".into(), is_album: false, save_id: None, subtitle: String::new(),
            description: None, owned: true, artists: vec![], thumbs: vec![], count: Some(4),
            set_ids: (0..4).map(|i| Some(format!("set{i}"))).collect(),
            track_dates: tracks.iter().map(|t| (t.id.clone(), TrackDates::default())).collect(),
            tracks: tracks.clone(),
        };
        backend.rt.block_on(async {
            let mut c = collection();
            backend.check_collection(&mut c).await;
            assert_eq!(c.tracks, tracks[1..]);
            assert_eq!(c.set_ids, collection().set_ids[1..]);
            assert_eq!(c.count, Some(3));
            assert!(!c.track_dates.contains_key("no-song"));
            assert!(c.track_dates.contains_key("paired"));
            assert_eq!(backend.known_song(&c.tracks[0]).unwrap().id, "audio");
            let resp = backend.send_playlist((collection(), None, 4), 1, false, epoch).await.unwrap();
            let Resp::Collection { c: streamed, more: false, .. } = resp else { panic!() };
            assert_eq!(streamed.set_ids, c.set_ids);
            assert_eq!(streamed.tracks, c.tracks);
            // Skip a fully filtered first batch; the next row must still
            // arrive with the playlist header and its original set ID.
            let mut delayed = collection();
            delayed.tracks = vec![tracks[0].clone(); 100];
            delayed.tracks.push(tracks[2].clone());
            delayed.set_ids = (0..101).map(|i| Some(format!("row{i}"))).collect();
            let resp = backend.send_playlist((delayed, None, 101), 2, false, epoch).await.unwrap();
            let Resp::Collection { c: delayed, more: false, .. } = resp else { panic!() };
            assert!(rx.is_empty());
            assert_eq!(delayed.tracks, tracks[2..3]);
            assert_eq!(delayed.set_ids, [Some("row100".into())]);
            let mut queue = ytm::ServerQueue { tracks: tracks.clone(), index: 3, watched_at: 99 };
            assert!(backend.check_queue(&mut queue).await);
            assert_eq!(queue.index, 2);
            assert_eq!(queue.tracks, c.tracks);
            let mut unsupported = ytm::ServerQueue { tracks: tracks.clone(), index: 0, watched_at: 99 };
            assert!(!backend.check_queue(&mut unsupported).await);
        });
    }
}
