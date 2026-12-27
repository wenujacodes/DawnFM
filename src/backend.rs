//! Network side: a small tokio runtime talking to YouTube Music (`ytmapi`/`ytm`).
//!
//! The UI sends `Req`s and drains `Resp`s once per frame; every response wakes the UI.
//! Playback resolution also lives here: resolve stream → start progressive download →
//! build the decoder on a blocking thread → hand it to the audio engine.

use crate::sync::{MutexExt, RwLockExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Context as _;
use crossbeam_channel::Sender;
use tokio::runtime::Runtime;

use crate::art::Art;
use crate::audio::{AudioCmd, AudioHandle};
use crate::lyrics::{self, LyricsSet};
use crate::model::{self, Card, ShelfKind, Target, Thumb, Track, sized};
use crate::stream::{self, Shared};
use crate::{hires, innertube, jsc, webmusic, ytdlp, ytm, ytmapi};

mod listings;

#[derive(Clone, Default, Debug)]
pub struct PlayExtra {
    pub song_of: Option<Track>,
    pub song: Option<Track>,
    pub track: Option<Track>,
}

pub enum Req {
    /// Home feed, optionally filtered by a mood chip's params.
    Home(Option<String>),
    HomeMore(String),
    MoreQuickPicks(String),
    MoreTrending(String),
    Explore(Vec<String>),
    Search(String),
    /// Suggestions for a query; `round` comes back with them, so stale ones can be dropped.
    Suggest { query: String, round: u64 },
    /// Remove a past search (its token) from the account's history.
    ForgetSearch(String),
    RecommendationFeedback { id: String, token: String, epoch: u64, action: ytm::RecommendationAction },
    /// `load` comes back with the album, so an older answer can't replace a newer one.
    Album { id: String, load: u64 },
    Artist(String),
    /// The artist's photo, for the round picture beside their name on album pages.
    ArtistPhoto(String),
    /// `stream`: send the first page as soon as it's in and the rest as they come,
    /// rather than all of it at the end.
    Playlist { id: String, load: u64, stream: bool },
    Library,
    /// Populate hearts on sign-in without looking up song versions for the whole library.
    LikedIds,
    History,
    /// The artists the account follows.
    Artists,
    /// The signed-in account's name and photo.
    Account,
    /// The channels the signed-in Google account can act as.
    Channels,
    /// Act as another of them from now on: a brand channel's page id, or `None` for the
    /// account's own channel. `epoch`: the list's, picked from.
    SwitchChannel { page_id: Option<String>, epoch: u64 },
    /// The queue another device left off with (YouTube Music's own cross-device queue).
    ServerQueue,
    /// Save a song's audio to the downloads folder. `for_video`: the music video it's the
    /// song version of, which then plays it from the file (offline too).
    Download { track: Box<Track>, for_video: Option<String>, batch: Option<u64> },
    DeleteDownload(String),
    Lyrics(Box<Track>),
    /// Romanization and translation for the lyric lines of one source.
    LyricsExtras { video_id: String, source: String, lines: Vec<String>, lang: Option<String>, target: String },
    /// Process cover art for the background; `key` is echoed back.
    Art { key: String, url: String },
    /// Apple's artist page (display name and hero clips) for the artist `id`.
    AppleArtist { id: String, name: String },
    /// Apple's motion sleeve for a release; `key` is what the UI asked for.
    AppleCover { key: String, album: String, artist: String, title: Option<String> },
    /// A handwritten signature for `name` from the service at `endpoint`; `key` is
    /// what the UI asked for.
    ArtistSignature { key: String, endpoint: String, name: String },
    /// Radio seeded from a track (`seed`, its id); appended to the queue. `song_of`: the
    /// track, when it's a music video to play as its song: the song's radio is asked for.
    Radio { seed: String, song_of: Option<Box<Track>> },
    SmartShuffle { round: u64, seed: String },
    /// Fetch an album/playlist and play it from the start.
    PlayCollection { target: Target },
    PlayMix(ytm::MixSeed),
    /// `at`: start position (non-zero when resuming last session's song). `report`: tell
    /// YouTube about the play (not when picking up a song already counted).
    Play { video_id: String, generation: u64, at: std::time::Duration, report: bool, extra: Box<PlayExtra> },
    /// Answer with `Resp::Online` once the connection is back, for the play that needs it.
    WaitOnline { generation: u64 },
    Like { video_id: String, like: bool },
    /// Several likes (or unlikes) one after another, for a selection.
    LikeMany { video_ids: Vec<String>, like: bool },
    CreatePlaylist { title: String, video_ids: Vec<String>, spotify: bool },
    EditPlaylist { id: String, title: String, description: String, privacy: Option<String> },
    AddToPlaylist { playlist_id: String, video_ids: Vec<String> },
    /// `(videoId, setVideoId)` entries to take out of the playlist.
    RemoveFromPlaylist { playlist_id: String, items: Vec<(String, String)> },
    MovePlaylistTrack {
        playlist_id: String,
        set_video_id: Option<String>,
        before_set_video_id: Option<String>,
        from: usize,
        to: usize,
    },
    DeletePlaylist(String),
    /// A playlist's collaboration settings and invite link.
    Collaboration(String),
    SetCollaboration { info: ytm::Collaboration, change: ytm::CollabChange },
    SaveCollection { id: String, save: bool },
    /// Subscribe to (or unsubscribe from) the artist's channel `channel`, the account's
    /// YouTube subscription; `params` is the Subscribe button's.
    SetSubscribed { channel: String, subscribe: bool, params: Option<String> },
    SetCookie(String),
    Logout,
    SpotifyAccount,
    SpotifyEmailStart(String),
    SpotifyEmailVerify { challenge: crate::spotify::EmailCodeChallenge, code: String },
    SpotifyLogin { username: String, password: String },
    SpotifyWebLogin(String),
    SpotifyLogout,
    SpotifySearch(String),
    SpotifyLibrary,
    SpotifyArtists,
    SpotifyHome,
    SpotifyCredits(String),
    YtmCredits(Box<Track>),
    SpotifyExplore,
}

impl Req {
    fn name(&self) -> &'static str {
        match self {
            Req::Home(_) | Req::HomeMore(_) => "Loading home",
            Req::MoreQuickPicks(_) | Req::MoreTrending(_) => "Loading more picks",
            Req::Explore(_) => "Loading new",
            Req::Search(_) => "Search",
            Req::Suggest { .. } => "Suggest",
            Req::ForgetSearch(_) => "Removing the search",
            Req::RecommendationFeedback { .. } => "Sending recommendation feedback",
            Req::Album { .. } => "Loading album",
            Req::Artist(_) => "Loading artist",
            Req::Playlist { .. } => "Loading playlist",
            Req::Library => "Loading library",
            Req::LikedIds => "Loading favourites",
            Req::History => "Loading history",
            Req::Artists => "Loading artists",
            Req::Account => "Account",
            Req::Channels => "Channels",
            Req::SwitchChannel { .. } => "Switching channel",
            Req::ServerQueue => "Queue from other devices",
            Req::Download { .. } => "Download",
            Req::DeleteDownload(_) => "Deleting download",
            Req::Lyrics(_) => "Lyrics",
            Req::LyricsExtras { .. } => "Translation",
            Req::Art { .. } => "Art",
            Req::ArtistPhoto(_) => "Artist photo",
            Req::AppleArtist { .. } => "Apple artist",
            Req::AppleCover { .. } => "Apple artwork",
            Req::ArtistSignature { .. } => "Artist signature",
            Req::Radio { .. } => "Loading radio",
            Req::SmartShuffle { .. } => "Loading Smart Shuffle recommendations",
            Req::PlayCollection { .. } => "Playback",
            Req::PlayMix(_) => "Loading mix",
            Req::Play { .. } => "Playback",
            Req::WaitOnline { .. } => "Waiting for the connection",
            Req::Like { .. } | Req::LikeMany { .. } => "Update favourites",
            Req::CreatePlaylist { .. } => "Create playlist",
            Req::EditPlaylist { .. } => "Edit playlist",
            Req::AddToPlaylist { .. } => "Add to playlist",
            Req::RemoveFromPlaylist { .. } => "Remove from playlist",
            Req::MovePlaylistTrack { .. } => "Edit playlist",
            Req::DeletePlaylist(_) => "Delete playlist",
            Req::Collaboration(_) => "Loading collaboration",
            Req::SetCollaboration { .. } => "Collaboration",
            Req::SaveCollection { .. } => "Save to library",
            Req::SetSubscribed { subscribe, .. } => if *subscribe { "Subscribe" } else { "Unsubscribe" },
            Req::SetCookie(_) => "Sign in",
            Req::Logout => "Sign out",
            Req::SpotifyAccount => "Spotify account",
            Req::SpotifyEmailStart(_) | Req::SpotifyEmailVerify { .. } | Req::SpotifyLogin { .. } | Req::SpotifyWebLogin(_) => "Spotify sign in",
            Req::SpotifyLogout => "Spotify sign out",
            Req::SpotifySearch(_) => "Spotify search",
            Req::SpotifyLibrary => "Loading Spotify library",
            Req::SpotifyArtists => "Loading followed artists",
            Req::SpotifyHome => "Loading Spotify home",
            Req::SpotifyCredits(_) => "Loading Spotify credits",
            Req::YtmCredits(_) => "Loading YouTube Music credits",
            Req::SpotifyExplore => "Loading Spotify discover",
        }
    }

    /// Background requests fail quietly (logged, no toast).
    fn quiet(&self) -> bool {
        matches!(self, Req::Suggest { .. } | Req::Account | Req::SpotifyAccount | Req::Channels | Req::ServerQueue | Req::LikedIds | Req::Art { .. } | Req::ArtistPhoto(_) | Req::AppleArtist { .. } | Req::AppleCover { .. } | Req::ArtistSignature { .. } | Req::WaitOnline { .. } | Req::HomeMore(_) | Req::MoreTrending(_) | Req::Lyrics(_) | Req::LyricsExtras { .. } | Req::SmartShuffle { .. })
    }
}

pub struct Explore {
    pub new_albums: Vec<Card>,
    pub charts: Vec<Card>,
    pub top: Vec<Track>,
}

pub struct SearchResults {
    pub query: String,
    pub tracks: Vec<Track>,
    pub albums: Vec<Card>,
    pub artists: Vec<Card>,
    /// Extra artists shown only in the Artists row (e.g. collaborators).
    pub suggested_artists: Vec<Card>,
    pub playlists: Vec<Card>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrackDates {
    pub release_date: Option<String>,
    pub added_at: Option<String>,
}

/// An album or playlist page.
pub struct Collection {
    pub id: String,
    pub is_album: bool,
    /// Album's playlist ID for saving it to the account library.
    pub save_id: Option<String>,
    pub title: String,
    pub subtitle: String,
    /// Album artists / playlist owner named in the subtitle, clickable.
    pub artists: Vec<model::Link>,
    pub description: Option<String>,
    pub thumbs: Vec<Thumb>,
    pub tracks: Vec<Track>,
    /// Each track's playlist entry id (`setVideoId`), for removing it; empty for albums.
    pub set_ids: Vec<Option<String>>,
    /// How many songs the playlist's header counts (unplayable ones too, so it can be more
    /// than `tracks`); kept in step with removals and unlikes made here.
    pub count: Option<u64>,
    /// The account's own playlist (editable), not one saved from someone else.
    pub owned: bool,
    /// Release / added timestamps keyed by track ID, when reported by the source.
    pub track_dates: std::collections::HashMap<String, TrackDates>,
}

impl Collection {
    /// The subtitle, with the song count for a playlist.
    pub fn byline(&self) -> String {
        match self.count {
            Some(n) if self.subtitle.is_empty() => format!("{n} songs"),
            Some(n) => format!("{} • {n} songs", self.subtitle),
            None => self.subtitle.clone(),
        }
    }

