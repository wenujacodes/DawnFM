//! Only the explicitly named public test runs on GitHub. Never print provider
//! responses, account details, URLs, cookies or signed stream links.
use dawnfm::{
    innertube, model::Target, spotify::SpotifyClient, transfer::spotify, ytm, ytmapi::Api,
};
use std::time::Duration;

/// GitHub-hosted runners share datacenter addresses that YouTube challenges with a
/// bot check even though playback works from ordinary connections. Local runs still
/// fail on a bot check; CI only accepts it after both public clients were tried.
fn bot_check_accepted(e: &anyhow::Error, is_ci: bool) -> bool {
    is_ci
        && e.downcast_ref::<innertube::ResolutionError>()
            .is_some_and(innertube::ResolutionError::is_bot_check)
}

fn requires_account(e: &anyhow::Error) -> bool {
    match e.downcast_ref::<innertube::ResolutionError>() {
        Some(r) if r.is_bot_check() => false,
        Some(r) if r.category() == "sign in required" => true,
        _ => e.to_string().contains("Premium"),
    }
}

fn error_status(e: &anyhow::Error) -> &'static str {
    if let Some(error) = e.downcast_ref::<innertube::ResolutionError>() {
        return match error.category() {
            "bot check required" => "provider asked for bot verification",
            "sign in required" => "playback requires sign-in",
            "unplayable" => "sample track unplayable",
            "no matching audio stream" => "no matching audio stream",
            _ => "player refused playback",
        };
    }
    match e.downcast_ref::<reqwest::Error>().and_then(|e| e.status()) {
        Some(status) if status.as_u16() == 429 => "rate limited",
        Some(status) if status.is_client_error() => "access or request rejected",
        Some(_) => "provider error",
        None => match e.to_string().as_str() {
            "Spotify couldn't find that playlist. If it's private, sign in to Spotify first" => {
                "playlist unavailable"
            }
            "Spotify refused an access token" | "Spotify refused a client token" => {
                "anonymous session refused"
            }
            "couldn't get a YouTube visitor ID" => "visitor ID unavailable",
            _ if e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_timeout()) =>
            {
                if let Some(host) = e
                    .downcast_ref::<reqwest::Error>()
                    .and_then(|e| e.url())
                    .and_then(|url| url.host_str())
                {
                    println!("Timeout at {host}");
                }
                "network timeout"
            }
            _ if e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_connect()) =>
            {
                "connection failed"
            }
            _ if e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_decode()) =>
            {
                "response parsing failed"
            }
            _ => "request or parsing failed",
        },
    }
}

async fn check(name: &str, probe: impl Future<Output = anyhow::Result<bool>>) -> bool {
    let status = match tokio::time::timeout(Duration::from_secs(35), probe).await {
        Ok(Ok(true)) => "ok",
        Ok(Ok(false)) => "empty or unexpected data",
        Ok(Err(e)) => error_status(&e),
        Err(_) => "timeout",
    };
    println!("{name}: {status}");
    status == "ok"
}

