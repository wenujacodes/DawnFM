//! The play queue: its songs, the one playing, repeat, and the songs of a playlist
//! still coming in. Only the state: the app starts the songs these pick, prefetches,
//! and asks for radio.

use std::collections::{BTreeSet, HashSet};

use crate::model::Track;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

/// A playlist's load whose next pages also go to the queue, and whether that queue
/// is shuffled (they're then mixed into what's still to come). `ran_out`: playback
/// reached the end of what had come, and carries on when more does (or the load ends).
#[derive(Clone, Debug, PartialEq)]
pub struct QueueFill {
    pub id: String,
    pub load: u64,
    pub shuffled: bool,
    pub ran_out: bool,
}

/// More of a playlist joined the queue.
pub struct Filled {
    /// Playback was waiting for it: go on to the next song.
    pub ran_out: bool,
    /// The song playing was the last one before.
    pub was_at_end: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Queue {
    pub tracks: Vec<Track>,
    /// The song playing (or paused, or loading).
    pub index: Option<usize>,
    pub repeat: Repeat,
    unshuffled: Option<Vec<String>>,
    smart: Option<SmartShuffle>,
    /// The queue is a playlist played while its songs were still coming in: the rest
    /// join the queue as they arrive.
    pub fill: Option<QueueFill>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct SmartShuffle {
    recommendations: BTreeSet<usize>,
    pending: Option<u64>,
    last_seed: Option<String>,
    waiting: bool,
}

impl Default for Queue {
    fn default() -> Self {
        Self::new(Repeat::Off)
    }
}

/// How many songs before and after the current one a saved session keeps: liked-songs
/// queues can run to 1000+ songs.
const SAVED_BEFORE: usize = 50;
const SAVED_AFTER: usize = 150;

impl Queue {
    pub fn new(repeat: Repeat) -> Self {
        Self { tracks: Vec::new(), index: None, repeat, unshuffled: None, smart: None, fill: None }
    }

    pub fn current(&self) -> Option<&Track> {
        self.index.and_then(|i| self.tracks.get(i))
    }

    /// The song playing is the last one.
    pub fn at_end(&self) -> bool {
        self.index.is_some_and(|i| i + 1 >= self.tracks.len())
    }

    /// Play `tracks` from `start`; `fill`: a playlist still coming in, whose other songs
    /// follow. False (and nothing changes) when there are none.
    pub fn replace(&mut self, tracks: Vec<Track>, start: usize, fill: Option<QueueFill>) -> bool {
        if tracks.is_empty() {
            return false;
        }
        self.fill = fill;
        self.unshuffled = None;
        self.smart = None;
        self.index = Some(start.min(tracks.len() - 1));
        self.tracks = tracks;
        true
    }

    /// Start a collection in random order while keeping its original order for Shuffle Off.
    pub fn replace_shuffled(&mut self, tracks: Vec<Track>, fill: Option<QueueFill>) -> bool {
        if !self.replace(tracks, 0, fill) {
            return false;
        }
        self.unshuffled = Some(self.tracks.iter().map(|track| track.id.clone()).collect());
        super::shuffle(&mut self.tracks);
        if let Some(fill) = &mut self.fill {
            fill.shuffled = true;
        }
        true
    }

    /// Take up a queue from elsewhere (last session, another device), at `index`, which
    /// the caller has checked is one of `tracks`.
    pub fn adopt(&mut self, tracks: Vec<Track>, index: usize) {
        self.tracks = tracks;
        self.index = Some(index);
        self.fill = None;
        self.unshuffled = None;
        self.smart = None;
    }

    /// Next, or the end of a song: true when there's a song to play. At the end of a
    /// playlist still coming in, playback waits for its next songs. (Repeating one song
    /// is the caller's: a song's end replays it rather than coming here.)
    pub fn advance(&mut self) -> bool {
        let Some(i) = self.index else { return false };
        if i + 1 < self.tracks.len() {
            self.index = Some(i + 1);
        } else if let Some(fill) = &mut self.fill {
            fill.ran_out = true;
            return false;
        } else if self.repeat == Repeat::All && !self.tracks.is_empty() {
            self.index = Some(0);
        } else {
            return false;
        }
        true
    }

    /// Back to the song before: false at the first.
    pub fn back(&mut self) -> bool {
        match self.index.filter(|&i| i > 0) {
            Some(i) => {
                self.index = Some(i - 1);
                true
            }
            None => false,
        }
    }

    /// What plays after the current song, to fetch ahead.
    pub fn upcoming(&self) -> Option<&Track> {
        let i = self.index?;
        match self.repeat {
            Repeat::One => None,
            Repeat::All => self.tracks.get(i + 1).or(self.tracks.first()),
            Repeat::Off => self.tracks.get(i + 1),
        }
    }

    /// Jump to the first song after the current one that `playable` accepts.
    pub fn advance_to(&mut self, playable: impl Fn(&Track) -> bool) -> bool {
        let Some(i) = self.index else { return false };
        let Some(next) = (i + 1..self.tracks.len()).find(|&n| playable(&self.tracks[n])) else { return false };
        self.index = Some(next);
        true
    }

    /// A song started: it no longer waits for a playlist's next songs.
    pub fn started(&mut self) {
        if let Some(fill) = &mut self.fill {
            fill.ran_out = false;
        }
        if let Some(smart) = &mut self.smart {
            smart.waiting = false;
        }
    }

    pub fn shuffle_enabled(&self) -> bool {
        self.unshuffled.is_some()
    }

    pub fn smart_shuffle_enabled(&self) -> bool {
        self.smart.is_some()
    }

    pub fn smart_shuffle_pending(&self) -> bool {
        self.smart.as_ref().is_some_and(|smart| smart.pending.is_some())
    }

    pub fn wait_for_recommendations(&mut self) {
        if self.fill.is_none() && self.at_end() && let Some(smart) = &mut self.smart {
            smart.waiting = smart.pending.is_some();
        }
    }

    pub fn is_recommendation(&self, index: usize) -> bool {
        self.smart.as_ref().is_some_and(|smart| smart.recommendations.contains(&index))
    }

    pub fn enable_smart_shuffle(&mut self) {
        debug_assert!(self.shuffle_enabled());
        self.smart = Some(SmartShuffle::default());
    }

    pub fn clear_smart_shuffle(&mut self) {
        let Some(smart) = self.smart.take() else { return };
        let mut index = 0;
        self.tracks.retain(|_| {
            let keep = self.index.is_some_and(|current| index <= current) || !smart.recommendations.contains(&index);
            index += 1;
            keep
        });
    }

    pub fn request_recommendations(&mut self, round: u64, seed: &str) -> bool {
        let Some(smart) = &mut self.smart else { return false };
        let start = self.index.map_or(0, |i| i + 1);
        if smart.pending.is_some() || smart.last_seed.as_deref() == Some(seed)
            || smart.recommendations.range(start..start + 18).take(3).count() >= 3
        {
            return false;
        }
        smart.pending = Some(round);
        smart.last_seed = Some(seed.to_owned());
        true
    }

    /// Returns None for a response to a queue or shuffle mode that has since changed.
    pub fn add_recommendations(&mut self, round: u64, tracks: Vec<Track>) -> Option<(usize, bool)> {
        let smart = self.smart.as_mut().filter(|smart| smart.pending == Some(round))?;
        smart.pending = None;
        let waiting = std::mem::take(&mut smart.waiting);
        let start = self.index.map_or(0, |i| i + 1);
        let end = (start + 24).min(self.tracks.len());
        let mut slots = Vec::new();
        let mut ordinary = 0;
        for i in start..end {
            if smart.recommendations.contains(&i) {
                ordinary = 0;
                continue;
            }
            ordinary += 1;
            if ordinary == 3 {
                if !smart.recommendations.contains(&(i + 1)) {
                    slots.push(i + 1);
                }
                ordinary = 0;
            }
        }
        if end - start < 3 && smart.recommendations.range(start..).next().is_none() && self.fill.is_none() {
            slots.push(end);
        }
        let mut have: HashSet<&str> = self.tracks.iter().map(|track| track.id.as_str()).collect();
        let picks: Vec<_> = tracks.iter()
            .filter(|track| track.id.starts_with("spotify:track:") && have.insert(track.id.as_str()))
            .take(slots.len())
            .cloned()
            .collect();
        let mut added = 0;
        for (slot, track) in slots.into_iter().zip(picks) {
            let at = slot + added;
            self.insert_at(at, std::iter::once(track));
            self.smart.as_mut().unwrap().recommendations.insert(at);
            added += 1;
        }
        Some((added, waiting))
    }

    fn remap_recommendations(&mut self, map: impl FnMut(usize) -> Option<usize>) {
        if let Some(smart) = &mut self.smart {
            smart.recommendations = smart.recommendations.iter().copied().filter_map(map).collect();
        }
    }

    pub fn insert_at(&mut self, at: usize, tracks: impl ExactSizeIterator<Item = Track>) {
        let count = tracks.len();
        self.remap_recommendations(|i| Some(if i >= at { i + count } else { i }));
        self.tracks.splice(at..at, tracks);
    }

    /// Toggle the shuffle of upcoming tracks. Preserve the current song and played history.
    pub fn shuffle_upcoming(&mut self) -> bool {
        self.clear_smart_shuffle();
        let start = self.index.map_or(0, |i| i + 1).min(self.tracks.len());
        let upcoming = &mut self.tracks[start..];
        if let Some(order) = self.unshuffled.take() {
            use std::collections::{HashMap, VecDeque};
            let mut positions: HashMap<&str, VecDeque<usize>> = HashMap::new();
            for (i, id) in order.iter().enumerate() {
                positions.entry(id).or_default().push_back(i);
            }
            let mut slots = Vec::new();
            let mut ordered = Vec::new();
            for (slot, track) in upcoming.iter().enumerate() {
                if let Some(rank) = positions.get_mut(track.id.as_str()).and_then(VecDeque::pop_front) {
                    slots.push(slot);
                    ordered.push((rank, track.clone()));
                }
            }
            ordered.sort_by_key(|(rank, _)| *rank);
            // Newly queued songs keep their places. Removed songs stay removed.
            for (slot, (_, track)) in slots.into_iter().zip(ordered) {
                upcoming[slot] = track;
            }
            if let Some(fill) = &mut self.fill {
                fill.shuffled = false;
            }
            return true;
        }
        if upcoming.is_empty() && self.index.is_none() && self.fill.is_none() {
            return false;
        }
        self.unshuffled = Some(upcoming.iter().map(|track| track.id.clone()).collect());
        super::shuffle(upcoming);
        if let Some(fill) = &mut self.fill {
            fill.shuffled = true;
        }
        true
    }

    /// Play `t` after the current song: true when nothing was playing, so it starts now.
    pub fn play_next(&mut self, t: Track) -> bool {
        let at = self.index.map_or(0, |i| i + 1).min(self.tracks.len());
        self.insert_at(at, std::iter::once(t));
        if self.index.is_some() {
            return false;
        }
        self.index = Some(0);
        true
    }

    /// Insert `tracks` right after the current song (in order): true when nothing was
    /// playing, so playback starts at the first inserted track.
    pub fn play_next_many(&mut self, tracks: Vec<Track>) -> bool {
        if tracks.is_empty() {
            return false;
        }
        let at = self.index.map_or(0, |i| i + 1).min(self.tracks.len());
        let start = self.index.is_none();
        self.insert_at(at, tracks.into_iter());
        if start {
            self.index = Some(0);
        }
        start
    }

    /// Add `t` at the end: true when nothing was playing, so it starts now.
    pub fn enqueue(&mut self, t: Track) -> bool {
        self.enqueue_many(std::iter::once(t))
    }

    /// Append tracks in order and start at the first new track if nothing is playing.
    pub fn enqueue_many(&mut self, tracks: impl IntoIterator<Item = Track>) -> bool {
        let first = self.tracks.len();
        self.tracks.extend(tracks);
        if self.index.is_some() || self.tracks.len() == first {
            return false;
        }
        self.index = Some(first);
        true
    }

    /// Take song `i` out, unless it's the one playing.
    pub fn remove(&mut self, i: usize) {
        if i < self.tracks.len() && Some(i) != self.index {
            self.tracks.remove(i);
            self.remap_recommendations(|slot| (slot != i).then(|| slot - usize::from(slot > i)));
            if let Some(cur) = self.index.filter(|&c| c > i) {
                self.index = Some(cur - 1);
            }
        }
    }

    /// Move a track from index `from` to index `to`.
    /// Returns `true` if a track was moved, `false` if `from` or `to` are out of bounds or `from == to`.
    /// Accurately updates `self.index` if the current playing track is affected.
    pub fn move_track(&mut self, from: usize, to: usize) -> bool {
        if from >= self.tracks.len() || to >= self.tracks.len() || from == to {
            return false;
        }
        let track = self.tracks.remove(from);
        self.tracks.insert(to, track);
        self.remap_recommendations(|i| Some(if i == from {
            to
        } else if from < i && i <= to {
            i - 1
        } else if to <= i && i < from {
            i + 1
        } else {
            i
        }));
        if let Some(cur) = self.index {
            if cur == from {
                self.index = Some(to);
            } else if from < cur && to >= cur {
                self.index = Some(cur - 1);
            } else if from > cur && to <= cur {
                self.index = Some(cur + 1);
            }
        }
        true
    }

    /// Radio songs for `seed` join the end, without the seed or songs already queued.
    /// Returns whether the song playing was the last one.
    pub fn add_radio(&mut self, seed: &str, tracks: Vec<Track>) -> bool {
        let have: std::collections::HashSet<String> = self.tracks.iter().map(|t| t.id.clone()).collect();
        let was_at_end = self.at_end();
        let first = self.tracks.len();
        self.tracks.extend(tracks.into_iter().filter(|t| t.id != seed && !have.contains(&t.id)));
        if let Some(order) = &mut self.unshuffled {
            let added = &mut self.tracks[first..];
            order.extend(added.iter().map(|track| track.id.clone()));
            super::shuffle(added);
        }
        was_at_end
    }

    /// The next page of the playlist the queue fills from (`id`, `load`) joins it; `more`:
    /// pages still follow. `playing_it`: the queue still plays that playlist. `None` when
    /// the page doesn't apply (though the last one still ends the fill); an empty last
    /// page that does still says whether playback was waiting for it.
    pub fn fill_from(&mut self, id: &str, load: u64, tracks: Vec<Track>, more: bool, playing_it: bool) -> Option<Filled> {
        let fill = self.fill.as_mut().filter(|f| f.id == id && f.load == load)?;
        let (shuffled, ran_out) = (fill.shuffled, std::mem::take(&mut fill.ran_out));
        if !more {
            self.fill = None;
        }
        if !playing_it {
            return None;
        }
        let was_at_end = self.at_end();
        if let Some(order) = &mut self.unshuffled {
            order.extend(tracks.iter().map(|track| track.id.clone()));
        }
        let first = self.tracks.len();
        self.tracks.extend(tracks);
        if shuffled {
            // Mixed into what's still to come, past the next song (it may be loading already).
            let from = if self.smart_shuffle_enabled() {
                first
            } else {
                self.index.map_or(0, |i| i + if was_at_end { 1 } else { 2 }).min(self.tracks.len())
            };
            super::shuffle(&mut self.tracks[from..]);
        }
        Some(Filled { ran_out, was_at_end })
    }

    /// The part of the queue a saved session keeps, and the current song's place in it.
    pub fn saved(&self) -> Option<(&[Track], usize)> {
        let i = self.index?;
        let from = i.saturating_sub(SAVED_BEFORE);
        let to = (i + SAVED_AFTER).min(self.tracks.len());
        Some((&self.tracks[from..to], i - from))
    }
}

#[cfg(test)]
mod tests {
    use super::{Queue, QueueFill, Repeat, Track};

    fn track(id: &str) -> Track {
        Track { id: id.into(), title: id.into(), artists: vec![], album: None, duration: None, thumbs: vec![], track_nr: None, plays: None, music_video: false, explicit: false }
    }

    fn queue(songs: &[&str], index: usize, repeat: Repeat) -> Queue {
        let mut q = Queue::new(repeat);
        assert!(q.replace(songs.iter().map(|s| track(s)).collect(), index, None));
        q
    }

    fn ids(q: &Queue) -> Vec<&str> {
        q.tracks.iter().map(|t| t.id.as_str()).collect()
    }

    fn filling(id: &str, load: u64, shuffled: bool) -> Option<QueueFill> {
        Some(QueueFill { id: id.into(), load, shuffled, ran_out: false })
    }

    #[test]
    fn disabling_shuffle_restores_unplayed_order_and_keeps_new_queue_entries() {
        let mut q = queue(&["playing", "a", "b", "a"], 0, Repeat::Off);
        assert!(q.shuffle_upcoming());
        assert!(q.shuffle_enabled());
        q.tracks[1..].sort_by_key(|track| track.id.clone());
        q.play_next(track("next"));
        q.enqueue(track("last"));
        assert!(q.shuffle_upcoming());
        assert!(!q.shuffle_enabled());
        let ids: Vec<_> = q.tracks.iter().map(|track| track.id.as_str()).collect();
        assert_eq!(ids, ["playing", "next", "a", "b", "a", "last"]);
        assert_eq!(q.index, Some(0));
    }

    #[test]
    fn starting_a_collection_shuffled_can_restore_its_order() {
        let original = ["a", "b", "c", "d"];
        let mut q = Queue::default();
        assert!(q.replace_shuffled(original.into_iter().map(track).collect(), filling("PL1", 1, false)));
        assert!(q.shuffle_enabled());
        assert!(q.fill.as_ref().unwrap().shuffled);
        let playing = q.current().unwrap().id.clone();
        q.fill_from("PL1", 1, vec![track("e"), track("f")], true, true).unwrap();

        assert!(q.shuffle_upcoming());
        assert!(!q.shuffle_enabled());
        assert!(!q.fill.as_ref().unwrap().shuffled);
        assert_eq!(q.current().unwrap().id, playing);
        let expected: Vec<_> = original.into_iter().chain(["e", "f"]).filter(|id| *id != playing).collect();
        assert_eq!(ids(&q)[1..], expected);
    }

    #[test]
    fn smart_shuffle_interleaves_unique_tracks_and_removes_only_its_own_insertions() {
        let mut q = queue(&["current", "a", "b", "c", "d", "e", "f"], 0, Repeat::Off);
        assert!(q.shuffle_upcoming());
        q.enable_smart_shuffle();
        assert!(q.request_recommendations(1, "current"));
        assert_eq!(q.add_recommendations(1, vec![
            track("spotify:track:first"),
            track("spotify:track:first"),
            track("youtube-only"),
            track("spotify:track:second"),
        ]), Some((2, false)));
        assert_eq!(q.tracks[4].id, "spotify:track:first");
        assert_eq!(q.tracks[8].id, "spotify:track:second");

        q.play_next(track("spotify:track:first"));
        q.move_track(5, 2);
        assert!(!q.is_recommendation(1));
        assert!(q.is_recommendation(2));
        assert!(q.shuffle_upcoming());
        assert!(!q.smart_shuffle_enabled());
        assert_eq!(ids(&q), ["current", "spotify:track:first", "a", "b", "c", "d", "e", "f"]);
    }

    #[test]
    fn smart_shuffle_drops_stale_responses_and_can_fill_a_waiting_queue() {
        let mut q = queue(&["current"], 0, Repeat::Off);
        q.shuffle_upcoming();
        q.enable_smart_shuffle();
        assert!(q.request_recommendations(1, "current"));
        q.clear_smart_shuffle();
        q.enable_smart_shuffle();
        assert!(q.request_recommendations(2, "current"));
        assert_eq!(q.add_recommendations(1, vec![track("spotify:track:old")]), None);
        assert!(!q.advance());
        q.wait_for_recommendations();
        assert_eq!(q.add_recommendations(2, vec![track("spotify:track:new")]), Some((1, true)));
        assert!(q.advance());
        assert!(q.shuffle_upcoming());
        assert_eq!(q.current().unwrap().id, "spotify:track:new");
    }

    #[test]
    fn next_and_back_follow_repeat() {
        let mut q = queue(&["a", "b"], 0, Repeat::Off);
        assert!(q.advance());
        assert_eq!(q.index, Some(1));
        // At the end: stays there, unless repeating all.
        assert!(!q.advance());
        assert_eq!(q.index, Some(1));
        q.repeat = Repeat::All;
        assert!(q.advance());
        assert_eq!(q.index, Some(0));
        // Next moves on even when repeating one song (the song's own end replays it).
        q.repeat = Repeat::One;
        assert!(q.advance());
        assert_eq!(q.index, Some(1));
        assert!(q.back());
        assert!(!q.back());
        assert_eq!(q.index, Some(0));
        // Nothing queued: nothing to do.
        assert!(!Queue::new(Repeat::All).advance());
    }

    #[test]
    fn play_next_many_inserts_in_order_and_starts_when_idle() {
        let mut q = queue(&["a", "b"], 0, Repeat::Off);
        assert!(!q.play_next_many(vec![track("x"), track("y")]));
        assert_eq!(ids(&q), vec!["a", "x", "y", "b"]);
        assert_eq!(q.index, Some(0));

        let mut empty = Queue::new(Repeat::Off);
        assert!(!empty.play_next_many(vec![]));
        assert!(empty.play_next_many(vec![track("p"), track("q")]));
        assert_eq!(ids(&empty), vec!["p", "q"]);
        assert_eq!(empty.index, Some(0));
    }

    #[test]
    fn what_plays_next_is_fetched_ahead() {
        let q = queue(&["a", "b"], 1, Repeat::Off);
        assert!(q.upcoming().is_none());
        let q = queue(&["a", "b"], 1, Repeat::All);
        assert_eq!(q.upcoming().unwrap().id, "a");
        let q = queue(&["a", "b"], 0, Repeat::One);
        assert!(q.upcoming().is_none());
        let q = queue(&["a", "b"], 0, Repeat::Off);
        assert_eq!(q.upcoming().unwrap().id, "b");
    }

    #[test]
    fn playing_nothing_leaves_the_queue_as_it_was() {
        let mut q = Queue::new(Repeat::Off);
        q.replace(vec![track("a")], 0, filling("PL1", 1, false));
        assert!(!q.replace(vec![], 0, None));
        assert_eq!(ids(&q), ["a"]);
        assert_eq!(q.fill.as_ref().unwrap().id, "PL1");
        // A start past the end plays the last song.
        assert!(q.replace(vec![track("x"), track("y")], 9, None));
        assert_eq!(q.current().unwrap().id, "y");
    }

    #[test]
    fn songs_added_by_hand() {
        let mut q = Queue::new(Repeat::Off);
        // Into an empty queue: it starts.
        assert!(q.enqueue(track("a")));
        assert_eq!(q.index, Some(0));
        assert!(!q.enqueue(track("c")));
        assert!(!q.play_next(track("b")));
        assert_eq!(ids(&q), ["a", "b", "c"]);
        let mut empty = Queue::new(Repeat::Off);
        assert!(empty.play_next(track("x")));
        assert_eq!(empty.current().unwrap().id, "x");

        // Taking one out keeps the song playing where it is; the one playing stays.
        q.index = Some(2);
        q.remove(0);
        assert_eq!(ids(&q), ["b", "c"]);
        assert_eq!(q.current().unwrap().id, "c");
        q.remove(1);
        q.remove(5);
        assert_eq!(ids(&q), ["b", "c"]);
    }

    #[test]
    fn radio_adds_only_new_songs() {
        let mut q = queue(&["seed", "a"], 1, Repeat::Off);
        assert!(q.add_radio("seed", vec![track("seed"), track("a"), track("b"), track("c")]));
        assert_eq!(ids(&q), ["seed", "a", "b", "c"]);
        assert!(!q.add_radio("seed", vec![track("d")]));
    }

    #[test]
    fn a_playlist_still_coming_in_fills_the_queue() {
        let mut q = Queue::new(Repeat::Off);
        q.replace(vec![track("a"), track("b")], 0, filling("PL1", 3, false));
        // Another playlist's page, or another load's, doesn't join.
        assert!(q.fill_from("PL2", 3, vec![track("x")], true, true).is_none());
        assert!(q.fill_from("PL1", 2, vec![track("x")], true, true).is_none());
        let f = q.fill_from("PL1", 3, vec![track("c")], true, true).unwrap();
        assert!(!f.ran_out && !f.was_at_end);
        assert_eq!(ids(&q), ["a", "b", "c"]);

        // Playback reached the end before the next page: it waits, then carries on.
        q.index = Some(2);
        assert!(!q.advance());
        assert!(q.fill.as_ref().unwrap().ran_out);
        let f = q.fill_from("PL1", 3, vec![track("d")], false, true).unwrap();
        assert!(f.ran_out && f.was_at_end);
        assert!(q.fill.is_none());
        assert!(q.advance());
        assert_eq!(q.current().unwrap().id, "d");
    }

    #[test]
    fn waiting_for_a_playlist_comes_before_repeating_it() {
        let mut q = Queue::new(Repeat::All);
        q.replace(vec![track("a"), track("b")], 1, filling("PL1", 1, false));
        // At the end of what came: it waits rather than starting over.
        assert!(!q.advance());
        assert_eq!(q.index, Some(1));
        // The load ends with nothing more: playback goes on, and now starts over.
        let f = q.fill_from("PL1", 1, vec![], false, true).unwrap();
        assert!(f.ran_out && f.was_at_end);
        assert!(q.fill.is_none());
        assert!(q.advance());
        assert_eq!(q.index, Some(0));
    }

    #[test]
    fn filling_stops_when_something_else_plays() {
        let mut q = Queue::new(Repeat::Off);
        q.replace(vec![track("a")], 0, filling("PL1", 1, false));
        // The queue plays something else now: the page doesn't join, and the last one ends the fill.
        assert!(q.fill_from("PL1", 1, vec![track("b")], true, false).is_none());
        assert!(q.fill.is_some());
        assert!(q.fill_from("PL1", 1, vec![track("c")], false, false).is_none());
        assert!(q.fill.is_none());
        assert_eq!(ids(&q), ["a"]);
        // A song starting means it no longer waits.
        q.replace(vec![track("a")], 0, filling("PL1", 2, false));
        q.advance();
        q.started();
        assert!(!q.fill.as_ref().unwrap().ran_out);
    }

    #[test]
    fn shuffling_up_next_leaves_what_played() {
        let songs: Vec<String> = (0..40).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = songs.iter().map(String::as_str).collect();
        let mut q = queue(&refs, 5, Repeat::Off);
        q.fill = filling("PL1", 1, false);
        assert!(q.shuffle_upcoming());
        assert!(q.fill.as_ref().unwrap().shuffled);
        assert_eq!(ids(&q)[..6], refs[..6]);
        let mut rest: Vec<&str> = ids(&q)[6..].to_vec();
        // 34 songs coming back in their order by chance is too unlikely to happen.
        assert_ne!(rest, refs[6..]);
        rest.sort_by_key(|s| s.parse::<u32>().unwrap());
        assert_eq!(rest, refs[6..]);
        // The last song can turn shuffle on before autoplay adds more songs.
        let mut q = queue(&["a", "b"], 1, Repeat::Off);
        assert!(q.shuffle_upcoming());
        assert!(q.shuffle_enabled());
        q.add_radio("b", vec![track("c"), track("d"), track("e")]);
        assert!(q.shuffle_upcoming());
        assert_eq!(ids(&q), ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn a_shuffled_playlists_next_pages_mix_in_after_the_next_song() {
        let songs: Vec<String> = (0..40).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = songs.iter().map(String::as_str).collect();
        // The song after the current one stays: it may be loading already.
        let mut q = queue(&refs[..10], 2, Repeat::Off);
        q.fill = filling("PL1", 1, true);
        let more: Vec<Track> = (10..40).map(|i| track(&i.to_string())).collect();
        q.fill_from("PL1", 1, more, true, true).unwrap();
        assert_eq!(ids(&q)[..4], refs[..4]);
        let mut rest: Vec<&str> = ids(&q)[4..].to_vec();
        assert_ne!(rest, refs[4..]);
        rest.sort_by_key(|s| s.parse::<u32>().unwrap());
        assert_eq!(rest, refs[4..]);
    }

    #[test]
    fn a_saved_session_keeps_the_songs_around_the_current_one() {
        let songs: Vec<String> = (0..300).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = songs.iter().map(String::as_str).collect();
        let q = queue(&refs, 120, Repeat::Off);
        let (saved, i) = q.saved().unwrap();
        assert_eq!((saved.len(), i), (200, 50));
        assert_eq!(saved[i].id, "120");
        let q = queue(&refs[..10], 3, Repeat::Off);
        let (saved, i) = q.saved().unwrap();
        assert_eq!((saved.len(), i), (10, 3));
        assert!(Queue::new(Repeat::Off).saved().is_none());
    }

    #[test]
    fn test_move_track_bounds_and_validity() {
        let mut q = queue(&["a", "b", "c"], 1, Repeat::Off);
        // Invalid from
        assert!(!q.move_track(3, 0));
        assert!(!q.move_track(5, 1));
        // Invalid to
        assert!(!q.move_track(0, 3));
        assert!(!q.move_track(1, 9));
        // Same index
        assert!(!q.move_track(1, 1));
        assert!(!q.move_track(0, 0));
        assert!(!q.move_track(2, 2));
        // State unchanged
        assert_eq!(ids(&q), ["a", "b", "c"]);
        assert_eq!(q.index, Some(1));

        // Empty queue
        let mut empty = Queue::new(Repeat::Off);
        assert!(!empty.move_track(0, 0));
        assert!(!empty.move_track(0, 1));
    }

    #[test]
    fn test_move_track_without_current() {
        let mut q = Queue::new(Repeat::Off);
        q.tracks = vec![track("a"), track("b"), track("c")];
        assert_eq!(q.index, None);

        assert!(q.move_track(0, 2));
        assert_eq!(ids(&q), ["b", "c", "a"]);
        assert_eq!(q.index, None);

        assert!(q.move_track(2, 1));
        assert_eq!(ids(&q), ["b", "a", "c"]);
        assert_eq!(q.index, None);
    }

    #[test]
    fn test_move_current_track_itself() {
        // Move current playing song forward
        let mut q = queue(&["a", "b", "c", "d"], 1, Repeat::Off);
        assert_eq!(q.current().unwrap().id, "b");
        assert!(q.move_track(1, 3));
        assert_eq!(ids(&q), ["a", "c", "d", "b"]);
        assert_eq!(q.index, Some(3));
        assert_eq!(q.current().unwrap().id, "b");

        // Move current playing song backward
        assert!(q.move_track(3, 0));
        assert_eq!(ids(&q), ["b", "a", "c", "d"]);
        assert_eq!(q.index, Some(0));
        assert_eq!(q.current().unwrap().id, "b");
    }

    #[test]
    fn test_move_track_before_current() {
        let mut q = queue(&["a", "b", "c", "d", "e"], 2, Repeat::Off);
        assert_eq!(q.current().unwrap().id, "c"); // index 2

        // Move within before-current range: from 0 to 1 (both < cur)
        assert!(q.move_track(0, 1));
        assert_eq!(ids(&q), ["b", "a", "c", "d", "e"]);
        assert_eq!(q.index, Some(2));
        assert_eq!(q.current().unwrap().id, "c");

        // Move from before current to after current: from 1 to 4
        // from < cur (1 < 2) and to >= cur (4 >= 2) -> index becomes 2 - 1 = 1
        assert!(q.move_track(1, 4));
        assert_eq!(ids(&q), ["b", "c", "d", "e", "a"]);
        assert_eq!(q.index, Some(1));
        assert_eq!(q.current().unwrap().id, "c");

        // Move from before current to exactly at current index:
        // Current is index 1 ("c"). Move track 0 ("b") to index 1.
        // from < cur (0 < 1) and to >= cur (1 >= 1) -> index becomes 1 - 1 = 0
        assert!(q.move_track(0, 1));
        assert_eq!(ids(&q), ["c", "b", "d", "e", "a"]);
        assert_eq!(q.index, Some(0));
        assert_eq!(q.current().unwrap().id, "c");
    }

    #[test]
    fn test_move_track_after_current() {
        let mut q = queue(&["a", "b", "c", "d", "e"], 1, Repeat::Off);
        assert_eq!(q.current().unwrap().id, "b"); // index 1

        // Move within after-current range: from 3 to 4 (both > cur)
        assert!(q.move_track(3, 4));
        assert_eq!(ids(&q), ["a", "b", "c", "e", "d"]);
        assert_eq!(q.index, Some(1));
        assert_eq!(q.current().unwrap().id, "b");

        // Move from after current to before current: from 4 to 0
        // from > cur (4 > 1) and to <= cur (0 <= 1) -> index becomes 1 + 1 = 2
        assert!(q.move_track(4, 0));
        assert_eq!(ids(&q), ["d", "a", "b", "c", "e"]);
        assert_eq!(q.index, Some(2));
        assert_eq!(q.current().unwrap().id, "b");

        // Move from after current to exactly at current index:
        // Current is index 2 ("b"). Move track 4 ("e") to index 2.
        // from > cur (4 > 2) and to <= cur (2 <= 2) -> index becomes 2 + 1 = 3
        assert!(q.move_track(4, 2));
        assert_eq!(ids(&q), ["d", "a", "e", "b", "c"]);
        assert_eq!(q.index, Some(3));
        assert_eq!(q.current().unwrap().id, "b");
    }
}
