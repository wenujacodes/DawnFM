//! Only the explicitly named public test runs on GitHub. Never print provider
//! responses, account details, URLs, cookies or signed stream links.
use dawnfm::{
    innertube, model::Target, spotify::SpotifyClient, transfer::spotify, ytm, ytmapi::Api,
};
use std::time::Duration;

async fn check(name: &str, probe: impl Future<Output = anyhow::Result<bool>>) -> bool {
    let status = match tokio::time::timeout(Duration::from_secs(35), probe).await {
        Ok(Ok(true)) => "ok",
        Ok(Ok(false)) => "empty or unexpected data",
        Ok(Err(e)) => match e.downcast_ref::<reqwest::Error>().and_then(|e| e.status()) {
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
                _ => "request or parsing failed",
            },
        },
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
    let mut ok = check("YTM Home", async {
        Ok(!ytm::home(&api, None, false).await?.shelves.is_empty())
    })
    .await;
    ok &= check("YTM search and artwork", async {
        Ok(ytm::search_songs(&api, "Blinding Lights", false)
            .await?
            .iter()
            .any(|t| !t.id.is_empty() && !t.title.is_empty() && !t.thumbs.is_empty()))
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
        Ok(
            innertube::audio_stream(&dawnfm::proxy::youtube_http(), song, &visitor, false)
                .await?
                .url
                .starts_with("https://"),
        )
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