    /// Take rows out (sorted indices), and out of the count.
    pub fn remove_rows(&mut self, rows: &[usize]) {
        for &i in rows.iter().rev() {
            if i < self.tracks.len() {
                self.tracks.remove(i);
                if i < self.set_ids.len() {
                    self.set_ids.remove(i);
                }
                self.count = self.count.map(|n| n.saturating_sub(1));
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct ArtistPage {
    pub id: String,
    pub name: String,
    pub banner: Vec<Thumb>,
    /// "1.84M monthly audience", as YouTube Music writes it.
    pub audience: Option<String>,
    /// "304K subscribers", as YouTube Music writes it.
    pub subscribers: Option<String>,
    /// "24,212,412 followers", as Spotify counts them (Spotify follows artists; it
    /// doesn't have YouTube-style subscriptions).
    pub followers: Option<String>,
    /// Total artist channel views shown under the About section (e.g. "11,248,625,355 views").
    pub views: Option<String>,
    pub description: Option<String>,
    pub top: Vec<Track>,
    /// "Top songs" playlist behind the shelf's Show all button.
    pub top_playlist: Option<String>,
    pub mix: Option<ytm::MixSeed>,
    pub albums: Vec<Card>,
    pub playlists: Vec<Card>,
    /// Spotify's "Appears On": albums and compilations the artist features on.
    pub appears_on: Vec<Card>,
    /// Spotify's "Featuring <artist>": editorial playlists built around them.
    pub featuring: Vec<Card>,
    /// Spotify's "Artist playlists": playlists the artist made themselves.
    pub artist_playlists: Vec<Card>,
    pub similar: Vec<Card>,
    /// The artist's square photo (the round avatar YouTube shows for them), for small
    /// pictures; `banner` is the wide one and crops badly at that size.
    pub photo: Vec<Thumb>,
    /// The account's subscription to the artist; `None` when YouTube's page has no
    /// subscribe button for them.
    pub following: Option<ArtistSub>,
    /// Spotify's richer artist "About" details; `None` on YouTube Music pages.
    pub spotify_about: Option<SpotifyAbout>,
}

/// Spotify's artist "About" details, all from the `creatorabout` payload the artist
/// page already requests (no extra network calls).
#[derive(Clone, Debug, Default)]
pub struct SpotifyAbout {
    /// "145": Spotify's world rank for the artist ("#145 in the world").
    pub world_rank: Option<u32>,
    /// Whether Spotify has verified the artist.
    pub verified: bool,
    /// Links the artist posted to their profile, (label, url), e.g. Instagram.
    pub socials: Vec<(String, String)>,
}

/// The account's YouTube subscription to an artist's channel: the same one the YouTube
/// Music app and youtube.com share, so subscribing here shows up there.
#[derive(Clone, Debug)]
pub struct ArtistSub {
    /// The channel to subscribe to (usually the artist page's own id).
    pub channel: String,
    pub subscribed: bool,
    /// The `params` YouTube's Subscribe button sends; Unsubscribe goes without.
    pub params: Option<String>,
}

#[derive(Clone)]
pub struct Library {
    pub playlists: Vec<Card>,
    pub albums: Vec<Card>,
    /// That half didn't load (YouTube Music refused it, say): the one shown stays.
    pub playlists_failed: bool,
    pub albums_failed: bool,
}

/// The signed-in account's channels.
pub struct Channels {
    pub list: Vec<ytm::Channel>,
    /// The page id of the one requests go as (`None`: the account's own).
    pub current: Option<String>,
    /// [`ytmapi::Api::epoch`] when listed: a switch picked from here applies only then.
    pub epoch: u64,
}

pub enum Resp {
    Home { account: String, params: Option<String>, page: ytm::HomePage },
    SpotifyHome { account: String, page: ytm::HomePage },
    SpotifyCredits { id: String, credits: Option<crate::spotify::client::TrackCredits> },
    YtmCredits { id: String, credits: Option<ytm::SongCredits> },
    HomeMore(ytm::HomePage),
    QuickPicksMore { seed: String, tracks: Vec<Track> },
    TrendingMore { seed: String, tracks: Vec<Track> },
    Explore(Explore),
    Search(SearchResults),
    SpotifySearch(SearchResults),
    Suggest { query: String, round: u64, terms: Vec<ytm::Suggestion> },
    /// An album or playlist; `more`: the rest of its songs follow in `CollectionMore`.
    Collection { load: u64, c: Collection, more: bool },
    /// The next page of a playlist sent as `Collection` with the same `load`.
    CollectionMore { id: String, load: u64, tracks: Vec<Track>, set_ids: Vec<Option<String>>, more: bool },
    Artist(ArtistPage),
    ArtistPhoto { id: String, thumbs: Vec<Thumb> },
    Library(Library),
    LikedIds(std::collections::HashSet<String>),
    History(Vec<Track>),
    /// The artists the account follows.
    Artists(Vec<Card>),
    Account { name: Option<String> },
    Channels(Channels),
    /// A `Req::SwitchChannel` is done (requests go as `epoch` now), or `error` says why it isn't.
    SwitchedChannel { page_id: Option<String>, epoch: u64, error: Option<String> },
    ServerQueue(ytm::ServerQueue),
    Downloaded { title: String, path: PathBuf },
    DownloadDeleted,
    /// Every source's lyrics for a song (empty when nobody has them).
    Lyrics { video_id: String, lyrics: LyricsSet },
    /// Romanization/translation for one source's lines, arriving after them.
    LyricsExtras { video_id: String, source: String, target: String, extras: crate::translate::Extras },
    Art { key: String, art: Art },
    /// Apple's page for an artist, when there is one (`None`: no match, or no token).
    AppleArtist { id: String, info: Option<crate::apple::Artwork> },
    /// Apple's motion sleeve for a release; `key` is what the UI asked it for.
    AppleCover { key: String, motion: Option<crate::apple::Motion> },
    /// A signature for an artist, already whitened for the header.
    ArtistSignature { key: String, signature: Option<crate::artist_signature::Signature> },
    Radio { seed: String, tracks: Vec<Track> },
    SmartShuffle { round: u64, result: Result<Vec<Track>, String> },
    /// What was asked to play (a `Req::PlayCollection`), and its songs.
    PlayQueue { target: Target, tracks: Vec<Track> },
    Liked { video_id: String, like: bool },
    /// A run of likes or unlikes: `taken` just went through, `done` of `total` tried.
    LikeProgress { taken: Vec<String>, done: usize, total: usize, like: bool },
    /// The songs YouTube Music took, and the ones it refused.
    LikedMany { video_ids: Vec<String>, failed: Vec<String>, like: bool },
    PlaylistCreated { id: String, songs: usize },
    PlaylistChanged { id: String, message: &'static str },
    /// The account's subscription to the artist's channel `channel` is now `subscribed`.
    Subscribed { channel: String, subscribed: bool },
    Collaboration(ytm::Collaboration),
    /// Playback for `generation` failed before reaching the audio engine.
    /// `offline`: there's no connection, so it's not the song's fault.
    PlayError { generation: u64, msg: String, offline: bool },
    /// The connection a play was waiting for is back.
    Online { generation: u64 },
    /// What `generation` is playing from a hi-res source (codec, rate, depth, size).
    AudioInfo { generation: u64, info: crate::hires::Info },
    /// Play `generation` is the song version of the music video that was asked for
    /// (`None` when YouTube Music didn't provide a matching song version).
    PlayingAs { generation: u64, listed: String, song: Option<Track> },
    LoggedIn(bool),
    SpotifyAuth {
        username: Option<String>,
        challenge: Option<crate::spotify::EmailCodeChallenge>,
        message: Option<String>,
    },
    SpotifyArtists(Vec<Card>),
    SpotifyLibrary {
        account: String,
        library: Library,
        artists: Option<Vec<Card>>,
        liked: Vec<String>,
    },
    /// A past search left the account's history; the list already shows it gone.
    SearchForgotten,
    RecommendationFeedback { id: String, action: ytm::RecommendationAction },
    Error(String),
}

impl Resp {
    /// An answer that belongs to the signed-in account and channel it was asked as.
    fn is_account_scoped(&self) -> bool {
        matches!(
            self,
            Resp::Home { .. }
                | Resp::SpotifyHome { .. }
                | Resp::HomeMore(_)
                | Resp::RecommendationFeedback { .. }
                | Resp::QuickPicksMore { .. }
                | Resp::TrendingMore { .. }
                | Resp::Suggest { .. }
                | Resp::Library(_)
                | Resp::LikedIds(_)
                | Resp::History(_)
                | Resp::Artists(_)
                | Resp::Account { .. }
                | Resp::Channels(_)
                | Resp::ServerQueue(_)
                | Resp::Liked { .. }
                | Resp::LikeProgress { .. }
                | Resp::LikedMany { .. }
        )
    }

    /// An album or playlist load that ends without more songs: also sent when it fails,
    /// so the page stops waiting for it.
    fn ended(id: String, load: u64) -> Self {
        Resp::CollectionMore { id, load, tracks: Vec::new(), set_ids: Vec::new(), more: false }
    }
}

/// Likes and unlikes go one after another, this far apart. YouTube Music answers faster
/// ones as taken and then drops many: on a test account 9 of 20 unlikes sent back to back
/// stayed liked, against 1 of 20 sent 400 ms apart; on a limited account 576 of 1,296
/// likes sent back to back were dropped, and liking those again took as long as pacing.
pub const LIKE_GAP: std::time::Duration = std::time::Duration::from_millis(400);

/// One run of many likes at a time (a selection here, or a Spotify transfer): run side by
/// side, one undoes the other (a transfer skips songs as liked that an unlike run then
/// takes out).
pub static LIKES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How long one like or unlike may take. Taken ones answer in about a quarter second;
/// ones YouTube Music refuses while it limits the account are held 8–9 s before the 403
/// (two of ten unlikes cost 17 of 27 s; in a transfer one like in six or so hangs).
/// Sending it again is harmless (liking a liked song changes nothing) and usually goes
/// straight through.
pub const LIKE_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// Like or unlike one song; whether YouTube Music took it. Refusals are retried by the
/// API (after its shared pause while the account is limited); one that hangs or fails is
/// sent again, up to three times in all.
async fn like_one(api: &ytmapi::Api, id: &str, like: bool) -> bool {
    for tries in 0..3 {
        match tokio::time::timeout(LIKE_WAIT, ytm::set_like(api, id, like)).await {
            Ok(Ok(())) => return true,
            Ok(Err(e)) => log::debug!("like={like} {id}: {e:#}"),
            // Not refused yet: again right away.
            Err(_) => {
                log::debug!("like={like} {id}: no answer in {LIKE_WAIT:?}; sending it again");
                continue;
            }
        }
        if tries < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    false
}

/// Like or unlike a selection, one at a time (paced, see `LIKE_GAP`), then check
/// Liked Music and try again what didn't take. `progress(taken, tried)` after each song.
/// Returns the ones taken and the ones refused; unlikes still listed once checking stops
/// getting anywhere count as refused, likes don't (songs that can't be played are liked but not listed).
/// One run at a time, transfers included (`LIKES`); `progress(None, 0)` while waiting its turn.
pub async fn like_many(api: &ytmapi::Api, ids: Vec<String>, like: bool, mut progress: impl FnMut(Option<&str>, usize)) -> (Vec<String>, Vec<String>) {
    let epoch = api.epoch();
    let _turn = match LIKES.try_lock() {
        Ok(turn) => turn,
        Err(_) => {
            progress(None, 0);
            LIKES.lock().await
        }
    };
    // A channel switch went first: these were picked in the other channel's lists.
    if api.epoch() != epoch {
        log::info!("likes: {} not sent, the account or channel changed while they waited", ids.len());
        return (Vec::new(), ids);
    }
    let total = ids.len();
    let mut failed = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let taken = like_one(api, id, like).await;
        if !taken {
            failed.push(id.clone());
        }
        progress(taken.then_some(id.as_str()), i + 1);
        tokio::time::sleep(LIKE_GAP).await;
    }
    // Check and try again while it gets anywhere: a throttled account takes a few rounds.
    let (mut before, mut stuck) = (usize::MAX, 0);
    for round in 0..10 {
        if total < 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let listed: std::collections::HashSet<String> = match ytm::playlist(api, "LM", true, None).await {
            Ok(lm) => lm.tracks.into_iter().map(|t| t.id).collect(),
            Err(e) => {
                log::warn!("checking likes: {e:#}");
                break;
            }
        };
        let left: Vec<String> = ids.iter().filter(|id| listed.contains(*id) != like && !failed.contains(*id)).cloned().collect();
        log::debug!("like={like} check {round}: Liked Music lists {}, {} of {total} not taken yet", listed.len(), left.len());
        if left.is_empty() {
            break;
        }
        stuck = if left.len() < before { 0 } else { stuck + 1 };
        before = left.len();
        if stuck == 2 || round == 9 {
            if !like {
                failed.extend(left);
            }
            break;
        }
        // The second go is paced either way.
        for id in &left {
            like_one(api, id, like).await;
            tokio::time::sleep(LIKE_GAP).await;
        }
    }
    let done: Vec<String> = ids.into_iter().filter(|id| !failed.contains(id)).collect();
    (done, failed)
}

/// Preferred quality for streaming or downloading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Quality {
    Auto,
    Low,
    #[default]
    Normal,
    High,
}

impl Quality {
    pub const OPTIONS: [(Self, &'static str); 4] = [
        (Self::Auto, "Auto"),
        (Self::Low, "Low"),
        (Self::Normal, "Normal"),
        (Self::High, "High"),
    ];

    pub const DOWNLOAD_OPTIONS: [(Self, &'static str); 3] = [
        (Self::Low, "Low"),
        (Self::Normal, "Normal"),
        (Self::High, "High"),
    ];

    pub fn prefers_high(self) -> bool {
        matches!(self, Self::Auto | Self::High)
    }

    fn aac_itags(self) -> &'static [u64] {
        match self {
            Self::Low => &[139, 140, 141],
            Self::Normal => &[140, 139, 141],
            Self::Auto | Self::High => &[141, 140, 139],
        }
    }

    fn public_itags(self, download: bool) -> &'static [u64] {
        match (self, download) {
            (Self::Low, true) => &[139, 140],
            (Self::Low, false) => &[249, 250, 139, 140, 251],
            (_, true) => &[140, 139],
            (_, false) => &[251, 140, 139],
        }
    }
}

/// A video ID, the quality requested for it, and its stream buffer.
type StreamSlot = Arc<std::sync::Mutex<Option<(String, Quality, Arc<Shared>)>>>;

#[derive(Clone, Copy, PartialEq)]
enum ResolveMode {
    Playback,
    Prefetch,
    Download,
}

#[derive(Default)]
struct Prefetch {
    revision: u64,
    listed: Option<String>,
    task: Option<tokio::task::AbortHandle>,
    ready: Option<(String, Quality, Arc<Shared>)>,
    decoder: Option<Box<stream::TrackDecoder>>,
}

impl Prefetch {
    fn reset(&mut self) {
        self.revision += 1;
        self.listed = None;
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if let Some((_, _, stream)) = self.ready.take() {
            stream.cancel();
        }
        self.decoder = None;
    }

    fn reusable(&self, listed: &str, quality: Quality) -> bool {
        self.listed.as_deref() == Some(listed)
            && self.ready.as_ref().is_some_and(|(_, q, s)| *q == quality && !s.is_cancelled() && s.error().is_none())
    }

    fn publish(&mut self, revision: u64, id: String, quality: Quality, stream: Arc<Shared>) {
        // Aborting a task can't stop a synchronous section already in progress.
        if self.revision == revision {
            self.ready = Some((id, quality, stream));
        } else {
            stream.cancel();
        }
    }

    fn take(&mut self, id: &str, quality: Quality, from_start: bool) -> Option<(Arc<Shared>, Option<Box<stream::TrackDecoder>>)> {
        let ready = self.ready.take().and_then(|(name, q, stream)| {
            if name != id || q != quality || stream.error().is_some() || stream.is_cancelled() {
                stream.cancel();
                return None;
            }
            let decoder = self.decoder.take().filter(|_| from_start);
            if decoder.is_some() {
                stream.activate_preview();
            } else {
                stream.fetch_ahead();
            }
            Some((stream, decoder))
        });
        self.reset();
        ready
    }
}
type SongCell = Arc<tokio::sync::OnceCell<Option<Track>>>;

/// Allow time for the account check, Premium pairing and a fallback search.
const PLAY_SONG_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// A prefetch has until the song before it ends.
const PREFETCH_SONG_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
/// How long playback waits for the hi-res sources before falling back to YouTube. A cold
/// addon mints a lossless URL in a few seconds, and every source is asked at once.
const HIRES_WAIT: std::time::Duration = std::time::Duration::from_millis(2000);
/// Give Premium audio its existing head start and keep batch downloads conservative.
const DEFAULT_HEDGE_DELAY: std::time::Duration = std::time::Duration::from_millis(1500);
/// Equivalent public formats can race sooner during playback and prefetch.
const PLAYBACK_HEDGE_DELAY: std::time::Duration = std::time::Duration::from_millis(450);

#[derive(Clone)]
pub struct Backend {
    rt: Arc<Runtime>,
    api: Arc<ytmapi::Api>,
    tx: Sender<Resp>,
    audio: AudioHandle,
    wake: Arc<dyn Fn() + Send + Sync>,
    data_dir: PathBuf,
    lyrics: Arc<lyrics::Client>,
    translate: Arc<crate::translate::Client>,
    /// The upcoming track, resolved and downloading ahead of time.
    prefetched: Arc<std::sync::Mutex<Prefetch>>,
    /// The stream most recently started, kept so a replay of a fully downloaded song
    /// (repeat one, restart) doesn't download it again.
    current: StreamSlot,
    jsc: Arc<jsc::Solver>,
    /// Whether the signed-in account has Premium; checked once per sign-in. A failed
    /// check is retried no sooner than `PREMIUM_RETRY` later.
    premium: Arc<tokio::sync::Mutex<Result<bool, Option<std::time::Instant>>>>,
    streaming_quality: Arc<std::sync::Mutex<Quality>>,
    download_quality: Arc<std::sync::Mutex<Quality>>,
    /// The listener's hi-res addons, in the order their links were given.
    hires: Arc<std::sync::RwLock<Vec<Arc<hires::Client>>>>,
    /// Ask the addons for Dolby Atmos renditions when they offer one.
    atmos: Arc<std::sync::atomic::AtomicBool>,
    /// Songs the listener sent back to YouTube audio: no addon copy until they leave.
    reverted: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// Sources that failed mid-stream for a track, quarantined briefly so retries pick another source.
    failed_sources: Arc<std::sync::Mutex<FailedSources>>,
    /// Recently probed, non-expired YouTube stream URLs so rapid seeks/re-opens avoid extra `/player` calls.
    resolved_cache: Arc<std::sync::Mutex<ResolvedUrlCache>>,
    /// Song versions (`None`: no match), by video, account epoch and Premium
    /// status. Listings, prefetch and playback share each lookup.
    songs: Arc<std::sync::Mutex<std::collections::HashMap<(String, u64, bool), SongCell>>>,
    /// Native Spotify client (Login5 + spclient protobuf APIs).
    spotify: Arc<crate::spotify::SpotifyClient>,
    /// Matched YouTube Music stream tracks for `spotify:track:...` URIs.
    spotify_matches: Arc<tokio::sync::Mutex<std::collections::HashMap<String, SongCell>>>,
}

impl Backend {
    pub fn new(
        storage: PathBuf,
        tx: Sender<Resp>,
        audio: AudioHandle,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> anyhow::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(6)
            .thread_name("net")
            .enable_all()
            .build()?;
        std::fs::create_dir_all(&storage)?;
        let data_dir = storage;
        let http = crate::proxy::http();
        let lyrics = Arc::new(lyrics::Client::new(http.clone()));
        let translate = Arc::new(crate::translate::Client::new(http, &data_dir));
        let jsc = Arc::new(jsc::Solver::new(&data_dir));
        let api = Arc::new(ytmapi::Api::new(&data_dir));
        let spotify = Arc::new(crate::spotify::SpotifyClient::new(data_dir.clone()));
        if crate::proxy::needs_relay()
            && let Err(e) = rt.block_on(crate::proxy::start_relay())
        {
            log::warn!("proxy relay: {e:#}");
        }
        let backend = Self { rt: Arc::new(rt), api, tx, audio, wake, prefetched: Default::default(), current: Default::default(), data_dir, lyrics, translate, jsc, premium: Arc::new(tokio::sync::Mutex::new(Err(None))), streaming_quality: Default::default(), download_quality: Default::default(), hires: Default::default(), atmos: Default::default(), reverted: Default::default(), failed_sources: Default::default(), resolved_cache: Default::default(), songs: Default::default(), spotify, spotify_matches: Default::default() };
        backend.keep_signed_in();
        Ok(backend)
    }

    /// Refresh the session's cookies every few minutes, as an open YouTube tab does:
    /// Google signs out a copy that stops taking new ones.
    fn keep_signed_in(&self) {
        const EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);
        let this = self.clone();
        self.rt.spawn(async move {
            loop {
                if this.api.account().is_some() {
                    this.api.ensure_visitor().await;
                    match this.api.rotate().await {
                        Ok(()) => log::debug!("session cookies refreshed"),
                        Err(e) if e.is::<webmusic::Revoked>() => this.check_session().await,
                        Err(e) => log::info!("refreshing session cookies failed: {e:#}"),
                    }
                }
                tokio::time::sleep(EVERY).await;
            }
        });
    }

    /// Something suggested Google signed the session out. When YouTube confirms it no
    /// longer knows the session, sign out here too and say so, rather than every
    /// signed-in page failing on its own.
    async fn check_session(&self) {
        // Several requests answered at once ask together; one check is enough.
        static CHECKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one = CHECKING.lock().await;
        if self.api.account().is_none() {
            return;
        }
        // Signing out deletes the session, so only once youtube.com shows it signed out
        // twice, a minute apart (each after a rotation, which can bring it back). One
        // signed-out answer can be a hiccup (throttling, a consent or "unusual traffic"
        // page), and a refused rotation alone isn't proof either: the clients whose
        // sessions last never sign out on their own.
        for attempt in 0..2 {
            if let Err(e) = self.api.rotate().await {
                log::info!("rotating cookies while checking the session: {e:#}");
            }
            let Some(account) = self.api.account() else { return };
            match self.api.session_from_cookie(&account.cookie).await {
                Ok(_) => return,
                Err(e) if e.is::<ytmapi::NotSignedIn>() => {
                    log::warn!("signed-in session looks signed out ({}): {e:#}", if attempt == 0 { "checking again in a minute" } else { "twice" });
                    if attempt == 0 {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    }
                }
                // Offline, throttled or similar: nothing learned.
                Err(e) => {
                    log::info!("couldn't check the session: {e:#}");
                    return;
                }
            }
        }
        log::warn!("signed-in session no longer valid");
        self.forget_session().await;
        let _ = self.tx.send(Resp::LoggedIn(false));
        let _ = self.tx.send(Resp::Error("Your YouTube sign-in expired. Sign in again to get your library back".into()));
        self.wake();
    }

    /// Act as another of the account's channels. Not while likes of a selection or a
    /// transfer are running: they'd go on as the new channel.
    async fn switch_channel(&self, page_id: Option<String>, epoch: u64) -> anyhow::Result<u64> {
        let _likes = LIKES.try_lock().map_err(|_| anyhow::anyhow!("Wait until the likes going through are done"))?;
        // A Premium check running now is for the old channel: let it finish, then forget it.
        let mut premium = self.premium.lock().await;
        let epoch = self.api.switch_channel(page_id, epoch)?;
        *premium = Err(None);
        drop(premium);
        self.failed_sources.lock_unpoisoned().clear_all();
        self.resolved_cache.lock_unpoisoned().clear_all();
        self.warm_signed_in();
        log::info!("switched channel");
        Ok(epoch)
    }

    async fn forget_session(&self) {
        self.api.sign_out();
        self.failed_sources.lock_unpoisoned().clear_all();
        self.resolved_cache.lock_unpoisoned().clear_all();
        *self.premium.lock().await = Err(None);
        let profile = self.login_profile();
        let _ = tokio::task::spawn_blocking(move || crate::login::forget(&profile)).await;
    }

    pub fn api(&self) -> Arc<ytmapi::Api> {
        self.api.clone()
    }

    /// The shared client (see `proxy::http`).
    pub fn http(&self) -> reqwest::Client {
        crate::proxy::http()
    }

    /// Client for YouTube player and googlevideo streams (pinned to IPv4 when required).
    pub fn youtube_http(&self) -> reqwest::Client {
        crate::proxy::youtube_http()
    }

    /// Open a connection to www.youtube.com, which the next song's visionOS `/player`
    /// call then takes instead of a TLS handshake of its own (0.2-0.5 s).
    /// At most once a minute; the shared client keeps it open for two.
    fn warm_player(&self) {
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if now.saturating_sub(LAST.load(Ordering::Relaxed)) < 60 {
            return;
        }
        LAST.store(now, Ordering::Relaxed);
        let http = self.youtube_http();
        self.rt.spawn(async move {
            let r = http.get(innertube::WARM_URL).header("User-Agent", innertube::UA).timeout(std::time::Duration::from_secs(5)).send().await;
            if let Err(e) = r {
                log::debug!("couldn't warm up the player connection: {}", e.without_url());
            }
        });
    }

    pub fn spawn<F: Future<Output = ()> + Send + 'static>(&self, f: F) {
        self.rt.spawn(f);
    }

    pub fn wake(&self) {
        (self.wake)()
    }

    pub fn request(&self, req: Req) {
        let (what, quiet) = (req.name(), req.quiet());
        // Browsing comes before picking a song: have its `/player` call's connection ready.
        if !quiet && !matches!(req, Req::Play { .. } | Req::DeleteDownload(_)) {
            self.warm_player();
        }
        let play_gen = match &req {
            Req::Play { generation, .. } => Some(*generation),
            _ => None,
        };
        let collection = match &req {
            Req::Album { id, load } | Req::Playlist { id, load, .. } => Some((id.clone(), *load)),
            _ => None,
        };
        let this = self.clone();
        let t0 = std::time::Instant::now();
        let epoch = self.api.epoch();
        let task = self.rt.spawn(async move {
            let r = this.handle(req).await;
            log::debug!("{what}: done in {:?}", t0.elapsed());
            r
        });
        let this = self.clone();
        self.rt.spawn(async move {
            // A panic in a handler (or a library it calls) fails just this request,
            // reported like any other error.
            let resp = match task.await {
                Ok(resp) => resp,
                Err(e) if e.is_panic() => {
                    log::error!("{what}: request panicked");
                    match play_gen {
                        Some(generation) => Some(Resp::PlayError { generation, msg: "YouTube didn't respond properly".into(), offline: false }),
                        None => (!quiet).then(|| Resp::Error(format!("{what} failed: YouTube didn't respond properly"))),
                    }
                }
                Err(_) => None,
            };
            // An album or playlist load that failed ends too, so its page stops waiting.
            if let Some((id, load)) = collection
                && !matches!(resp, Some(Resp::Collection { .. } | Resp::CollectionMore { .. }))
            {
                let _ = this.tx.send(Resp::ended(id, load));
            }
            // Asked as another sign-in or channel than the one now used: it isn't this one's.
            let resp = resp.filter(|r| {
                let stale = this.api.epoch() != epoch && r.is_account_scoped();
                if stale {
                    log::debug!("{what}: answer for the previous account or channel dropped");
                }
                !stale
            });
            if let Some(resp) = resp {
                let _ = this.tx.send(resp);
                this.wake();
            }
            if this.api.take_signed_out() {
                this.check_session().await;
            }
        });
    }

    async fn handle(&self, req: Req) -> Option<Resp> {
        let api = &*self.api;
        // Personalised pages ask as the account when signed in, like music.youtube.com.
        let me = self.is_logged_in();
        let (what, quiet) = (req.name(), req.quiet());
        let res: anyhow::Result<Option<Resp>> = async {
            let mut response = match req {
                Req::Home(params) => Resp::Home {
                    account: self.ytm_home_id(),
                    page: self.home(params.as_deref(), me).await?,
                    params,
                },
                Req::HomeMore(token) => Resp::HomeMore(ytm::home_more(api, &token, me).await?),
                Req::MoreQuickPicks(seed) => {
                    let tracks = ytm::radio(api, &seed, me, 0).await?;
                    Resp::QuickPicksMore { seed, tracks }
                }
                Req::MoreTrending(seed) => {
                    // Just the first page of recommendations. Skip video-only
                    // results instead of starting extra song lookups for them.
                    let mut tracks = ytm::radio(api, &seed, me, 0).await?;
                    tracks.retain(|t| !t.music_video);
                    Resp::TrendingMore { seed, tracks }
                }
                Req::Explore(preferred_artists) => self.explore(&preferred_artists, me).await?,
                Req::Search(query) => self.search(query, me).await?,
                Req::Suggest { query, round } => {
                    let terms = ytm::suggestions(api, &query, me).await?.into_iter().take(8).collect();
                    Resp::Suggest { query, round, terms }
                }
                Req::ForgetSearch(token) => {
                    ytm::forget_search(api, &token).await?;
                    Resp::SearchForgotten
                }
                Req::RecommendationFeedback { id, token, epoch, action } => {
                    ytm::recommendation_feedback(api, &token, epoch).await?;
                    Resp::RecommendationFeedback { id, action }
                }
                Req::Album { id, load } if crate::spotify::is_spotify_id(&id) => {
                    Resp::Collection { load, c: self.spotify.album_page(&id).await?, more: false }
                }
                Req::Album { id, load } => Resp::Collection { load, c: ytm::album(api, &id).await?, more: false },
                Req::Playlist { id, load, stream: false } if crate::spotify::is_spotify_id(&id) => {
                    Resp::Collection { load, c: self.spotify.playlist_full(&id).await?, more: false }
                }
                Req::Playlist { id, load, stream: false } => Resp::Collection { load, c: ytm::playlist(api, &id, me, None).await?, more: false },
                Req::Playlist { id, load, stream: true } if crate::spotify::is_spotify_id(&id) => {
                    self.stream_spotify_playlist(id, load).await?
                }
                Req::Playlist { id, load, stream: true } => return self.stream_playlist(id, load, me).await.map(Some),
                Req::Artist(id) if crate::spotify::is_spotify_id(&id) => Resp::Artist(self.spotify.artist_page(&id).await?),
                Req::Artist(id) => Resp::Artist(ytm::artist(api, &id).await?),
                // The artist page's header picture, cropped square where it's drawn.
                Req::ArtistPhoto(id) if crate::spotify::is_spotify_id(&id) => {
                    let a = self.spotify.artist_page(&id).await?;
                    let thumbs = if a.photo.is_empty() { a.banner } else { a.photo };
                    Resp::ArtistPhoto { thumbs, id }
                }
                Req::ArtistPhoto(id) => {
                    // The round avatar is the square photo, not the wide banner: a square
                    // cut of that crops the face.
                    let a = ytm::artist(api, &id).await?;
                    let thumbs = if a.photo.is_empty() { a.banner } else { a.photo };
                    Resp::ArtistPhoto { thumbs, id }
                }
                Req::Library => self.library().await?,
                Req::LikedIds => {
                    let liked = ytm::playlist(api, "LM", true, None).await?;
                    Resp::LikedIds(liked.tracks.into_iter().map(|t| t.id).collect())
                }
                Req::History => Resp::History(ytm::history(api).await?),
                Req::Artists => Resp::Artists(ytm::library_artists(api).await?),
                Req::Account => {
                    let (name, _photo) = ytm::account(api).await?;
                    Resp::Account { name }
                }
                Req::Channels => {
                    let epoch = api.epoch();
                    let list = ytm::channels(api).await?;
                    Resp::Channels(Channels { list, current: api.account().and_then(|a| a.channel().map(str::to_owned)), epoch })
                }
                Req::SwitchChannel { page_id, epoch } => match self.switch_channel(page_id.clone(), epoch).await {
                    Ok(epoch) => Resp::SwitchedChannel { page_id, epoch, error: None },
                    Err(e) => {
                        log::warn!("switching channel failed: {e:#}");
                        Resp::SwitchedChannel { page_id, epoch, error: Some(e.to_string()) }
                    }
                },
                Req::ServerQueue => match ytm::server_queue(api).await? {
                    Some(q) => Resp::ServerQueue(q),
                    None => return Ok(None),
                },
                Req::Lyrics(track) => {
                    self.handle_lyrics(&track).await;
                    return Ok(None);
                }
                Req::LyricsExtras { video_id, source, lines, lang, target } => {
                    let key = format!("{video_id}_{source}");
                    let Some(extras) = self.translate.extras(&key, &lines, lang.as_deref(), &target).await else { return Ok(None) };
                    Resp::LyricsExtras { video_id, source, target, extras }
                }
                Req::Art { key, url } => {
                    let local = crate::downloads::offline_cover(&url).await;
                    // Backfill artwork missing from older downloads without rewriting their audio.
                    let missing = local.is_none().then(|| crate::downloads::path(&key)).flatten();
                    let bytes = match local {
                        Some(bytes) => bytes,
                        None => {
                            let px = if missing.is_some() { 1200 } else { 2 * crate::art::SIZE };
                            self.http().get(model::sized(&url, px)).send().await?.error_for_status()?.bytes().await?.to_vec()
                        }
                    };
                    let art = tokio::task::spawn_blocking(move || {
                        if let Some(path) = missing {
                            crate::downloads::save_cover(&path, &bytes);
                        }
                        crate::art::process(&bytes)
                    }).await??;
                    Resp::Art { key, art }
                }
                Req::AppleArtist { id, name } => {
                    let info = crate::apple::artist(&self.http(), &name).await;
                    log::info!("apple artist '{name}': {}", match &info {
                        Some(a) => match &a.logo {
                            Some(l) => format!("'{}' wordmark {}x{}", a.name, l.w, l.h),
                            None => format!("'{}' in type (no wordmark)", a.name),
                        },
                        None => "no answer".to_owned(),
                    });
                    Resp::AppleArtist { id, info }
                }
                Req::AppleCover { key, album, artist, title } => {
                    let motion = match title.as_deref() {
                        Some(t) => crate::apple::song_motion(&self.http(), t, &artist, Some(&album)).await,
                        None => crate::apple::album_motion(&self.http(), &album, &artist).await,
                    };
                    if motion.is_none() {
                        log::debug!("apple: no motion sleeve for '{album}' by '{artist}'");
                    }
                    Resp::AppleCover { key, motion }
                }
                Req::ArtistSignature { key, endpoint, name } => {
                    let signature = crate::artist_signature::lookup(&self.http(), &endpoint, &name).await;
                    log::info!("artist signature: {}", match &signature {
                        Some(s) => format!("found one for '{name}' ({}x{})", s.width, s.height),
                        None => format!("none for '{name}'"),
                    });
                    Resp::ArtistSignature { key, signature }
                }
                Req::Radio { seed, song_of: _ } if crate::spotify::is_spotify_id(&seed) => {
                    let mut tracks = self.spotify.radio(&seed).await?;
                    tracks.retain(|t| t.id != seed);
                    Resp::Radio { seed, tracks }
                }
                Req::Radio { seed, song_of } => {
                    // A music video's radio is music videos; its song's is songs, as from the
                    // song itself. The lookup is shared with its play's (one per video).
                    let song = self.song_version(&seed, song_of.as_deref(), PREFETCH_SONG_WAIT).await.unwrap_or_default();
                    if song_of.is_some() && song.is_none() {
                        return Ok(Some(Resp::Radio { seed, tracks: Vec::new() }));
                    }
                    let from = song.as_ref().map_or(&seed, |s| &s.id);
                    let mut tracks = ytm::radio(api, from, false, 50).await?;
                    // The radio starts with its seed, which is playing already.
                    tracks.retain(|t| t.id != *from);
                    Resp::Radio { seed, tracks }
                }
                Req::SmartShuffle { round, seed } => {
                    let result = self.spotify.radio(&seed).await.map_err(|error| error.to_string());
                    Resp::SmartShuffle { round, result }
                }
                Req::PlayCollection { target } => {
                    let tracks = match &target {
                        Target::Album(id) if crate::spotify::is_spotify_id(id) => self.spotify.album_page(id).await?.tracks,
                        Target::Playlist(id) if crate::spotify::is_spotify_id(id) => self.spotify.playlist_page(id, 0, 100).await?.0.tracks,
                        Target::Artist(id) if crate::spotify::is_spotify_id(id) => self.spotify.artist_page(id).await?.top,
                        Target::Album(id) => ytm::album(api, id).await?.tracks,
                        Target::Playlist(id) => ytm::playlist(api, id, me, None).await?.tracks,
                        Target::Artist(id) => ytm::artist(api, id).await?.top,
                        Target::Song(t) => vec![t.clone()],
                    };
                    Resp::PlayQueue { target, tracks }
                }
                Req::PlayMix(seed) => {
                    let tracks = ytm::play_mix(api, &seed, me).await?;
                    Resp::PlayQueue { target: Target::Playlist(seed.playlist_id), tracks }
                }
                Req::DeleteDownload(id) => {
                    tokio::task::spawn_blocking(move || crate::downloads::delete_download(&id)).await??;
                    Resp::DownloadDeleted
                }
                Req::Download { track: t, for_video, batch } => {
                    let Some(job) = crate::downloads::DownloadJob::start_in_batch(&t, batch) else { return Ok(None) };
                    self.wake();
                    let res = tokio::select! {
                        biased;
                        _ = job.cancelled() => {
                            log::info!("download {}: cancelled", t.id);
                            return Ok(None);
                        }
                        res = self.download(&t, for_video, &job) => res,
                    };
                    match res {
                        Ok(path) => {
                            if let Some(b) = batch {
                                crate::downloads::mark_batch_done(b);
                            }
                            Resp::Downloaded { title: t.title, path }
                        }
                        Err(e) => {
                            if batch.is_some() {
                                crate::downloads::cancel(&t.id);
                            }
                            return Err(e);
                        }
                    }
                }
                Req::Play { video_id, generation, at, report, extra } => {
                    let PlayExtra { song_of, song, track } = *extra;
                    match self.start_playback(&video_id, song_of.as_ref(), song, track.as_ref(), generation, at, report).await {
                        Ok(()) => return Ok(None),
                        Err(e) => Resp::PlayError {
                            generation,
                            msg: network_message(&e).map(str::to_owned).unwrap_or_else(|| format!("{e:#}")),
                            offline: !crate::proxy::online().await,
                        },
                    }
                }
                Req::WaitOnline { generation } => {
                    if !crate::proxy::wait_online(|| self.audio.status.wanted_gen.load(Ordering::Relaxed) == generation).await {
                        return Ok(None);
                    }
                    Resp::Online { generation }
                }
                Req::Like { video_id, like } if crate::spotify::is_spotify_id(&video_id) => {
                    self.spotify.set_saved(&video_id, like).await?;
                    Resp::Liked { video_id, like }
                }
                Req::Like { video_id, like } => {
                    ytm::set_like(api, &video_id, like).await?;
                    Resp::Liked { video_id, like }
                }
                Req::LikeMany { video_ids, like } => self.like_many(video_ids, like).await?,
                Req::CreatePlaylist { title, video_ids, spotify: true } => {
                    let id = self.spotify.create_playlist(&title, &video_ids).await?;
                    Resp::PlaylistCreated { id, songs: video_ids.len() }
                }
                Req::CreatePlaylist { title, video_ids, spotify: false } => {
                    anyhow::ensure!(!video_ids.iter().any(|id| crate::spotify::is_spotify_id(id)), "Select YouTube Music tracks for this playlist");
                    let id = match video_ids.as_slice() {
                        [] => ytm::create_playlist(api, &title, None).await?,
                        [one] => ytm::create_playlist(api, &title, Some(one)).await?,
                        many => ytm::create_playlist_with(api, &title, many).await?,
                    };
                    Resp::PlaylistCreated { id, songs: video_ids.len() }
                }
                Req::EditPlaylist { id, title, description, privacy } => {
                    ytm::edit_playlist(api, &id, &title, &description, privacy.as_deref()).await?;
                    Resp::PlaylistChanged { id, message: "Playlist updated" }
                }
                Req::AddToPlaylist { playlist_id, video_ids } => {
                    if crate::spotify::is_spotify_id(&playlist_id) {
                        self.spotify.add_to_playlist(&playlist_id, &video_ids).await?;
                    } else {
                        anyhow::ensure!(!video_ids.iter().any(|id| crate::spotify::is_spotify_id(id)), "Select YouTube Music tracks for this playlist");
                        ytm::add_videos(api, &playlist_id, &video_ids).await?;
                    }
                    Resp::PlaylistChanged { id: playlist_id, message: "Added to playlist" }
                }
                Req::RemoveFromPlaylist { playlist_id, items } => {
                    ytm::remove_videos(api, &playlist_id, &items).await?;
                    Resp::PlaylistChanged { id: playlist_id, message: "Removed from playlist" }
                }
                Req::MovePlaylistTrack { playlist_id, set_video_id, before_set_video_id, from, to } => {
                    if from != to {
                        if crate::spotify::is_spotify_id(&playlist_id) {
                            let insert_before = crate::spotify::client::reorder_insert_before(from, to);
                            self.spotify.reorder_playlist(&playlist_id, from, insert_before).await?;
                        } else {
                            let set_id = set_video_id.as_deref().ok_or_else(|| anyhow::anyhow!("Missing playlist entry id"))?;
                            ytm::move_video(api, &playlist_id, set_id, before_set_video_id.as_deref()).await?;
                        }
                    }
                    return Ok(None);
                }
                Req::DeletePlaylist(id) => {
                    ytm::delete_playlist(api, &id).await?;
                    Resp::PlaylistChanged { id, message: "Playlist deleted" }
                }
                Req::Collaboration(id) => Resp::Collaboration(ytm::collaboration(api, &id).await?),
                Req::SetCollaboration { info, change } => {
                    ytm::set_collaboration(api, &info, change).await?;
                    Resp::Collaboration(ytm::collaboration(api, &info.playlist_id).await?)
                }
                Req::SaveCollection { id, save } if crate::spotify::is_spotify_id(&id) => {
                    self.spotify.set_saved(&id, save).await?;
                    Resp::PlaylistChanged { id, message: if save { "Saved to library" } else { "Removed from library" } }
                }
                Req::SaveCollection { id, save } => {
                    ytm::save_collection(api, &id, save).await?;
                    Resp::PlaylistChanged { id, message: if save { "Saved to library" } else { "Removed from library" } }
                }
                Req::SetSubscribed { channel, subscribe, .. } if crate::spotify::is_spotify_id(&channel) => {
                    self.spotify.set_saved(&channel, subscribe).await?;
                    Resp::Subscribed { channel, subscribed: subscribe }
                }
                Req::SetSubscribed { channel, subscribe, params } => {
                    ytm::set_subscribed(api, &channel, subscribe, params.as_deref()).await?;
                    Resp::Subscribed { channel, subscribed: subscribe }
                }
                Req::SetCookie(input) => {
                    self.set_cookie(&input).await?;
                    self.spotify.logout().await;
                    *self.premium.lock().await = Err(None);
                    self.warm_signed_in();
                    log::info!("signed in");
                    Resp::LoggedIn(true)
                }
                Req::Logout => {
                    self.forget_session().await;
                    Resp::LoggedIn(false)
                }
                Req::SpotifyAccount => {
                    let username = if self.is_logged_in() {
                        None
                    } else {
                        match self.spotify.restore_if_needed().await {
                            Ok(u) => u,
                            Err(e) => {
                                log::warn!("spotify restore failed at launch (keeping saved session): {e:#}");
                                self.spotify.saved_display_name()
                            }
                        }
                    };
                    Resp::SpotifyAuth { username, challenge: None, message: None }
                }
                Req::SpotifyEmailStart(email) => match self.spotify.start_email_login(&email).await? {
                    crate::spotify::EmailLoginStep::SignedIn(u) => {
                        self.forget_session().await;
                        Resp::SpotifyAuth {
                            username: Some(u),
                            challenge: None,
                            message: Some("Signed in to Spotify".into()),
                        }
                    }
                    crate::spotify::EmailLoginStep::NeedsCode(ch) => Resp::SpotifyAuth {
                        username: None,
                        challenge: Some(ch),
                        message: Some("Check your email for the Spotify verification code".into()),
                    },
                },
                Req::SpotifyEmailVerify { challenge, code } => {
                    let u = self.spotify.finish_email_login(&challenge, &code).await?;
                    self.forget_session().await;
                    Resp::SpotifyAuth {
                        username: Some(u),
                        challenge: None,
                        message: Some("Signed in to Spotify".into()),
                    }
                }
                Req::SpotifyLogin { username, password } => {
                    let u = self.spotify.login_password(&username, &password).await?;
                    self.forget_session().await;
                    Resp::SpotifyAuth {
                        username: Some(u),
                        challenge: None,
                        message: Some("Signed in to Spotify".into()),
                    }
                }
                Req::SpotifyWebLogin(sp_dc) => {
                    let u = self.spotify.login_sp_dc(&sp_dc).await?;
                    self.forget_session().await;
                    Resp::SpotifyAuth {
                        username: Some(u),
                        challenge: None,
                        message: Some("Signed in to Spotify".into()),
                    }
                }
                Req::SpotifyLogout => {
                    self.spotify.logout().await;
                    crate::login::forget(&self.spotify_login_profile());
                    Resp::SpotifyAuth { username: None, challenge: None, message: Some("Signed out of Spotify".into()) }
                }
                Req::SpotifySearch(query) => Resp::SpotifySearch(self.spotify.search(&query).await?),
                Req::SpotifyArtists => Resp::SpotifyArtists(self.spotify.followed_artist_cards().await?),
                Req::SpotifyLibrary => {
                    let account = self.spotify_account_id().context("Not signed in to Spotify")?;
                    let (library, artists) = self.spotify.library().await?;
                    let liked = self.spotify.liked_uris().await;
                    Resp::SpotifyLibrary { account, library, artists, liked }
                }
                Req::SpotifyHome => {
                    let account = self.spotify_account_id().context("Not signed in to Spotify")?;
                    Resp::SpotifyHome { account, page: self.spotify.home_page().await? }
                }
                Req::SpotifyCredits(id) => {
                    let credits = self.spotify.track_credits(&id).await.inspect_err(|e| {
                        log::debug!("Spotify credits for {id}: {e:#}");
                    }).ok();
                    Resp::SpotifyCredits { id, credits }
                }
                Req::YtmCredits(track) => {
                    let id = track.id.clone();
                    let credits = ytm::song_credits(api, &track).await.inspect_err(|e| {
                        log::debug!("YouTube Music credits for {id}: {e:#}");
                    }).ok().flatten();
                    Resp::YtmCredits { id, credits }
                }
                Req::SpotifyExplore => Resp::Explore(self.spotify.explore_page().await?),
            };
            // Home and song searches already exclude videos in the parser.
            // Other lists can contain a mix of songs and official videos.
            match &mut response {
                Resp::Collection { c, .. } if !crate::spotify::is_spotify_id(&c.id) => self.check_collection(c).await,
                Resp::Artist(a) => self.check_tracks(&mut a.top).await,
                Resp::History(tracks) | Resp::Radio { tracks, .. } | Resp::PlayQueue { tracks, .. }
                | Resp::QuickPicksMore { tracks, .. } => self.check_tracks(tracks).await,
                Resp::ServerQueue(q) => {
                    if !self.check_queue(q).await {
                        return Ok(None);
                    }
                }
                _ => {}
            }
            Ok(Some(response))
        }
        .await;
        res.unwrap_or_else(|e| {
            log::warn!("{what} failed: {e:#}");
            (!quiet).then(|| {
                let reason = network_message(&e).map(str::to_owned).unwrap_or_else(|| e.to_string());
                Resp::Error(format!("{what} failed: {reason}"))
            })
        })
    }

    /// Home feed: signed-in feed first, plus curated default YTM catalogs as suggestions.
    async fn home(&self, params: Option<&str>, me: bool) -> anyhow::Result<ytm::HomePage> {
        let api = &*self.api;
        if !me || params.is_some() {
            return ytm::home(api, params, me).await;
        }
        let (personal, anon) = tokio::join!(ytm::home(api, None, true), ytm::home(api, None, false));
        let mut page = personal?;
        let Ok(default_feed) = anon else {
            return Ok(page);
        };
        let card_key = |t: &Target| match t {
            Target::Song(s) => format!("s:{}", s.id),
            Target::Album(id) => format!("al:{id}"),
            Target::Playlist(id) => format!("pl:{id}"),
            Target::Artist(id) => format!("ar:{id}"),
        };
        let mut seen_titles: std::collections::HashSet<String> = page
            .shelves
            .iter()
            .map(|s| s.title.trim().to_ascii_lowercase())
            .collect();
        let mut seen_cards: std::collections::HashSet<String> = page
            .shelves
            .iter()
            .flat_map(|s| match &s.kind {
                ShelfKind::Cards(cards) => cards.iter().map(|c| card_key(&c.target)).collect::<Vec<_>>(),
                ShelfKind::Songs { .. } => Vec::new(),
            })
            .collect();
        let mut added = 0usize;
        for mut s in default_feed.shelves {
            if added >= 8 {
                break;
            }
            let key = s.title.trim().to_ascii_lowercase();
            if key == "listen again" || seen_titles.contains(&key) {
                continue;
            }
            let ShelfKind::Cards(ref cards) = s.kind else {
                continue;
            };
            if cards.is_empty() {
                continue;
            }
            let overlap = cards.iter().filter(|c| seen_cards.contains(&card_key(&c.target))).count();
            if overlap * 2 >= cards.len() {
                continue;
            }
            seen_titles.insert(key);
            for c in cards {
                seen_cards.insert(card_key(&c.target));
            }
            if s.strapline.is_none() {
                s.strapline = Some("SUGGESTED".to_string());
            }
            page.shelves.push(s);
            added += 1;
        }
        Ok(page)
    }

    /// Explore: the charts, and new albums by charting artists or the listener's own.
    async fn explore(&self, preferred_artists: &[String], me: bool) -> anyhow::Result<Resp> {
        let api = &*self.api;
        let (charts, new) = tokio::join!(ytm::charts(api), ytm::new_albums(api, me));
        let charts = charts?;
        Ok(Resp::Explore(Explore {
            new_albums: popular_new_albums(&new.unwrap_or_default(), &charts.artists, preferred_artists),
            charts: charts.playlists,
            top: charts.top,
        }))
    }

    /// Songs, albums, artists and playlists for a search, asked at once. Only the songs
    /// must arrive.
    async fn search(&self, query: String, me: bool) -> anyhow::Result<Resp> {
        let api = &*self.api;
        let (t, al, ar, pl) = tokio::join!(
            ytm::search_songs(api, &query, me),
            ytm::search_cards(api, &query, ytm::Filter::Albums, me),
            ytm::search_cards(api, &query, ytm::Filter::Artists, me),
            ytm::search_cards(api, &query, ytm::Filter::Playlists, me),
        );
        Ok(Resp::Search(SearchResults {
            tracks: t?,
            albums: al.unwrap_or_default(),
            artists: ar.unwrap_or_default(),
            suggested_artists: Vec::new(),
            playlists: pl.unwrap_or_default(),
            query,
        }))
    }

    /// Saved playlists and albums.
    async fn library(&self) -> anyhow::Result<Resp> {
        let api = &*self.api;
        // Liked songs are Liked Music, loaded like any playlist. Each half shows
        // without the other; it only fails when both do.
        let (pls, albums) = tokio::join!(ytm::saved_playlists(api), ytm::saved_albums(api));
        let pls = match (pls, &albums) {
            (Err(e), Err(_)) => return Err(e),
            (pls, _) => pls,
        };
        if let Err(e) = &pls {
            log::warn!("saved playlists didn't load: {e:#}");
        }
        if let Err(e) = &albums {
            log::warn!("saved albums didn't load: {e:#}");
        }
        Ok(Resp::Library(Library {
            playlists_failed: pls.is_err(),
            albums_failed: albums.is_err(),
            playlists: pls.map(|p| p.into_iter().filter(saved_playlist_visible).collect()).unwrap_or_default(),
            albums: albums.unwrap_or_default(),
        }))
    }

    pub(crate) fn prefetch_next(&self, next: Option<&Track>, generation: u64, quality: Quality) {
        let mut slot = self.prefetched.lock_unpoisoned();
        if next.is_some_and(|t| slot.reusable(&t.id, quality)) {
            return;
        }
        slot.reset();
        let Some(track) = next.cloned() else { return };
        slot.listed = Some(track.id.clone());
        let revision = slot.revision;
        let this = self.clone();
        slot.task = Some(self.rt.spawn(async move {
            if let Err(e) = this.prefetch(track, generation, quality, revision).await {
                log::debug!("prefetch skipped: {e:#}");
            }
        }).abort_handle());
    }

    async fn prefetch(&self, track: Track, generation: u64, quality: Quality, revision: u64) -> anyhow::Result<()> {
        let playing = self.current.lock_unpoisoned().as_ref().map(|(_, _, s)| s.clone());
        let Some(playing) = playing else { return Ok(()) };
        // Coalesce quick queue edits. Even metadata lookups wait for the current audio.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        playing.finished().await;
        let wanted = || self.audio.status.wanted_gen.load(Ordering::Relaxed) == generation
            && !self.audio.status.starved() && playing.buffered_to_end();
        if !wanted() {
            return Ok(());
        }
        let song = self.song_version(&track.id, track.music_video.then_some(&track), PREFETCH_SONG_WAIT).await?;
        if track.music_video && song.is_none() {
            return Ok(());
        }
        let meta = song.as_ref().unwrap_or(&track);
        let video_id = &meta.id;
        // Atmos addons can download and decode an entire DASH presentation on lookup.
        if quality.prefers_high() && self.atmos.load(Ordering::Relaxed)
            && !self.hires.read_unpoisoned().is_empty() && crate::downloads::path(video_id).is_none()
        {
            return Ok(());
        }
        while wanted() {
            match self.open_stream_with_source(video_id, true, Some(meta), quality).await {
                Ok((shared, _)) => {
                    if !wanted() {
                        shared.cancel();
                        return Ok(());
                    }
                    self.prefetched.lock_unpoisoned().publish(revision, video_id.clone(), quality, shared.clone());
                    // A skip can already take the stream. Never make it wait on
                    // optional decoder preparation, lyrics or artwork.
                    if shared.head_ready().await && wanted() {
                        let decoder = tokio::task::spawn_blocking(move || stream::preview_decoder(shared)).await?;
                        if let Ok(decoder) = decoder {
                            let mut slot = self.prefetched.lock_unpoisoned();
                            if slot.revision == revision {
                                slot.decoder = Some(Box::new(decoder));
                            }
                        }
                        if wanted() {
                            self.handle_lyrics(meta).await;
                        }
                    }
                    return Ok(());
                }
                Err(e) if crate::proxy::online().await => return Err(e),
                Err(_) if !crate::proxy::wait_online(wanted).await => break,
                Err(_) => {}
            }
        }
        Ok(())
    }

    async fn handle_lyrics(&self, t: &Track) {
        let video_id = t.id.clone();
        let lyrics = if let Some(saved) = crate::downloads::offline_lyrics(&video_id).await {
            saved
        } else {
            let set = self.fetch_lyrics(t).await;
            if let Some(audio) = crate::downloads::path(&video_id) {
                crate::downloads::save_lyrics(audio, &video_id, &set).await;
            }
            set
        };
        let _ = self.tx.send(Resp::Lyrics { video_id, lyrics });
        self.wake();
    }

    async fn fetch_lyrics(&self, t: &Track) -> LyricsSet {
        let video_id = t.id.clone();
        if let Some(cached) = self.lyrics.get_recent(&video_id) {
            return cached;
        }

        let fail_env = std::env::var("YTM_LYRICS_FAIL").ok();
        let blocked = |p: lyrics::Provider| {
            fail_env
                .as_deref()
                .is_some_and(|fail| fail.split(',').any(|k| k.trim() == p.key()))
        };
        let usable = |l: &lyrics::Lyrics| l.lines.iter().any(|x| !x.instrumental && !x.text.trim().is_empty());

        let artist = t.artist_line();
        let mut source: Option<lyrics::Lyrics> = None;
        let mut ytm_id: Option<String> = (!crate::spotify::is_spotify_id(&video_id)).then(|| video_id.clone());

        if crate::spotify::is_spotify_id(&video_id) {
            if !blocked(lyrics::Provider::Spotify) {
                match self.spotify.lyrics(&video_id).await {
                    Ok(Some((lines, lang))) => {
                        source = lyrics::Lyrics::from_raw(lyrics::Provider::Spotify, lines, lang, Vec::new())
                            .filter(usable);
                    }
                    Ok(None) => {}
                    Err(e) => log::debug!("spotify lyrics {video_id}: {e:#}"),
                }
            }
            if source.is_none()
                && let Ok(matched) = self.resolve_spotify_ytm(&video_id, Some(t)).await
            {
                ytm_id = Some(matched.id.clone());
                if !blocked(lyrics::Provider::YouTubeMusic) {
                    match ytm::lyrics(&self.api, &matched.id, self.is_logged_in()).await {
                        Ok(l) => source = l.filter(usable),
                        Err(e) => log::info!("youtube music lyrics {}: {e:#}", matched.id),
                    }
                }
            }
        } else if !blocked(lyrics::Provider::YouTubeMusic) {
            match ytm::lyrics(&self.api, &video_id, self.is_logged_in()).await {
                Ok(l) => source = l.filter(usable),
                Err(e) => log::info!("youtube music lyrics {video_id}: {e:#}"),
            }
        }

        // Official APIs commonly return line-timed lyrics without word timings. When
        // that happens, check the community sources too and prefer a more precise
        // word-synced match, while keeping the official lyrics if precision is equal
        // or worse.
        if source.as_ref().is_none_or(|l| l.sync < lyrics::Sync::Word) {
            let dur = t.duration.or_else(|| {
                self.current
                    .lock_unpoisoned()
                    .as_ref()
                    .filter(|(id, _, _)| id == &video_id)
                    .map(|(_, _, s)| (s.duration_ms / 1000) as u32)
                    .filter(|&d| d > 0)
            });
            if let Some(fb) = self.lyrics.fetch_fallback(ytm_id.as_deref(), &t.title, &artist, dur).await {
                let improves_sync = source.as_ref().is_none_or(|current| fb.sync > current.sync);
                if !blocked(fb.provider) && improves_sync {
                    source = Some(fb);
                }
            }
        }

        let set = LyricsSet { sources: source.into_iter().collect() };
        if !set.sources.is_empty() {
            self.lyrics.insert_recent(video_id, set.clone());
        }
        set
    }

    /// Sign in with the youtube.com cookies the Google sign-in window hands over.
    async fn set_cookie(&self, cookie: &str) -> anyhow::Result<()> {
        let cookie = cookie.trim();
        anyhow::ensure!(!cookie.is_empty(), "no youtube.com cookies found");
        let session = self.api.session_from_cookie(cookie).await.inspect_err(|e| {
            // Names only, never values: enough to see whether SAPISID etc. arrived.
            let names: Vec<&str> = cookie.split(';').filter_map(|kv| kv.trim().split('=').next()).take(40).collect();
            log::warn!("cookie sign-in rejected: {e:#}; cookie names: {names:?}");
        })?;
        self.api.sign_in(session);
        // The sign-in window's copy of the session would go stale as the app takes new
        // cookies, and opening it again would show Google the old ones, which it treats
        // as stolen and signs the session out. Keep only the app's copy.
        let profile = self.login_profile();
        let _ = tokio::task::spawn_blocking(move || crate::login::forget(&profile)).await;
        Ok(())
    }

    async fn start_playback(&self, listed: &str, song_of: Option<&Track>, carried: Option<Track>, track: Option<&Track>, generation: u64, at: std::time::Duration, report: bool) -> anyhow::Result<()> {
        let t0 = std::time::Instant::now();
        // Prefetch, replay and history follow the matched song.
        let was_carried = carried.is_some();
        let song = match carried {
            Some(song) => Some(song),
            None => self.song_version(listed, song_of, PLAY_SONG_WAIT).await?,
        };
        anyhow::ensure!(song_of.is_none() || song.is_some(), "no matching song version is available; music videos aren't supported");
        // What a hi-res source is asked for: the song that will play, or the video itself.
        let meta = song.clone().or_else(|| song_of.cloned()).or_else(|| track.cloned());
        if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation {
            return Ok(());
        }
        let video_id = song.as_ref().map_or(listed, |s| s.id.as_str()).to_owned();
        let quality = *self.streaming_quality.lock_unpoisoned();
        // A reverted song must not replay its buffered hi-res copy: it re-resolves to YouTube.
        let reverted = self.reverted.lock_unpoisoned().contains(&video_id);
        let replay = self.current.lock_unpoisoned().take().filter(|(id, q, s)| !reverted && *id == video_id && *q == quality && s.is_complete()).map(|(_, _, s)| s);
        let (ready, prepared) = {
            let mut slot = self.prefetched.lock_unpoisoned();
            if replay.is_some() {
                // Replaying a completed track leaves the next song's buffer intact.
                (replay, None)
            } else if reverted {
                slot.reset();
                (None, None)
            } else {
                slot.take(&video_id, quality, at.is_zero()).map_or((None, None), |(s, decoder)| (Some(s), decoder))
            }
        };
        let (shared, active_source) = match ready {
            Some(s) => {
                log::debug!("play {video_id} (gen {generation}): using buffered stream");
                (s, None)
            }
            None => {
                if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation {
                    return Ok(());
                }
                match self.open_stream_with_source(&video_id, false, meta.as_ref(), quality).await {
                    Ok((s, src)) => (s, src),
                    Err(e) => return Err(e),
                }
            }
        };
        if let Some(song) = song {
            log::info!("play {listed} as its song {video_id}");
            // Carried over, the UI has it already.
            if !was_carried {
                let _ = self.tx.send(Resp::PlayingAs { generation, listed: listed.to_owned(), song: Some(song) });
                (self.wake)();
            }
        }
        let video_id = video_id.as_str();
        *self.current.lock_unpoisoned() = Some((video_id.to_owned(), quality, shared.clone()));
        log::debug!("play {video_id} (gen {generation}): stream open in {:?}", t0.elapsed());
        if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation {
            shared.cancel();
            return Ok(());
        }

        let audio = self.audio.clone();
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        // Opening the decoder reads the container header, which blocks on the download.
        // Starting mid-song needs the seekable decoder (it waits for every fragment
        // header); from the top, buffer the head before opening a non-seekable decoder.
        let seek = !at.is_zero();
        let shared2 = shared.clone();
        let backend_fail = self.clone();
        let fail_id = video_id.to_owned();
        let report = (report && !crate::spotify::is_spotify_id(video_id) && self.is_logged_in() && reports_plays()).then(|| (self.clone(), video_id.to_owned()));
        tokio::task::spawn_blocking(move || {
            let still_wanted = || audio.status.wanted_gen.load(Ordering::Relaxed) == generation;
            let open = || -> anyhow::Result<crate::audio::TrackDecoder> {
                if let Some(decoder) = prepared {
                    return Ok(*decoder);
                }
                if !seek {
                    shared.wait_for_startup(still_wanted)?;
                }
                let mut d = stream::decoder(shared.clone(), seek)?;
                if seek {
                    rodio::Source::try_seek(&mut d, at).map_err(|e| anyhow::anyhow!("seek: {e}"))?;
                }
                Ok(d)
            };
            let result = open();
            if !still_wanted() {
                shared.cancel();
                return;
            }
            match result {
                Ok(decoder) => {
                    log::debug!("play gen {generation}: decoder ready at {at:?} in {:?}", t0.elapsed());
                    // What a hi-res stream is, as the decoder actually reads it.
                    if let Some(mut info) = shared2.info.clone() {
                        info.sample_rate = Some(rodio::Source::sample_rate(&decoder).get());
                        info.channels = Some(rodio::Source::channels(&decoder).get() as u8);
                        let _ = tx.send(Resp::AudioInfo { generation, info });
                        wake();
                    }
                    audio.send(AudioCmd::Start { generation, decoder, shared: shared2, at });
                    // Skipped past before it started: that one doesn't count.
                    if let Some((this, id)) = report.filter(|_| audio.status.wanted_gen.load(Ordering::Relaxed) == generation) {
                        let rt = this.rt.clone();
                        rt.spawn(async move {
                            // The web player's request needs it (see `Solver::sts`).
                            let sts = this.jsc.sts(&this.http()).await;
                            match ytm::report_play(&this.api, &id, sts.as_ref().ok().copied()).await {
                                Ok(w) => {
                                    log::debug!("reported play of {id}");
                                    unreported(&id, None);
                                    this.report_watchtime(&id, generation, w).await;
                                }
                                Err(e) => match sts {
                                    Err(s) => unreported(&id, Some(e.context(format!("no signature timestamp: {s:#}")))),
                                    Ok(_) => unreported(&id, Some(e)),
                                },
                            }
                        });
                    }
                }
                Err(e) => {
                    let offline = !backend_fail.rt.block_on(crate::proxy::online());
                    if let Some(src) = active_source.filter(|_| !offline) {
                        backend_fail.quarantine_source(&fail_id, src);
                    }
                    // Opening the decoder also waits on the first stream blocks.
                    // A failed download here says nothing about the audio format.
                    let msg = if shared.error().is_some() {
                        "The audio stream was interrupted. Please try again."
                    } else if e.to_string().starts_with("seek:") {
                        "Couldn't resume at this position. Try playing from the start."
                    } else {
                        "Dawn FM couldn't read the audio format."
                    };
                    log::debug!("audio startup failed: {e:#}");
                    let _ = tx.send(Resp::PlayError { generation, msg: msg.into(), offline });
                    wake();
                }
            }
        });
        Ok(())
    }

    /// Report how much of play `generation` is heard, on the web player's schedule
    /// (10, 20 and 30 s in, then every 40 s), with a last report once it ends or is left.
    /// Each covers the stretch played since the one before; time paused doesn't count.
    async fn report_watchtime(&self, id: &str, generation: u64, w: ytm::Watchtime) {
        // Reported as the sign-in and channel that started it, or not at all.
        let epoch = self.api.epoch();
        let status = &self.audio.status;
        let started = std::time::Instant::now();
        let mut flush = w.flush_at.iter().copied();
        let mut due = flush.next().unwrap_or(w.flush_every);
        // The stretch not yet reported, and where the song was at the last check.
        let pos = || status.position().as_secs_f64();
        let (mut from, mut at) = (pos(), pos());
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let gone = status.wanted_gen.load(Ordering::Relaxed) != generation;
            if !gone {
                let now = pos();
                // A seek starts a new stretch.
                if now < at || now > at + 5.0 {
                    from = now;
                }
                at = now;
            }
            let elapsed = started.elapsed().as_secs();
            if !gone && elapsed < due {
                continue;
            }
            if self.api.epoch() != epoch {
                log::debug!("stopped reporting listening time of {id}: the account or channel changed");
                return;
            }
            if at > from || gone {
                if let Err(e) = ytm::report_watchtime(&self.api, &w, from, at, started.elapsed().as_secs_f64(), gone).await {
                    log::warn!("couldn't report listening time of {id}: {e:#}");
                }
                from = at;
            }
            if gone {
                log::debug!("reported listening time of {id}");
                return;
            }
            due = flush.next().unwrap_or(due + w.flush_every);
        }
    }

    /// The matching song version of the music video `listed`, when `song_of` asks for one:
    /// from this session's lookups, YouTube's own pair (Premium), or a sure search match.
    /// Keep timeouts and lookup failures distinct from a completed search with no match.
    async fn song_version(&self, listed: &str, song_of: Option<&Track>, wait: std::time::Duration) -> anyhow::Result<Option<Track>> {
        if crate::spotify::is_spotify_id(listed) {
            return Ok(None);
        }
        let Some(video) = song_of.filter(|t| t.id == listed && t.music_video) else {
            return Ok(None);
        };
        if let Some(song) = self.known_song(video) {
            return Ok(Some(song));
        }
        // A playback timeout leaves the lookup running for a retry. List
        // checks call match_video directly, so cancelling one stops its I/O.
        let (this, video) = (self.clone(), video.clone());
        let lookup = tokio::spawn(async move { this.match_video(&video).await });
        Self::await_song(listed, wait, lookup).await
    }

    async fn match_video(&self, video: &Track) -> anyhow::Result<Option<Track>> {
        let epoch = self.api.epoch();
        // Premium gets YouTube's own pair; a search needs the video's length to be sure.
        // The check counts toward the wait (the first one after launch asks YouTube): not
        // back in time, this lookup searches. It finishes anyway, for the next song.
        let premium = match self.api.account() {
            Some(session) => {
                let this = self.clone();
                let check = tokio::spawn(async move { this.is_premium(&session).await });
                tokio::time::timeout(std::time::Duration::from_secs(2), check).await.is_ok_and(|p| p.unwrap_or(false))
            }
            None => false,
        };
        if !premium && (video.duration.is_none() || video.artists.is_empty()) {
            return Ok(None);
        }
        let cell = {
            let mut songs = self.songs.lock_unpoisoned();
            let key = (video.id.clone(), epoch, premium);
            match songs.get(&key) {
                Some(cell) => cell.clone(),
                None => {
                    if songs.len() >= 1000 {
                        // Evict in small batches so browsing a long playlist doesn't
                        // lose all the matches still needed for playback at once.
                        let mut remove = 100;
                        songs.retain(|_, c| {
                            if remove > 0 && (c.initialized() || Arc::strong_count(c) == 1) {
                                remove -= 1;
                                false
                            } else {
                                true
                            }
                        });
                    }
                    songs.entry(key).or_default().clone()
                }
            }
        };
        cell.get_or_try_init(|| async {
            let found = self.look_up_song(video, premium).await?;
            log::debug!("song version of {}: {}", video.id, found.as_ref().map_or("none found", |t| &t.id));
            anyhow::Ok(found)
        }).await.cloned()
    }

    async fn await_song(
        listed: &str,
        wait: std::time::Duration,
        lookup: tokio::task::JoinHandle<anyhow::Result<Option<Track>>>,
    ) -> anyhow::Result<Option<Track>> {
        match tokio::time::timeout(wait, lookup).await {
            Ok(Ok(Ok(found))) => Ok(found),
            Ok(Ok(Err(e))) => {
                log::debug!("song version of {listed}: {e:#}");
                anyhow::bail!("couldn't look up the song version. Please try again")
            }
            Ok(Err(e)) => {
                log::debug!("song version of {listed}: lookup stopped: {e}");
                anyhow::bail!("song lookup stopped. Please try again")
            }
            Err(_) => {
                log::debug!("song version of {listed}: not found in {wait:?}");
                anyhow::bail!("song lookup timed out. Please try again")
            }
        }
    }

    async fn look_up_song(&self, video: &Track, premium: bool) -> anyhow::Result<Option<Track>> {
        if premium {
            match ytm::paired_song(&self.api, &video.id).await {
                Ok(Some(found)) => return Ok(Some(found)),
                Ok(None) => {}
                Err(e) => log::debug!("song pair of {}: {e:#}; searching instead", video.id),
            }
        }
        ytm::searched_song(&self.api, video).await
    }

    async fn open_stream_with_source(&self, video_id: &str, prefetch: bool, track: Option<&Track>, quality: Quality) -> anyhow::Result<(Arc<Shared>, Option<Source>)> {
        let id = video_id.to_owned();
        if let Some(shared) = tokio::task::spawn_blocking(move || crate::downloads::open(&id)).await? {
            return Ok((shared, None));
        }
        let mode = if prefetch { ResolveMode::Prefetch } else { ResolveMode::Playback };
        let (source, s) = self.resolve(video_id, mode, track, quality).await?;
        // Atmos arrives already decoded: a complete buffer, no download to run.
        if let Some(data) = s.data {
            return Ok((Shared::from_bytes_with_format(data, s.duration_ms, s.loudness_db, s.format, s.info), Some(source)));
        }
        let refresh = self.refresher(source, video_id, &s, track.cloned());
        let shared = Shared::new(s.size, s.duration_ms, s.loudness_db, s.format.clone(), s.info, prefetch);
        let stream_http = if s.ranging == stream::Ranging::Query { self.youtube_http() } else { self.http() };
        let (this, id2, shared2) = (self.clone(), video_id.to_owned(), shared.clone());
        self.rt.spawn(async move {
            stream::download(
                stream_http,
                s.url,
                s.user_agent,
                shared2.clone(),
                Some(refresh),
                s.ranging,
            )
            .await;
            // A lost connection says nothing about the source.
            if let Some(err) = shared2.error()
                && crate::proxy::online().await
            {
                log::warn!("{id2}: {source:?} stopped serving ({err}); quarantining source for this track");
                this.quarantine_source(&id2, source);
            }
        });
        Ok((shared, Some(source)))
    }

    /// Resolves a fresh URL from the same source and format, for a download that got a 403
    /// or connection failure.
    fn refresher(&self, source: Source, video_id: &str, stream: &ResolvedStream, track: Option<Track>) -> stream::Refresh {
        let (format, itag, size) = (stream.format.clone(), stream.itag, stream.size);
        let (this, id) = (self.clone(), video_id.to_owned());
        Arc::new(move || {
            let (this, id, track) = (this.clone(), id.clone(), track.clone());
            let format = format.clone();
            Box::pin(async move {
                crate::proxy::rebuild_http();
                // Without a connection every source fails; don't quarantine them for it.
                anyhow::ensure!(crate::proxy::online().await, "no connection");
                let s = match this.resolve_from(source, &id, itag.as_slice(), track.as_ref()).await {
                    Ok(s) => s,
                    Err(e) if matches!(source, Source::VisionOs | Source::AndroidVr) => {
                        this.quarantine_source(&id, source);
                        let itags = itag.as_slice();
                        let alt = if source == Source::VisionOs { Source::AndroidVr } else { Source::VisionOs };
                        if let Ok(s) = this.resolve_from(alt, &id, itags, track.as_ref()).await {
                            s
                        } else if let Some(_) = this.api.account() {
                            log::info!("{id}: {source:?} refresh failed ({e:#}); falling back to signed-in player");
                            if !this.jsc.ready()
                                && let Err(warm_err) = this.jsc.warm(&this.http()).await
                            {
                                log::warn!("solver warm-up failed: {warm_err:#}");
                            }
                            match this.resolve_from(Source::WebMusic, &id, itags, track.as_ref()).await {
                                Ok(s) => s,
                                Err(web_err) => {
                                    log::warn!("web music refresh failed for {id} ({web_err:#}); using yt-dlp");
                                    this.resolve_from(Source::YtDlp, &id, itags, track.as_ref()).await?
                                }
                            }
                        } else {
                            log::info!("{id}: {source:?} refresh failed ({e:#}); trying yt-dlp");
                            this.resolve_from(Source::YtDlp, &id, itags, track.as_ref()).await?
                        }
                    }
                    Err(e) => {
                        this.quarantine_source(&id, source);
                        return Err(e);
                    }
                };
                // The buffer is laid out for the format it started with.
                if s.format != format || s.size != size {
                    this.quarantine_source(&id, source);
                    anyhow::bail!("the stream changed format or length");
                }
                Ok(s.url)
            })
        })
    }

    pub(crate) fn refresh_download_plays(&self, songs: &[Track], spotify: bool) {
        let (ids, albums) = crate::downloads::pending_plays(songs, spotify);
        if ids.is_empty() && albums.is_empty() {
            return;
        }
        let this = self.clone();
        self.spawn(async move {
            let mut tracks = Vec::new();
            if !ids.is_empty() && let Ok(batch) = this.spotify.hydrate_tracks_with_plays(&ids).await {
                tracks.extend(batch);
            }
            for id in albums {
                if let Ok(album) = ytm::album(&this.api, &id).await {
                    tracks.extend(album.tracks);
                }
            }
            if !tracks.is_empty() {
                match tokio::task::spawn_blocking(move || crate::downloads::save_plays(tracks)).await {
                    Ok(Ok(())) => (this.wake)(),
                    _ => log::warn!("Could not save download play counts"),
                }
            }
        });
    }

    /// Download a tagged AAC file at the selected quality.
    async fn download(&self, t: &Track, for_video: Option<String>, job: &crate::downloads::DownloadJob) -> anyhow::Result<PathBuf> {
        let quality = *self.download_quality.lock_unpoisoned();
        let (source, s) = self.resolve(&t.id, ResolveMode::Download, Some(t), quality).await?;
        let refresh = self.refresher(source, &t.id, &s, Some(t.clone()));
        log::info!("download {}: {} bytes from {source:?}", t.id, s.size);
        let shared = Shared::new(s.size, s.duration_ms, s.loudness_db, s.format.clone(), s.info, false);
        job.set_stream(shared.clone());
        let stream_http = if s.ranging == stream::Ranging::Query { self.youtube_http() } else { self.http() };
        let mut track = t.clone();
        crate::downloads::fill_duration(&mut track, shared.duration_ms);
        // Lyrics are optional: fetch alongside the audio and bound the wait for slow providers.
        let (_, lyrics) = tokio::join!(
            stream::download(stream_http, s.url, s.user_agent, shared.clone(), Some(refresh), s.ranging),
            tokio::time::timeout(std::time::Duration::from_secs(12), self.fetch_lyrics(&track)),
        );
        if let Some(e) = shared.error() {
            anyhow::bail!("{e}");
        }
        let audio = shared.bytes().ok_or_else(|| anyhow::anyhow!("the download stopped early"))?;
        let cover = match model::pick(&t.thumbs, 120).map(|u| sized(u, 1200)) {
            Some(url) => async { self.http().get(url).send().await?.error_for_status()?.bytes().await }.await.ok().map(|b| b.to_vec()),
            None => None,
        };
        if job.is_cancelled() {
            anyhow::bail!("download cancelled");
        }
        let (duration_ms, loudness) = (shared.duration_ms, shared.loudness_db);
        let path = tokio::task::spawn_blocking(move || crate::downloads::save(&track, &audio, duration_ms, loudness, cover, for_video)).await??;
        if let Ok(set) = lyrics {
            crate::downloads::save_lyrics(path.clone(), &t.id, &set).await;
        }
        Ok(path)
    }

    /// Downloads stay AAC for tagging. Auto and High can use the higher quality
    /// sources, while Low and Normal select from the standard streaming formats.
    async fn resolve(&self, video_id: &str, mode: ResolveMode, track: Option<&Track>, quality: Quality) -> anyhow::Result<(Source, ResolvedStream)> {
        let download = mode == ResolveMode::Download;
        let raw_id = video_id;
        // The listener's addons answer for the songs they have; when they miss or failed, YouTube plays.
        let reverted = self.reverted.lock_unpoisoned().contains(raw_id) || self.is_source_quarantined(raw_id, Source::HiRes);
        let high = quality.prefers_high();
        let hires = if !download && high && !reverted { self.hires.read_unpoisoned().clone() } else { Vec::new() };
        if let Some(track) = track
            && !hires.is_empty()
        {
            let started = std::time::Instant::now();
            match tokio::time::timeout(HIRES_WAIT, self.from_hires(&hires, track, mode == ResolveMode::Prefetch)).await {
                Ok(Some(s)) => {
                    if let Some(info) = s.info.as_ref() {
                        log::info!("{raw_id}: {} audio from {}", info.badge(), info.source);
                    }
                    return Ok((Source::HiRes, s));
                }
                Ok(None) => log::info!("{raw_id}: no hi-res source has a copy ({:.1}s)", started.elapsed().as_secs_f32()),
                Err(_) => log::info!("{raw_id}: the hi-res sources gave no answer in {HIRES_WAIT:?}"),
            }
        }
        let mapped = if crate::spotify::is_spotify_id(raw_id) {
            Some(self.resolve_spotify_ytm(raw_id, track).await?)
        } else {
            None
        };
        let video_id = mapped.as_ref().map_or(raw_id, |t| t.id.as_str());
        let is_q = |src| self.is_source_quarantined(raw_id, src) || (video_id != raw_id && self.is_source_quarantined(video_id, src));
        // If every YouTube source was quarantined (e.g. after a transient full outage), lift the quarantine.
        if is_q(Source::VisionOs)
            && is_q(Source::AndroidVr)
            && (self.api.account().is_none() || is_q(Source::WebMusic))
            && is_q(Source::YtDlp)
        {
            let mut q = self.failed_sources.lock_unpoisoned();
            q.clear(raw_id);
            if video_id != raw_id {
                q.clear(video_id);
            }
        }
        if !download
            && let Some((cached_src, cached_stream)) = self.resolved_cache.lock_unpoisoned().get(video_id, quality, std::time::Instant::now(), innertube::now_unix_secs())
            && !is_q(cached_src)
        {
            log::debug!("{video_id}: reusing verified {cached_src:?} stream from short-lived cache");
            return Ok((cached_src, cached_stream));
        }
        if high && (download || quality == Quality::High)
            && !self.jsc.ready()
            && let Some(session) = self.api.account()
            && self.is_premium(&session).await
            && let Err(e) = self.jsc.warm(&self.http()).await
        {
            log::warn!("solver warm-up failed: {e:#}");
        }
        // High quality needs the signed-in player's solver. Until it's prepared (a new
        // install, a new player version: ~5 s or more), play standard quality at once.
        // Without Premium it's never prepared, and standard quality is all there is.
        let solver_ready = self.jsc.ready();
        if high && !solver_ready && self.api.account().is_some() && !self.known_not_premium() {
            log::info!("{video_id}: solver not ready yet, standard quality for now");
            self.warm_signed_in();
        }
        if high
            && solver_ready
            && !is_q(Source::WebMusic)
            && let Some(session) = self.api.account()
            && self.is_premium(&session).await
        {
            if download || is_q(Source::VisionOs) {
                match self.resolve_verified(Source::WebMusic, video_id, quality.aac_itags()).await {
                    Ok(s) => return Ok(self.remember_verified(video_id, quality, download, Source::WebMusic, s)),
                    // Not fatal: the usual 128 kbps stream still plays.
                    Err(e) => log::warn!("high quality stream failed for {video_id} ({e:#}); using standard quality"),
                }
            } else {
                let primary = self.resolve_verified(Source::WebMusic, video_id, quality.aac_itags());
                match hedge_resolve(DEFAULT_HEDGE_DELAY, primary, || {
                    log::info!("{video_id}: WebMusic slow (>{}ms); racing visionOS alongside", DEFAULT_HEDGE_DELAY.as_millis());
                    self.resolve_verified(Source::VisionOs, video_id, quality.public_itags(false))
                })
                .await
                {
                    Ok((true, s)) => return Ok(self.remember_verified(video_id, quality, download, Source::WebMusic, s)),
                    Ok((false, s)) => return Ok(self.remember_verified(video_id, quality, download, Source::VisionOs, s)),
                    Err(e) => log::warn!("high quality stream failed for {video_id} ({e:#}); using standard quality"),
                }
            }
        }
        let mut raced_vr = false;
        let vision_res = if is_q(Source::VisionOs) {
            Err(anyhow::anyhow!("visionOS quarantined for {video_id}"))
        } else if is_q(Source::AndroidVr) {
            self.resolve_verified(Source::VisionOs, video_id, quality.public_itags(download)).await.map(|s| (true, s))
        } else {
            let primary = self.resolve_verified(Source::VisionOs, video_id, quality.public_itags(download));
            let delay = if download { DEFAULT_HEDGE_DELAY } else { PLAYBACK_HEDGE_DELAY };
            hedge_resolve(delay, primary, || {
                raced_vr = true;
                log::debug!("{video_id}: visionOS slow (>{}ms); racing ANDROID_VR alongside", delay.as_millis());
                self.resolve_verified(Source::AndroidVr, video_id, quality.public_itags(download))
            })
            .await
        };
        match vision_res {
            Ok((true, s)) => Ok(self.remember_verified(video_id, quality, download, Source::VisionOs, s)),
            Ok((false, s)) => Ok(self.remember_verified(video_id, quality, download, Source::AndroidVr, s)),
            // Age-restricted, Premium-only, or refused: try ANDROID_VR (if not quarantined/raced), WebMusic, then yt-dlp.
            Err(e) => {
                if is_transport_error(&e) {
                    crate::proxy::rebuild_http();
                }
                if !raced_vr && !needs_account(&e) && !is_q(Source::AndroidVr) {
                    log::info!("{video_id}: trying ANDROID_VR ({e:#})");
                    match self.resolve_verified(Source::AndroidVr, video_id, quality.public_itags(download)).await {
                        Ok(s) => return Ok(self.remember_verified(video_id, quality, download, Source::AndroidVr, s)),
                        Err(vr_err) => log::info!("{video_id}: ANDROID_VR failed ({vr_err:#})"),
                    }
                }
                if let Some(session) = self.api.account() && !is_q(Source::WebMusic) {
                    log::info!("{video_id}: trying signed-in player");
                    if !self.jsc.ready()
                        && let Err(warm_err) = self.jsc.warm(&self.http()).await
                    {
                        log::warn!("solver warm-up failed: {warm_err:#}");
                    }
                    let itags = if self.is_premium(&session).await {
                        quality.aac_itags()
                    } else {
                        quality.public_itags(download)
                    };
                    match self.resolve_verified(Source::WebMusic, video_id, itags).await {
                        Ok(s) => return Ok(self.remember_verified(video_id, quality, download, Source::WebMusic, s)),
                        Err(web_err) => log::warn!("web music player failed ({web_err:#}); using yt-dlp"),
                    }
                } else if needs_account(&e) && self.api.account().is_none() {
                    anyhow::bail!("sign in to play this song");
                } else {
                    log::info!("{video_id}: trying yt-dlp fallback");
                }
                Ok((Source::YtDlp, self.resolve_from(Source::YtDlp, video_id, quality.aac_itags(), None).await?))
            }
        }
    }

    /// The format IDs are in preference order. Refreshes pass only the original ID.
    /// The hi-res source re-resolves by searching for `track` again.
    async fn resolve_from(&self, source: Source, video_id: &str, itags: &[u64], track: Option<&Track>) -> anyhow::Result<ResolvedStream> {
        let mapped = if crate::spotify::is_spotify_id(video_id) {
            Some(self.resolve_spotify_ytm(video_id, track).await?)
        } else {
            None
        };
        let video_id = mapped.as_ref().map_or(video_id, |t| t.id.as_str());
        let plain = |s: innertube::Stream, ua: &str| ResolvedStream {
            itag: Some(s.itag),
            url: s.url,
            size: s.size,
            duration_ms: s.duration_ms,
            user_agent: ua.to_owned(),
            loudness_db: s.loudness_db,
            format: stream::Format::from_opus(s.opus),
            info: None,
            ranging: stream::Ranging::Query,
            data: None,
        };
        Ok(match source {
            Source::VisionOs => plain(self.innertube_stream(false, video_id, itags).await?, innertube::UA),
            Source::AndroidVr => plain(self.innertube_stream(true, video_id, itags).await?, innertube::ANDROID_VR_UA),
            Source::WebMusic => {
                let session = self.api.account().ok_or_else(|| anyhow::anyhow!("signed out"))?;
                let vd = self.api.visitor_data(false).await.ok();
                plain(session.audio_stream_with_visitor(&self.youtube_http(), &self.jsc, video_id, itags, vd.as_deref()).await?, webmusic::UA)
            }
            Source::YtDlp => {
                let session = self.api.account();
                let cookie = session.as_ref().map_or("", |s| s.cookie.as_str());
                let s = ytdlp::resolve(&self.youtube_http(), &self.data_dir, cookie, video_id, itags).await?;
                // Cookies Google replaced while yt-dlp used the session.
                if let Some(session) = session {
                    self.api.keep(&session, s.replaced.iter().map(String::as_str));
                }
                // yt-dlp's JSON doesn't carry YouTube's loudness figure.
                ResolvedStream { itag: s.itag, url: s.url, size: s.size, duration_ms: s.duration_ms, user_agent: s.user_agent, loudness_db: None, format: stream::Format::Aac, info: None, ranging: stream::Ranging::Query, data: None }
            }
            Source::HiRes => {
                let track = track.ok_or_else(|| anyhow::anyhow!("no song to look up"))?;
                let sources = self.hires.read_unpoisoned().clone();
                anyhow::ensure!(!sources.is_empty(), "no hi-res source is set");
                self.from_hires(&sources, track, false).await.ok_or_else(|| anyhow::anyhow!("no hi-res source has a copy"))?
            }
        })
    }

    /// The first of the listener's addons that holds `track`. Every source is asked at
    /// once, so the fastest copy wins and a slow one doesn't hold the others up. `None`:
    /// none of them has it, which is a miss rather than a fault.
    async fn from_hires(&self, sources: &[Arc<hires::Client>], track: &Track, prefetch: bool) -> Option<ResolvedStream> {
        let atmos = self.atmos.load(Ordering::Relaxed);
        let mut tasks = tokio::task::JoinSet::new();
        for client in sources {
            let (http, track, client) = (self.http(), track.clone(), client.clone());
            tasks.spawn(async move {
                let found = client.find(&http, &track, atmos, prefetch).await;
                (client, found)
            });
        }
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((_, Ok(Some(found)))) => {
                    return Some(ResolvedStream {
                        itag: None,
                        url: found.url,
                        size: found.size,
                        duration_ms: found.duration_ms,
                        user_agent: hires::USER_AGENT.to_owned(),
                        loudness_db: None,
                        format: found.format,
                        info: Some(found.info),
                        ranging: stream::Ranging::Header,
                        data: found.data,
                    });
                }
                Ok((client, Ok(None))) => log::info!("hi-res {}: no copy of \"{}\"", client.host(), track.title),
                Ok((client, Err(e))) => log::info!("hi-res {}: {e:#}", client.host()),
                Err(e) => log::info!("hi-res: a lookup stopped: {e}"),
            }
        }
        None
    }

