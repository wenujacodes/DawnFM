//! Fill the YouTube Music Trending shelf as it approaches the viewport.

use super::{Card, HashSet, ShelfKind, Target, Track, feed_columns};

/// While waiting for recommendations, or if there aren't enough, choose the
/// tallest complete columns that fill the width. Keep every song reachable.
pub(super) fn layout(width: f32, square: bool, count: usize, rows: usize) -> (usize, f32) {
    let cols = feed_columns(width, square).min(count).max(1);
    let rows = (1..=rows.min(count / cols)).rev().find(|r| count.is_multiple_of(*r)).unwrap_or(1);
    // h_scroll floors the number of visible columns. Rounding the step up
    // can otherwise leave room to scroll past a full final column.
    let step = (width + 20.0) / cols as f32;
    (rows, (step.next_down() - 20.0).max(1.0))
}

/// One radio page per Home feed. Keep unused songs for a wider window or
/// for replacing a dismissed recommendation without another request.
#[derive(Default)]
pub(in crate::ui) struct Trending {
    seed: Option<String>,
    seen: HashSet<String>,
    extra: Vec<Track>,
}

impl Trending {
    pub(super) fn fill(&mut self, shelf: &mut ShelfKind, width: f32) -> Option<String> {
        let (count, rows, square) = match shelf {
            ShelfKind::Songs { tracks, rows } => (tracks.len(), (*rows).max(1), false),
            ShelfKind::Cards(cards) => (cards.len(), 1, true),
        };
        let cols = feed_columns(width, square);
        let target = cols.max(count.div_ceil(rows)).saturating_mul(rows);
        if count == 0 || count == target {
            return None;
        }
        if self.seed.is_none() {
            let seed = match shelf {
                ShelfKind::Songs { tracks, .. } => {
                    self.seen.extend(tracks.iter().map(|t| t.id.clone()));
                    tracks[0].id.clone()
                }
                ShelfKind::Cards(cards) => {
                    let Target::Song(t) = &cards[0].target else { return None };
                    self.seen.extend(cards.iter().map(|c| c.target.id().to_owned()));
                    t.id.clone()
                }
            };
            self.seed = Some(seed.clone());
            return Some(seed);
        }
        if self.extra.is_empty() {
            return None;
        }
        // A short radio page may fill e.g. three rows but leave one stray
        // song. Save that song for later instead of creating another gap.
        let available = target.min(count + self.extra.len());
        let full = available / cols * cols;
        let end = if available < target && full >= count { full } else { available };
        let more = self.extra.drain(..end - count);
        match shelf {
            ShelfKind::Songs { tracks, .. } => tracks.extend(more),
            ShelfKind::Cards(cards) => cards.extend(more.map(|t| Card {
                title: t.title.clone(),
                subtitle: t.artist_line(),
                thumbs: t.thumbs.clone(),
                links: t.artists.clone(),
                target: Target::Song(t),
                round: false,
            })),
        }
        None
    }

    pub(in crate::ui) fn receive(&mut self, seed: &str, tracks: Vec<Track>) {
        if self.seed.as_deref() == Some(seed) {
            self.extra.extend(tracks.into_iter().filter(|t| self.seen.insert(t.id.clone())));
        }
    }

    pub(in crate::ui) fn exclude(&mut self, id: &str) {
        self.seen.insert(id.to_owned());
        self.extra.retain(|t| t.id != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(i: usize) -> Track {
        Track {
            id: i.to_string(), title: format!("Song {i}"), artists: vec![], album: None,
            duration: None, thumbs: vec![], track_nr: None, plays: None, music_video: false, explicit: false,
        }
    }

    #[test]
    fn five_songs_fill_the_viewport_and_expand_on_resize() {
        let mut trending = Trending::default();
        let mut shelf = ShelfKind::Songs { tracks: (0..5).map(song).collect(), rows: 4 };
        assert_eq!(trending.fill(&mut shelf, 1100.0).as_deref(), Some("0"));
        assert_eq!(trending.fill(&mut shelf, 1100.0), None);
        trending.receive("old", vec![song(99)]);
        trending.exclude("6");
        trending.receive("0", [song(3), song(5)].into_iter().chain((5..24).map(song)).collect());
        assert_eq!(trending.fill(&mut shelf, 1100.0), None);
        let ShelfKind::Songs { tracks, .. } = &shelf else { panic!() };
        assert_eq!(tracks, &(0..13).filter(|i| *i != 6).map(song).collect::<Vec<_>>());
        assert_eq!(trending.fill(&mut shelf, 1500.0), None);
        let ShelfKind::Songs { tracks, .. } = &shelf else { panic!() };
        assert_eq!(tracks.len(), 16);
        assert_eq!(layout(1500.0, false, tracks.len(), 4).0, 4);
    }

    #[test]
    fn full_grid_needs_no_request_and_short_response_keeps_complete_rows() {
        let mut trending = Trending::default();
        let mut shelf = ShelfKind::Songs { tracks: (0..8).map(song).collect(), rows: 4 };
        assert_eq!(trending.fill(&mut shelf, 780.0), None);
        assert_eq!(trending.fill(&mut shelf, 1400.0).as_deref(), Some("0"));
        trending.receive("0", (8..13).map(song).collect());
        assert_eq!(trending.fill(&mut shelf, 1400.0), None);
        let ShelfKind::Songs { tracks, .. } = &mut shelf else { panic!() };
        assert_eq!(tracks.len(), 12);
        assert_eq!(layout(1400.0, false, tracks.len(), 4).0, 3);
        tracks.remove(2);
        trending.fill(&mut shelf, 1400.0);
        let ShelfKind::Songs { tracks, .. } = &shelf else { panic!() };
        assert_eq!(tracks.len(), 12);
        assert_eq!(tracks.last(), Some(&song(12)));
    }

    #[test]
    fn five_song_cards_gain_two_unique_cards_on_a_wide_screen() {
        let mut trending = Trending::default();
        let mut shelf = ShelfKind::Cards((0..5).map(|i| Card {
            title: format!("Song {i}"), subtitle: String::new(), thumbs: vec![],
            links: vec![], round: false, target: Target::Song(song(i)),
        }).collect());
        assert_eq!(trending.fill(&mut shelf, 1500.0).as_deref(), Some("0"));
        trending.receive("0", (4..10).map(song).collect());
        trending.fill(&mut shelf, 1500.0);
        let ShelfKind::Cards(cards) = shelf else { panic!() };
        assert_eq!(cards.len(), 7);
        assert_eq!(cards[5].target, Target::Song(song(5)));
        assert_eq!(cards[6].target, Target::Song(song(6)));
        for width in 1320..1800 {
            let (_, tile) = layout(width as f32, true, cards.len(), 1);
            assert_eq!(((width as f32 + 20.0) / (tile + 20.0)).floor(), 7.0);
        }
    }

    #[test]
    fn without_extra_songs_the_grid_has_no_empty_cells() {
        for width in [480.0, 800.0, 990.0, 1100.0, 1500.0] {
            for count in 1..=25 {
                let (rows, tile) = layout(width, false, count, 4);
                let cols = feed_columns(width, false).min(count);
                assert_eq!(count % rows, 0);
                assert!(count / rows >= cols);
                assert!(((tile + 20.0) * cols as f32 - 20.0 - width).abs() < 0.01);
            }
        }
    }
}
