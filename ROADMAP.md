# Dawn FM — Planned Features & Improvements

Saved ideas and playback architecture notes for future implementation.

---

## 1. Karaoke (On-Device Vocal Separation)
- Add a vocal-level slider directly in the lyrics view so users can turn vocals down on any song and sing along.
- Separate vocals locally on-device.
- Download the vocal separation model on demand the first time Karaoke mode is enabled.
- Reference: [kushagrasinghx](https://github.com/kushagrasinghx) (BitChord Karaoke implementation).

---

## 2. Listen Together
- Synchronized shared listening sessions with friends.
- Reference: [kushagrasinghx](https://github.com/kushagrasinghx).

---

## 3. Playback Reliability & Stream Engine Improvements
Reference inspiration: [kushagrasinghx](https://github.com/kushagrasinghx) (BitChord / InnerTubeX `0.14.0`).

- **Mid-stream source failover (resume at same position):**
  When a stream server stops serving data or refuses the rest of a track mid-playback, quarantine/move aside that source, switch to a different source, and resume seamlessly at the same playback position instead of stuttering or skipping to the next song.
- **Stream link freshness & drop recovery (`InnerTubeX 0.14.0` patterns):**
  Audit and update the YouTube stream resolver so expired stream URLs are never handed out or reused, and improve recovery when an active stream drops.
- **IPv4 fallback with per-network memory:**
  On networks (e.g., certain ISPs/VPNs/IPv6 routes) where YouTube refuses streams, retry requests over IPv4 and remember networks that require IPv4.
- **Slow-start source racing:**
  If a primary stream source takes too long to begin playback, start resolving/buffering a second source in parallel and play whichever produces audio first.
- **Expanded fallback sources:**
  Add more fallback sources for tracks YouTube refuses to serve (including the fallback source approach used in BitChord v1.9).