    /// Get the signed-in playback path ready in the background, so the first Premium-only
    /// or age-restricted song doesn't wait for the Premium check or the solver setup that
    /// each new YouTube player version needs (~5 s, every few days).
    pub fn warm_signed_in(&self) {
        let this = self.clone();
        self.rt.spawn(async move {
            let Some(session) = this.api.account() else { return };
            if this.is_premium(&session).await
                && let Err(e) = this.jsc.warm(&this.http()).await
            {
                log::warn!("solver warm-up failed: {e:#}");
            }
        });
    }

    /// The Premium check has answered, and the account doesn't have it. Doesn't ask or
    /// wait: while a check is running, it's not known yet.
    fn known_not_premium(&self) -> bool {
        self.premium.try_lock().is_ok_and(|p| matches!(*p, Ok(false)))
    }

    /// Premium accounts can stream signed-in web player URLs without a PO token.
    async fn is_premium(&self, session: &webmusic::Session) -> bool {
        const PREMIUM_RETRY: std::time::Duration = std::time::Duration::from_secs(300);
        let mut premium = self.premium.lock().await;
        match *premium {
            Ok(p) => return p,
            Err(Some(at)) if at.elapsed() < PREMIUM_RETRY => return false,
            Err(_) => {}
        }
        match session.is_premium(&self.http()).await {
            Ok(p) => {
                log::info!("account has Premium: {p}");
                *premium = Ok(p);
                p
            }
            Err(e) => {
                log::warn!("Premium check failed: {e:#}");
                *premium = Err(Some(std::time::Instant::now()));
                false
            }
        }
    }