#[tokio::test]
#[ignore = "live public endpoints"]
async fn public_services() {
    let dir = std::env::temp_dir().join(dawnfm::spotify::auth::random_uuid_v4());
    std::fs::create_dir(&dir).unwrap();
    let api = Api::anonymous(&dir);
    let mut playback_song = "lYBUbBu4W08".to_owned();
    let mut ok = check("YTM Home", async {
        Ok(!ytm::home(&api, None, false).await?.shelves.is_empty())
    })
    .await;
    ok &= check("YTM search and artwork", async {
        match ytm::search_songs(&api, "Blinding Lights", false)
            .await?
            .iter()
            .find(|t| !t.id.is_empty() && !t.title.is_empty() && !t.thumbs.is_empty())
        {
            Some(track) => {
                playback_song = track.id.clone();
                Ok(true)
            }
            None => Ok(false),
        }
    })
    .await;
    ok &= check("YTM album", async {
        Ok(!ytm::album(&api, "MPREb_dcYZhAh5urI")
            .await?
            .tracks
            .is_empty())
    })
    .await;
    ok &= check("YTM artist", async {
        for c in ytm::search_cards(&api, "The Weeknd", ytm::Filter::Artists, false).await? {
            if let Target::Artist(id) = c.target {
                return Ok(!ytm::artist(&api, &id).await?.name.is_empty());
            }
        }
        Ok(false)
    })
    .await;
    ok &= check("YTM playlist", async {
        for c in ytm::search_cards(&api, "pop hits", ytm::Filter::Playlists, false).await? {
            if let Target::Playlist(id) = c.target {
                return Ok(!ytm::playlist(&api, &id, false, Some(1))
                    .await?
                    .tracks
                    .is_empty());
            }
        }
        Ok(false)
    })
    .await;
    let song = "lYBUbBu4W08";
    ok &= check("YTM lyrics", async {
        Ok(ytm::lyrics(&api, song, false)
            .await?
            .is_some_and(|l| !l.lines.is_empty()))
    })
    .await;
    ok &= check("YTM playback resolution", async {
        let visitor = api.visitor_data(false).await?;
        let http = dawnfm::proxy::youtube_http();
        let stream = match innertube::audio_stream(&http, &playback_song, &visitor, false).await {
            Ok(stream) => stream,
            Err(e) if !requires_account(&e) => {
                println!("YTM visionOS playback: {}", error_status(&e));
                match innertube::android_vr_audio_stream(&http, &playback_song, &visitor, false).await {
                    Ok(stream) => stream,
                    Err(e) if bot_check_accepted(&e, std::env::var_os("CI").is_some()) => {
                        println!("YTM playback: both public clients asked for bot verification (accepted on CI hosts)");
                        return Ok(true);
                    }
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        };
        Ok(stream.url.starts_with("https://"))
    })
    .await;
    let _ = std::fs::remove_dir_all(dir);
    assert!(ok, "Check the individual live results above");
}

#[tokio::test]
#[ignore = "live public endpoints"]
async fn public_spotify() {
    let dir = std::env::temp_dir().join(dawnfm::spotify::auth::random_uuid_v4());
    std::fs::create_dir(&dir).unwrap();
    let mut ok = check("Spotify public catalog", async {
        let data: serde_json::Value = reqwest::get("https://open.spotify.com/oembed?url=https://open.spotify.com/playlist/1G8IpkZKobrIlXcVPoSIuf")
            .await?.error_for_status()?.json().await?;
        Ok(data["title"].is_string() && data["thumbnail_url"].is_string())
    }).await;
    ok &= check("Spotify public playlist and artwork", async {
        let client = spotify::Client::connect(None, &dir).await?;
        println!("Spotify anonymous session: ok");
        // Public user playlist; editorial mixes can require a personal account.
        let p = client.playlist_info("1G8IpkZKobrIlXcVPoSIuf").await?;
        Ok(!p.name.is_empty() && p.count.unwrap_or_default() > 0 && p.art.is_some())
    })
    .await;
    let _ = std::fs::remove_dir_all(dir);
    assert!(ok, "Check the individual live results above");
}

#[test]
fn only_ci_accepts_a_provider_bot_check() {
    let bot = anyhow::Error::new(innertube::ResolutionError::Unplayable {
        client: "visionOS",
        status: "LOGIN_REQUIRED".into(),
        reason: "Sign in to confirm you're not a bot".into(),
    });
    assert!(bot_check_accepted(&bot, true));
    assert!(!bot_check_accepted(&bot, false));
    let age = anyhow::Error::new(innertube::ResolutionError::Unplayable {
        client: "visionOS",
        status: "LOGIN_REQUIRED".into(),
        reason: "Sign in to confirm your age".into(),
    });
    assert!(!bot_check_accepted(&age, true));
    assert!(!bot_check_accepted(&anyhow::anyhow!("request failed"), true));
}

#[tokio::test]
#[ignore = "local only: reads existing sessions"]
async fn signed_in_services() {
    assert!(
        std::env::var_os("CI").is_none()
            && std::env::var("DAWNFM_LOCAL_CHECK").as_deref() == Ok("1")
    );
    let dir = dawnfm::data_dir();
    let api = Api::new(&dir);
    let mut tested = false;
    let mut ok = true;
    if api.account().is_some() {
        tested = true;
        ok &= check("YTM personal Home", async {
            Ok(!ytm::home(&api, None, true).await?.shelves.is_empty())
        })
        .await;
        ok &= check("YTM library", async {
            ytm::saved_playlists(&api).await?;
            Ok(true)
        })
        .await;
    }
    let sp = SpotifyClient::new(dir);
    if sp.saved_display_name().is_some() {
        tested = true;
        ok &= check("Spotify session", async {
            Ok(sp.restore_if_needed().await?.is_some())
        })
        .await;
        ok &= check("Spotify Home", async {
            Ok(!sp.home_page().await?.shelves.is_empty())
        })
        .await;
        ok &= check("Spotify library", async {
            sp.library().await?;
            Ok(true)
        })
        .await;
        ok &= check("Spotify search", async {
            Ok(!sp.search("Blinding Lights").await?.tracks.is_empty())
        })
        .await;
        ok &= check("Spotify artist search", async {
            let results = sp.search("the weeknd").await?;
            Ok(results.artists.first().is_some_and(|c| c.title.eq_ignore_ascii_case("The Weeknd"))
                && !results.suggested_artists.is_empty() && results.albums.len() > 2)
        })
        .await;
        ok &= check("Spotify album", async {
            Ok(!sp
                .album_page("spotify:album:4yP0hdKOZPNshxUOjY0cZj")
                .await?
                .tracks
                .is_empty())
        })
        .await;
        ok &= check("Spotify artist", async {
            Ok(!sp
                .artist_page("spotify:artist:1Xyo4u8uXC1ZmMpatF05PJ")
                .await?
                .name
                .is_empty())
        })
        .await;
        ok &= check("Spotify lyrics", async {
            Ok(sp
                .lyrics("spotify:track:0VjIjW4GlUZAMYd2vXMi3b")
                .await?
                .is_some())
        })
        .await;
    }
    assert!(tested, "No local session found");
    assert!(ok);
}
