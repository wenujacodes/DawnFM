//! OS media integration (Windows SMTC / macOS Now Playing) via souvlaki,
//! plus the previous / play-pause / next buttons on the Windows taskbar thumbnail.

#[cfg(windows)]
mod thumbbar;

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig};

struct Timeline {
    playing: bool,
    position: Duration,
    sent: Instant,
}

impl Timeline {
    // Now Playing advances its own clock. Correct seeks and drift without
    // resetting that clock on every frame or fighting a drag in Control Center.
    fn matches(&self, playing: bool, position: Duration, now: Instant) -> bool {
        if self.playing != playing {
            return false;
        }
        if !playing {
            return position == self.position;
        }
        let expected = self.position.saturating_add(now.duration_since(self.sent));
        expected.abs_diff(position) < Duration::from_millis(250)
    }
}

pub struct Media {
    controls: MediaControls,
    timeline: Option<Timeline>,
    #[cfg(windows)]
    thumbbar: Option<Box<std::cell::RefCell<Option<thumbbar::ThumbBar>>>>,
}

impl Media {
    pub fn new(
        hwnd: Option<*mut std::ffi::c_void>,
        tx: Sender<MediaControlEvent>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Option<Self> {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let config = PlatformConfig { display_name: "Dawn FM", dbus_name: "dawnfm", hwnd };
        let mut controls = MediaControls::new(config)
            .map_err(|e| log::warn!("media controls unavailable: {e:?}"))
            .ok()?;
        let (smtc_tx, smtc_wake) = (tx.clone(), wake.clone());
        controls
            .attach(move |ev| {
                let _ = smtc_tx.send(ev);
                smtc_wake();
            })
            .map_err(|e| log::warn!("media controls attach failed: {e:?}"))
            .ok()?;
        #[cfg(windows)]
        let thumbbar = hwnd.and_then(|h| thumbbar::ThumbBar::install(h, tx, wake));
        #[cfg(not(windows))]
        let _ = (tx, wake);
        Some(Self {
            controls,
            timeline: None,
            #[cfg(windows)]
            thumbbar,
        })
    }

    pub fn set_track(&mut self, title: &str, artist: &str, album: Option<&str>, cover: Option<&str>, secs: Option<u32>) {
        // macOS replaces the entire Now Playing dictionary, including elapsed time.
        self.timeline = None;
        let _ = self.controls.set_metadata(MediaMetadata {
            title: Some(title),
            artist: Some(artist),
            album,
            cover_url: cover,
            duration: secs.map(|s| std::time::Duration::from_secs(s as u64)),
        });
    }

    /// Also called every frame with the player's state, so pausing from anywhere (a
    /// headset, Control Centre, a song ending) updates Now Playing.
    pub fn set_playback(&mut self, playing: bool, position: Duration) {
        let sent = Instant::now();
        if self.timeline.as_ref().is_some_and(|t| t.matches(playing, position, sent)) {
            return;
        }
        self.timeline = Some(Timeline { playing, position, sent });
        let progress = Some(MediaPosition(position));
        let _ = self.controls.set_playback(if playing {
            MediaPlayback::Playing { progress }
        } else {
            MediaPlayback::Paused { progress }
        });
        #[cfg(windows)]
        if let Some(bar) = self.thumbbar.as_ref().and_then(|c| c.try_borrow_mut().ok()).as_mut().and_then(|b| b.as_mut()) {
            bar.set_playing(playing);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_advances_until_paused_and_detects_seeks_in_both_states() {
        let sent = Instant::now();
        let later = sent + Duration::from_secs(2);
        let t = Timeline { playing: true, position: Duration::from_secs(30), sent };
        assert!(t.matches(true, Duration::from_secs(32), later));
        assert!(!t.matches(true, Duration::from_secs(120), later));
        assert!(!t.matches(false, Duration::from_secs(32), later));
        let paused = Timeline { playing: false, ..t };
        assert!(paused.matches(false, Duration::from_secs(30), later));
        assert!(!paused.matches(false, Duration::from_secs(12), later));
    }
}