    async fn innertube_stream(&self, android_vr: bool, video_id: &str, itags: &[u64]) -> anyhow::Result<innertube::Stream> {
        let call = |http: reqwest::Client, vd: String| async move {
            if android_vr {
                innertube::android_vr_stream_with_itags(&http, video_id, &vd, itags).await
            } else {
                innertube::audio_stream_with_itags(&http, video_id, &vd, itags).await
            }
        };
        let label = if android_vr { "ANDROID_VR" } else { "visionOS" };
        let vd = self.api.visitor_data(false).await?;
        match call(self.youtube_http(), vd.clone()).await {
            Ok(s) => Ok(s),
            Err(e) if needs_account(&e) && self.api.account().is_some() => Err(e),
            Err(e) if is_transport_error(&e) => {
                if is_connect_error(&e) {
                    crate::proxy::on_ipv4_connect_failed(if android_vr { "youtubei.googleapis.com" } else { "www.youtube.com" });
                }
                // Rebuild the HTTP client on timeout/connect errors instead of repeating a stale pool round trip.
                log::info!("{label} player: {e:#}; rebuilding HTTP client and retrying");
                crate::proxy::rebuild_http();
                call(self.youtube_http(), vd).await
            }
            Err(e) => {
                // A stale/flagged visitor ID is the usual cause; retry once with a fresh one.
                log::info!("{label} player: {e:#}; retrying with new visitor data");
                let vd = self.api.visitor_data(true).await?;
                call(self.youtube_http(), vd).await
            }
        }
    }

