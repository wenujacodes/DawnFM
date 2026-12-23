# Maintainer notes

Use only **Workers Free** and **D1 Free**. No billing upgrade, automatic paid fallback, public dashboard, or database key in the app. When free quotas are exhausted, requests can fail. Leave `DAWNFM_REPORTS_ORIGIN` unset to build without reporting.

From this directory, with Wrangler 4 authenticated to a verified free account:

1. `wrangler d1 create dawnfm-reports` once. Use the returned ID in a local copy of `wrangler.toml` named `wrangler.local.toml`.
2. `wrangler d1 execute dawnfm-reports --remote --config wrangler.local.toml --file schema.sql`
3. `wrangler deploy --config wrangler.local.toml`
4. Set the repository Actions variable `DAWNFM_REPORTS_ORIGIN` to the HTTPS origin of the Worker. For local builds set the same environment variable before compiling. No path, trailing query, keys or credentials. Review the destination and privacy notice before releasing.

Use the private Cloudflare D1 console to read:

```sql
SELECT * FROM monthly ORDER BY month DESC;
SELECT month, os, arch, version, count(*) AS installs FROM reports
GROUP BY month, os, arch, version ORDER BY month DESC;
SELECT day, message FROM feedback ORDER BY day DESC;
```

Treat messages as untrusted text. Public submissions can be fabricated. Never use counts for billing or access control. No public form can guarantee freedom from spam. Check storage and cleanup jobs periodically. Test with Node 22.13+ (`node --test worker.test.mjs`, in-memory SQLite only).

## Compatibility checks

The public GitHub Actions workflow runs daily at 06:23 UTC on the public upstream repo's default branch. It retries once after a minute. Use GitHub Actions failure notifications and inspect each probe before diagnosing an outage. Scheduled runs can be delayed or disabled by GitHub after inactivity. Live checks are separate from build and release gates.

From the repo root:

```sh
cargo test --locked --test compatibility -- --ignored --exact public_services public_spotify --nocapture
```

The Spotify public catalog and playlist transfer checks cover different paths. Playback resolution checks for an audio URL without playing music. Missing lyrics, regional restrictions or blocked runner IPs can also cause failures.

For an explicit, local signed-in check, quit Dawn FM and run `DAWNFM_LOCAL_CHECK=1 cargo test --locked --test compatibility -- --ignored --exact signed_in_services --nocapture`. This uses saved sessions and can refresh authentication. Never copy credentials into CI. Neither suite edits playlists, initiates playback or submits statistics.