    /// Webview profile used by the sign-in window.
    pub fn login_profile(&self) -> PathBuf {
        self.data_dir.join("webview")
    }

    /// Webview profile used by the Spotify account sign-in window.
    pub fn spotify_login_profile(&self) -> PathBuf {
        self.data_dir.join("webview-spotify")
    }

    /// Report an error from outside the request flow (e.g. the sign-in window).
    pub fn report_error(&self, msg: String) {
        let _ = self.tx.send(Resp::Error(msg));
        self.wake();
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    pub fn set_streaming_quality(&self, quality: Quality) {
        *self.streaming_quality.lock_unpoisoned() = quality;
    }

    pub fn set_download_quality(&self, quality: Quality) {
        *self.download_quality.lock_unpoisoned() = quality;
    }

    /// Prefer a Dolby Atmos rendition from the hi-res sources when they offer one.
    pub fn set_prefer_atmos(&self, on: bool) {
        self.atmos.store(on, Ordering::Relaxed);
    }

    /// Send a song back to YouTube audio: later plays of it skip the hi-res sources.
    pub fn revert_quality(&self, video_id: &str) {
        self.reverted.lock_unpoisoned().insert(video_id.to_owned());
    }

    /// Allow hi-res sources again for a song that was sent back to YouTube audio.
    pub fn upgrade_quality(&self, video_id: &str) {
        self.reverted.lock_unpoisoned().remove(video_id);
        self.failed_sources.lock_unpoisoned().clear(video_id);
    }

    fn remember_verified(&self, video_id: &str, quality: Quality, download: bool, source: Source, stream: ResolvedStream) -> (Source, ResolvedStream) {
        if !download {
            self.resolved_cache.lock_unpoisoned().insert(video_id, quality, source, stream.clone(), std::time::Instant::now());
        }
        (source, stream)
    }

    async fn resolve_verified(&self, source: Source, video_id: &str, itags: &[u64]) -> anyhow::Result<ResolvedStream> {
        let s = self.resolve_from(source, video_id, itags, None).await?;
        match probe_youtube_stream(&self.youtube_http(), &s.url, s.size, &s.user_agent).await {
            ProbeVerdict::Ok => Ok(s),
            ProbeVerdict::Refused => {
                if let Some(trial_key) = crate::proxy::begin_ipv4_trial() {
                    let retry = self.resolve_from(source, video_id, itags, None).await;
                    if let Ok(s2) = retry
                        && probe_youtube_stream(&self.youtube_http(), &s2.url, s2.size, &s2.user_agent).await == ProbeVerdict::Ok
                    {
                        crate::proxy::end_ipv4_trial(&trial_key, true);
                        return Ok(s2);
                    }
                    crate::proxy::end_ipv4_trial(&trial_key, false);
                }
                anyhow::bail!("{source:?} stream refused during 1 MiB health probe")
            }
            ProbeVerdict::Unreachable => anyhow::bail!("{source:?} stream stalled during health probe"),
        }
    }

    fn quarantine_source(&self, video_id: &str, source: Source) {
        self.failed_sources.lock_unpoisoned().quarantine(video_id, source, std::time::Instant::now());
        self.resolved_cache.lock_unpoisoned().invalidate(video_id);
    }

    fn is_source_quarantined(&self, video_id: &str, source: Source) -> bool {
        self.failed_sources.lock_unpoisoned().is_excluded(video_id, source, std::time::Instant::now())
    }

    /// Point the hi-res sources at the links in `links`, one per line (empty: none). The
    /// links themselves aren't logged: they can carry a token.
    pub fn set_hires_source(&self, links: &str) {
        let mut clients: Vec<Arc<hires::Client>> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut rejected = 0;
        for line in links.lines() {
            let line = line.trim();
            if line.is_empty() || !seen.insert(line.to_owned()) {
                continue;
            }
            match hires::Client::new(line) {
                Some(client) => clients.push(Arc::new(client)),
                None => rejected += 1,
            }
        }
        let hosts: Vec<String> = clients.iter().map(|c| c.host()).collect();
        match clients.len() {
            0 if rejected == 0 => log::info!("hi-res sources: none"),
            0 => log::warn!("hi-res sources: none usable ({rejected} not an http(s) link)"),
            1 => log::info!("hi-res source set: {}", hosts[0]),
            n => log::info!("{n} hi-res sources set: {}", hosts.join(", ")),
        }
        if rejected > 0 && !clients.is_empty() {
            log::warn!("hi-res sources: {rejected} entry(s) aren't http(s) links and were skipped");
        }
        *self.hires.write_unpoisoned() = clients;
    }

    /// Like or unlike a selection, one at a time, then check Liked Music and try again
    /// what didn't take. Unlikes still listed after that count as refused; likes aren't
    /// counted so (songs that can't be played are liked but not listed).
    async fn like_many(&self, ids: Vec<String>, like: bool) -> anyhow::Result<Resp> {
        let total = ids.len();
        let (done, failed) = like_many(&self.api, ids, like, |taken, n| {
            let _ = self.tx.send(Resp::LikeProgress { taken: taken.into_iter().map(str::to_owned).collect(), done: n, total, like });
            self.wake();
        })
        .await;
        // Even when all were refused: the app stops waiting on them and shows them as they are.
        Ok(Resp::LikedMany { video_ids: done, failed, like })
    }

    async fn stream_spotify_playlist(&self, id: String, load: u64) -> anyhow::Result<Resp> {
        let (c, mut more) = self.spotify.playlist_page(&id, 0, 100).await?;
        let mut offset = c.tracks.len();
        let mut resp = Resp::Collection { load, c, more };
        while more {
            let _ = self.tx.send(resp);
            self.wake();
            let (tracks, set_ids, next_more) = self.spotify.playlist_more(&id, offset, 100).await?;
            let count = tracks.len();
            offset += count;
            more = next_more && count > 0;
            resp = Resp::CollectionMore {
                id: id.clone(),
                load,
                tracks,
                set_ids,
                more,
            };
        }
        Ok(resp)
    }

    async fn resolve_spotify_ytm(&self, sp_id: &str, track: Option<&Track>) -> anyhow::Result<Track> {
        let cell = {
            let mut map = self.spotify_matches.lock().await;
            if map.len() >= 1000 {
                map.retain(|_, c| !c.initialized());
            }
            map.entry(sp_id.to_string()).or_default().clone()
        };
        let sp_track_opt = track.cloned();
        let this = self.clone();
        let id_owned = sp_id.to_string();
        let found = cell
            .get_or_try_init(|| async move {
                let sp_track = match sp_track_opt {
                    Some(t) => t,
                    None => this
                        .spotify
                        .hydrate_tracks(&[id_owned.clone()])
                        .await?
                        .into_iter()
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("Spotify track metadata unavailable"))?,
                };
                crate::transfer::match_track_to_ytm(
                    &this.api,
                    &sp_track.title,
                    &sp_track.artists,
                    sp_track.duration,
                )
                .await
            })
            .await?;
        found
            .clone()
            .ok_or_else(|| anyhow::anyhow!("No playable stream match found for Spotify track"))
    }

    pub fn is_logged_in(&self) -> bool {
        self.api.account().is_some()
    }

    pub(crate) fn ytm_home_id(&self) -> String {
        self.api.account().map_or_else(|| "guest".into(), |session| session.home_cache_id())
    }

    pub fn saved_spotify_user(&self) -> Option<String> {
        self.spotify.saved_display_name()
    }

    pub(crate) fn spotify_account_id(&self) -> Option<String> {
        self.spotify.auth.saved_username()
    }
}

/// Test instances (`YTM_BACKGROUND`) keep plays out of the account's history unless
/// `YTM_REPORT_PLAYS` is set.
fn reports_plays() -> bool {
    std::env::var_os("YTM_BACKGROUND").is_none() || std::env::var_os("YTM_REPORT_PLAYS").is_some()
}

/// Log a play that couldn't be reported (`Some`), or that one was (`None`). A failure
/// that goes on (every song refused the same way) is a warning the first time only, until
/// a play is reported again.
fn unreported(id: &str, e: Option<anyhow::Error>) {
    static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(e) = e else { return last.clear() };
    let msg = format!("{e:#}");
    if *last == msg {
        log::debug!("couldn't report play of {id}: {msg}");
    } else {
        log::warn!("couldn't report play of {id}: {msg}");
        *last = msg;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    VisionOs,
    AndroidVr,
    WebMusic,
    YtDlp,
    /// The listener's own addon server (see `hires`).
    HiRes,
}

const FAILED_SOURCE_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);

#[derive(Default)]
struct FailedSources {
    entries: std::collections::HashMap<String, (std::time::Instant, std::collections::HashSet<Source>)>,
}

impl FailedSources {
    fn prune(&mut self, now: std::time::Instant) {
        self.entries.retain(|_, (until, _)| now < *until);
    }

    fn quarantine(&mut self, video_id: &str, source: Source, now: std::time::Instant) {
        self.prune(now);
        if self.entries.len() >= 64 && !self.entries.contains_key(video_id) {
            self.entries.clear();
        }
        let entry = self.entries.entry(video_id.to_owned()).or_insert_with(|| (now + FAILED_SOURCE_TTL, Default::default()));
        entry.0 = now + FAILED_SOURCE_TTL;
        entry.1.insert(source);
    }

    fn is_excluded(&mut self, video_id: &str, source: Source, now: std::time::Instant) -> bool {
        let Some((until, set)) = self.entries.get(video_id) else {
            return false;
        };
        if now >= *until {
            self.entries.remove(video_id);
            return false;
        }
        set.contains(&source)
    }

    fn clear(&mut self, video_id: &str) {
        self.entries.remove(video_id);
    }

    fn clear_all(&mut self) {
        self.entries.clear();
    }
}

const RESOLVED_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(20 * 60);
const MAX_RESOLVED_CACHE: usize = 32;

#[derive(Default)]
struct ResolvedUrlCache {
    entries: std::collections::HashMap<(String, Quality), (std::time::Instant, Source, ResolvedStream)>,
}

impl ResolvedUrlCache {
    fn get(&mut self, video_id: &str, quality: Quality, now: std::time::Instant, now_unix: u64) -> Option<(Source, ResolvedStream)> {
        let key = (video_id.to_owned(), quality);
        let (at, source, stream) = self.entries.get(&key)?;
        if now.duration_since(*at) >= RESOLVED_CACHE_TTL || innertube::is_url_expired_at(&stream.url, now_unix) {
            self.entries.remove(&key);
            return None;
        }
        Some((*source, stream.clone()))
    }

    fn insert(&mut self, video_id: &str, quality: Quality, source: Source, stream: ResolvedStream, now: std::time::Instant) {
        self.entries.retain(|_, (at, _, _)| now.duration_since(*at) < RESOLVED_CACHE_TTL);
        if self.entries.len() >= MAX_RESOLVED_CACHE {
            self.entries.clear();
        }
        self.entries.insert((video_id.to_owned(), quality), (now, source, stream));
    }

    fn invalidate(&mut self, video_id: &str) {
        self.entries.retain(|(id, _), _| id != video_id);
    }

    fn clear_all(&mut self) {
        self.entries.clear();
    }
}

const AUTH_BOUNDARY_BYTES: u64 = 1024 * 1024;
const PROBE_READ_BYTES: u64 = 16 * 1024;
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeVerdict {
    Ok,
    Refused,
    Unreachable,
}

fn probe_range_bounds(size: u64) -> (u64, u64) {
    let start = if size > AUTH_BOUNDARY_BYTES + PROBE_READ_BYTES { AUTH_BOUNDARY_BYTES } else { 0 };
    let end = if size > 0 { start.saturating_add(PROBE_READ_BYTES).min(size) - 1 } else { PROBE_READ_BYTES - 1 };
    (start, end)
}

fn classify_probe_response(status: reqwest::StatusCode, content_type: Option<&str>) -> Option<ProbeVerdict> {
    if matches!(status, reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE) {
        return Some(ProbeVerdict::Refused);
    }
    if !status.is_success() && status != reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        return Some(ProbeVerdict::Unreachable);
    }
    if content_type.is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html")) {
        return Some(ProbeVerdict::Refused);
    }
    None
}

async fn probe_youtube_stream(http: &reqwest::Client, url: &str, size: u64, ua: &str) -> ProbeVerdict {
    let (a, b) = probe_range_bounds(size);
    let target = format!("{url}&range={a}-{b}");
    let Ok(Ok(mut resp)) = tokio::time::timeout(PROBE_TIMEOUT, http.get(target).header("User-Agent", ua).send()).await else {
        return ProbeVerdict::Unreachable;
    };
    let ct = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(str::to_owned);
    if let Some(verdict) = classify_probe_response(resp.status(), ct.as_deref()) {
        return verdict;
    }
    match tokio::time::timeout(PROBE_TIMEOUT, resp.chunk()).await {
        Ok(Ok(Some(bytes))) if !bytes.is_empty() => ProbeVerdict::Ok,
        _ => ProbeVerdict::Unreachable,
    }
}

#[derive(Clone)]
struct ResolvedStream {
    itag: Option<u64>,
    url: String,
    size: u64,
    duration_ms: u64,
    user_agent: String,
    loudness_db: Option<f32>,
    format: stream::Format,
    /// What the player can say about a hi-res stream (codec, rate, depth, size).
    info: Option<hires::Info>,
    /// How this source takes byte ranges.
    ranging: stream::Ranging,
    /// Already-decoded audio (Dolby Atmos out of DASH): no download to run.
    data: Option<Vec<u8>>,
}

/// The anonymous visionOS player refused because the song needs an account:
/// age-restricted (LOGIN_REQUIRED) or Music Premium only. A "not a bot" check
/// doesn't need an account, so another public client is still worth trying.
fn needs_account(e: &anyhow::Error) -> bool {
    if e.downcast_ref::<innertube::ResolutionError>().is_some_and(innertube::ResolutionError::is_bot_check) {
        return false;
    }
    let msg = e.to_string();
    msg.contains("LOGIN_REQUIRED") || msg.contains("Premium")
}

fn transport_failure(r: &reqwest::Error) -> bool {
    r.is_timeout() || r.is_connect() || r.is_body() || (r.is_request() && r.status().is_none())
}

/// Used for raw response reads, before parsing JSON or protobuf. A truncated
/// response can be reported as a decode error even for `Response::bytes()`.
pub(crate) fn transient_http(r: &reqwest::Error) -> bool {
    transport_failure(r) || r.is_decode() || matches!(r.status().map(|s| s.as_u16()), Some(408 | 500 | 502 | 503 | 504))
}

fn network_message(e: &anyhow::Error) -> Option<&'static str> {
    if e.downcast_ref::<ytmapi::ApiError>().is_some_and(|a| matches!(a.status, 408 | 500 | 502 | 503 | 504)) {
        return Some("YouTube Music is temporarily unavailable. Please try again.");
    }
    if e.downcast_ref::<serde_json::Error>().is_some_and(|e| e.is_eof()) {
        return Some("The response was interrupted. Please try again.");
    }
    let r = e.chain().find_map(|cause| cause.downcast_ref::<reqwest::Error>())?;
    if r.is_timeout() || r.status().is_some_and(|s| s.as_u16() == 408) {
        Some("The request timed out. Please try again.")
    } else if r.is_connect() {
        Some("Couldn't connect to the music service. Check your connection.")
    } else if r.is_decode() || r.is_body() {
        Some("The music service sent an incomplete or unreadable response. Please try again.")
    } else if transient_http(r) {
        Some("The music service is temporarily unavailable. Please try again.")
    } else {
        None
    }
}

/// True when `e` (or a wrapped cause) is an HTTP transport/timeout failure where a fresh client helps.
fn is_transport_error(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.downcast_ref::<reqwest::Error>().is_some_and(transport_failure))
}

fn is_connect_error(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_connect))
}

/// Awaits `primary` up to `delay`; if it is still pending, starts `make_hedge()` alongside it
/// and returns whichever succeeds first: `Ok((true, v))` for primary or `Ok((false, v))` for hedge.
async fn hedge_resolve<F1, F2, M, T, E>(delay: std::time::Duration, primary: F1, make_hedge: M) -> Result<(bool, T), E>
where
    F1: std::future::Future<Output = Result<T, E>>,
    F2: std::future::Future<Output = Result<T, E>>,
    M: FnOnce() -> F2,
{
    tokio::pin!(primary);
    if let Ok(res) = tokio::time::timeout(delay, &mut primary).await {
        return res.map(|v| (true, v));
    }
    let hedge = make_hedge();
    tokio::pin!(hedge);
    tokio::select! {
        res = &mut primary => match res {
            Ok(v) => Ok((true, v)),
            Err(e) => match hedge.await {
                Ok(v) => Ok((false, v)),
                Err(_) => Err(e),
            },
        },
        res = &mut hedge => match res {
            Ok(v) => Ok((false, v)),
            Err(_) => primary.await.map(|v| (true, v)),
        },
    }
}

/// Keep the signed-in release feed's order, using US charts and the user's home artists.
fn popular_new_albums(albums: &[Card], ranked_artists: &[String], preferred_artists: &[String]) -> Vec<Card> {
    let chart_ids: std::collections::HashSet<&str> = ranked_artists.iter().chain(preferred_artists).map(String::as_str).collect();
    let mut seen = std::collections::HashSet::new();
    albums
        .iter()
        .filter(|album| album.links.iter().any(|a| a.id.as_deref().is_some_and(|id| chart_ids.contains(id))))
        .filter(|album| seen.insert(match &album.target {
            Target::Album(id) => id.as_str(),
            _ => album.title.as_str(),
        }))
        .take(16)
        .cloned()
        .collect()
}

/// "Episodes for later" is listed even when empty; hide it then.
fn saved_playlist_visible(card: &Card) -> bool {
    card.target != Target::Playlist("SE".into()) || card.subtitle.split_whitespace().any(|w| w.parse::<u64>().is_ok_and(|n| n > 0))
}

pub fn compact(n: u64) -> String {
    let (v, unit) = match n {
        0..1_000 => return n.to_string(),
        1_000..1_000_000 => (n as f64 / 1e3, "K"),
        1_000_000..1_000_000_000 => (n as f64 / 1e6, "M"),
        _ => (n as f64 / 1e9, "B"),
    };
    // "6M", not "6.0M"; three significant figures and up need no decimal.
    let s = if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{}{unit}", s.strip_suffix(".0").unwrap_or(&s))
}

// Larger art URL for the background / now-playing view.
pub fn art_url(t: &Track) -> Option<String> {
    model::pick(&t.thumbs, 120).map(|u| sized(u, 544))
}

#[cfg(test)]
mod explore_tests {
    use super::*;

    #[tokio::test]
    async fn song_lookup_distinguishes_no_match_from_timeout_and_failure() {
        let missing = tokio::spawn(async { Ok(None) });
        assert!(Backend::await_song("video", PLAY_SONG_WAIT, missing).await.unwrap().is_none());
        let failed = tokio::spawn(async { anyhow::bail!("network error") });
        assert!(Backend::await_song("video", PLAY_SONG_WAIT, failed).await.is_err());
        let pending = tokio::spawn(std::future::pending());
        let err = Backend::await_song("video", std::time::Duration::ZERO, pending).await.unwrap_err();
        assert!(err.to_string().contains("timed out"));
    }

    fn card(title: &str, target: Target, artist_id: Option<&str>, subtitle: &str) -> Card {
        Card {
            title: title.into(),
            subtitle: subtitle.into(),
            thumbs: vec![],
            target,
            round: false,
            links: artist_id.map(|id| model::Link { name: "Artist".into(), id: Some(id.into()) }).into_iter().collect(),
        }
    }

    #[test]
    fn new_releases_only_include_charting_artists_and_deduplicate() {
        let album = |id: &str, artist_id: &str| card(id, Target::Album(id.into()), Some(artist_id), "Album");
        let albums = vec![album("obscure", "other"), album("favorite-release", "favorite"), album("first-release", "popular"), album("second-release", "popular"), album("first-release", "popular")];
        let found = popular_new_albums(&albums, &["popular".into(), "popular".into()], &["favorite".into()]);
        assert_eq!(found.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["favorite-release", "first-release", "second-release"]);
    }

    #[test]
    fn empty_episodes_for_later_is_hidden() {
        let item = |id: &str, subtitle: &str| card("Episodes for later", Target::Playlist(id.into()), None, subtitle);
        assert!(!saved_playlist_visible(&item("SE", "Auto playlist")));
        assert!(!saved_playlist_visible(&item("SE", "Auto playlist • 0 episodes")));
        assert!(saved_playlist_visible(&item("SE", "Auto playlist • 2 episodes")));
        assert!(saved_playlist_visible(&item("PLcustom", "Playlist")));
    }

    #[test]
    fn prepared_decoder_continues_past_the_prefetched_head() {
        // Silent MPEG-1 Layer III frames, 128 kbps at 44.1 kHz.
        let mut frame = [0u8; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
        let data = frame.repeat(1400);
        let format = stream::Format::File { hint: "mp3", mime: Some("audio/mpeg".into()) };
        let shared = Shared::new(data.len() as u64, 36571, None, format, None, true);
        let mut blocks = data.chunks(stream::BLOCK as usize).enumerate();
        for (i, block) in blocks.by_ref().take(stream::HEAD_BLOCKS) {
            shared.put(i, bytes::Bytes::copy_from_slice(block));
        }
        let mut slot = Prefetch::default();
        slot.publish(slot.revision, "next".into(), Quality::Normal, shared.clone());
        slot.decoder = Some(Box::new(stream::preview_decoder(shared.clone()).unwrap()));
        assert_eq!(shared.limit(), stream::HEAD_BLOCKS);
        let (_, decoder) = slot.take("next", Quality::Normal, true).unwrap();
        assert_eq!(shared.limit(), shared.block_count());
        for (i, block) in blocks {
            shared.put(i, bytes::Bytes::copy_from_slice(block));
        }
        assert_eq!(decoder.unwrap().count(), 1400 * 1152 * 2);
    }

    #[test]
    fn queue_replacement_rejects_late_streams_and_releases_only_the_chosen_one() {
        let mut slot = Prefetch::default();
        let stream = || Shared::new(stream::BLOCK * 20, 60_000, None, stream::Format::Aac, None, true);
        let (old, late, next) = (stream(), stream(), stream());
        let first = slot.revision;
        slot.publish(first, "old".into(), Quality::Normal, old.clone());
        slot.reset();
        assert!(old.is_cancelled());
        slot.listed = Some("listed".into());
        slot.publish(slot.revision, "next".into(), Quality::Normal, next.clone());
        slot.publish(first, "late".into(), Quality::Normal, late.clone());
        assert!(late.is_cancelled());
        assert!(slot.reusable("listed", Quality::Normal));
        assert!(!slot.reusable("listed", Quality::High));
        assert!(!slot.reusable("another", Quality::Normal));
        assert_eq!(next.limit(), stream::HEAD_BLOCKS);
        let (playing, _) = slot.take("next", Quality::Normal, true).unwrap();
        assert!(Arc::ptr_eq(&playing, &next));
        assert_eq!(playing.limit(), 20);
        slot.reset();
        assert!(!playing.is_cancelled());
    }

    #[test]
    fn quality_defaults_to_normal_and_downloads_exclude_auto() {
        assert_eq!(Quality::default(), Quality::Normal);
        assert!(!Quality::DOWNLOAD_OPTIONS.iter().any(|(q, _)| *q == Quality::Auto));
        assert!(Quality::DOWNLOAD_OPTIONS.iter().any(|(q, _)| *q == Quality::Normal));
    }

    #[tokio::test]
    async fn slow_response_body_is_a_timeout_not_an_audio_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            socket.read(&mut request).await.unwrap();
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nx").await.unwrap();
            std::future::pending::<()>().await;
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client.get(url).timeout(std::time::Duration::from_secs(1)).send().await.unwrap();
        let error = response.bytes().await.unwrap_err();
        server.abort();
        assert!(transient_http(&error));
        let wrapped = anyhow::Error::new(error).context("Loading playlist");
        assert!(network_message(&wrapped).unwrap().contains("timed out"));
        assert!(network_message(&anyhow::anyhow!("decode: end of stream")).is_none());
    }

    #[test]
    fn bot_check_does_not_require_an_account() {
        let bot = anyhow::Error::new(innertube::ResolutionError::Unplayable {
            client: "visionOS",
            status: "LOGIN_REQUIRED".into(),
            reason: "Sign in to confirm you're not a bot".into(),
        });
        assert!(!needs_account(&bot));
        let age = anyhow::Error::new(innertube::ResolutionError::Unplayable {
            client: "visionOS",
            status: "LOGIN_REQUIRED".into(),
            reason: "Sign in to confirm your age".into(),
        });
        assert!(needs_account(&age));
        assert!(needs_account(&anyhow::anyhow!("UNPLAYABLE: Music Premium only")));
    }

    #[tokio::test]
    async fn transport_error_detects_direct_and_wrapped_reqwest_failures() {
        assert!(!is_transport_error(&anyhow::anyhow!("UNPLAYABLE: blocked")));
        let err = reqwest::Client::new().get("http://127.0.0.1:0").send().await.unwrap_err();
        let direct = anyhow::Error::new(err);
        assert!(is_transport_error(&direct));
        let wrapped = direct.context("resolving visionOS stream");
        assert!(is_transport_error(&wrapped));
    }

    #[tokio::test]
    async fn hedge_resolve_skips_hedge_when_primary_fast_and_races_when_slow() {
        let called = std::sync::atomic::AtomicBool::new(false);
        let fast = hedge_resolve(std::time::Duration::from_millis(50), async { Ok::<_, &str>("primary") }, || {
            called.store(true, Ordering::Relaxed);
            async { Ok::<_, &str>("hedge") }
        })
        .await;
        assert_eq!(fast, Ok((true, "primary")));
        assert!(!called.load(Ordering::Relaxed));

        // Slow primary, fast hedge wins first.
        let slow_primary = async {
            std::future::pending::<()>().await;
            Ok::<_, &str>("primary")
        };
        let raced = hedge_resolve(std::time::Duration::from_millis(10), slow_primary, || async { Ok::<_, &str>("hedge") }).await;
        assert_eq!(raced, Ok((false, "hedge")));

        // Slow primary still wins if the hedge fails.
        let recovering_primary = async {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            Ok::<_, &str>("primary")
        };
        let fallback = hedge_resolve(std::time::Duration::from_millis(10), recovering_primary, || async { Err::<&str, _>("hedge-err") }).await;
        assert_eq!(fallback, Ok((true, "primary")));

        // If both fail, primary's error is returned.
        let failing_primary = async {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            Err::<&str, _>("primary-err")
        };
        let both_fail = hedge_resolve(std::time::Duration::from_millis(5), failing_primary, || async { Err::<&str, _>("hedge-err") }).await;
        assert_eq!(both_fail, Err("primary-err"));
    }

    #[test]
    fn failed_sources_quarantine_expires_after_ttl_and_clears() {
        let mut q = FailedSources::default();
        let t0 = std::time::Instant::now();
        q.quarantine("vid1", Source::HiRes, t0);
        assert!(q.is_excluded("vid1", Source::HiRes, t0));
        assert!(!q.is_excluded("vid1", Source::VisionOs, t0));
        // Expires after 10 minutes.
        assert!(!q.is_excluded("vid1", Source::HiRes, t0 + FAILED_SOURCE_TTL));
        // Re-quarantine and explicit clear.
        q.quarantine("vid2", Source::VisionOs, t0);
        q.clear("vid2");
        assert!(!q.is_excluded("vid2", Source::VisionOs, t0));
    }

    #[test]
    fn probe_bounds_and_response_classification_catch_refusals() {
        // Large streams probe past the 1 MiB auth boundary; short streams probe from byte 0.
        assert_eq!(probe_range_bounds(3_000_000), (AUTH_BOUNDARY_BYTES, AUTH_BOUNDARY_BYTES + PROBE_READ_BYTES - 1));
        assert_eq!(probe_range_bounds(500_000), (0, PROBE_READ_BYTES - 1));
        assert_eq!(classify_probe_response(reqwest::StatusCode::FORBIDDEN, Some("audio/webm")), Some(ProbeVerdict::Refused));
        assert_eq!(classify_probe_response(reqwest::StatusCode::OK, Some("text/html; charset=utf-8")), Some(ProbeVerdict::Refused));
        assert_eq!(classify_probe_response(reqwest::StatusCode::PARTIAL_CONTENT, Some("audio/mp4")), None);
        assert_eq!(classify_probe_response(reqwest::StatusCode::BAD_GATEWAY, None), Some(ProbeVerdict::Unreachable));
    }

    #[test]
    fn resolved_cache_rejects_expired_and_invalidated_urls() {
        let mut cache = ResolvedUrlCache::default();
        let t0 = std::time::Instant::now();
        let stream = ResolvedStream {
            itag: Some(140),
            url: "https://rr1.googlevideo.com/videoplayback?expire=2000".to_owned(),
            size: 1000,
            duration_ms: 10_000,
            user_agent: "ua".into(),
            loudness_db: None,
            format: stream::Format::Aac,
            info: None,
            ranging: stream::Ranging::Query,
            data: None,
        };
        cache.insert("vid1", Quality::Normal, Source::VisionOs, stream, t0);
        // Valid before expire window and before TTL.
        assert!(cache.get("vid1", Quality::Normal, t0, 1_500).is_some());
        // Evicted once URL is expired.
        assert!(cache.get("vid1", Quality::Normal, t0, 1_960).is_none());

        // Invalidated cleanly on failure.
        let stream2 = ResolvedStream {
            itag: Some(140),
            url: "https://rr1.googlevideo.com/videoplayback?expire=9999".to_owned(),
            size: 1000,
            duration_ms: 10_000,
            user_agent: "ua".into(),
            loudness_db: None,
            format: stream::Format::Aac,
            info: None,
            ranging: stream::Ranging::Query,
            data: None,
        };
        cache.insert("vid2", Quality::Normal, Source::VisionOs, stream2, t0);
        cache.invalidate("vid2");
        assert!(cache.get("vid2", Quality::Normal, t0, 1_500).is_none());
    }
}
