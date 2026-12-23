# Feedback and monthly statistics

Monthly statistics are **off by default**, including after an upgrade. You can listen, download music, and report bugs without enabling statistics. On macOS, open Settings → Connections → Privacy for statistics and Settings → About for feedback. On Windows, both Privacy and Feedback are in Settings. Builds without a reporting service collect no statistics.

## What happens if I turn it on?

Dawn FM keeps counters in `monthly-statistics.json` in its local app data folder. After each UTC month ends, the app sends a summary when it next runs or checks in while open. The summary contains:

- Month, last app version used, operating system family and processor architecture.
- Numbers of successful and failed playback starts in YouTube Music and Spotify mode. These include retries and local playback. They do not measure interruptions later in a song.
- Number of unexpected exits detected on reopening. A power failure or force-quit can count as an unexpected exit.
- A random code for that month so a retry doesn't count twice. It changes every month. There is no permanent installation identifier.

Reports exclude accounts, searches, track and playlist details, file paths, listening history, logs and crash dumps. Counts are estimates of participating installations. One person may use several devices, and installations that never reopen may be missing.

The app keeps the current month and at most one pending summary. A failed delivery can retry once per UTC day. Switching off removes local counters and pending data and stops future reporting. It cannot recall reports already delivered. A different reporting server requires a fresh opt-in.

## Feedback

**Report a bug** opens a public GitHub issue form. Anyone can read a submitted issue. **Send private feedback**, where available, opens a separate form in your browser. The maintainer receives the message and submission day. No account is required, and no diagnostics are attached. Please leave out passwords, tokens, logs and personal details.

## Storage

Cloudflare processes network information, including IP addresses, to deliver requests. The reporting database does not store IP addresses. The reporting service has no public read endpoint. A daily cleanup removes feedback after 30 days and retains reports for the three most recent completed calendar months. Cloudflare may retain backups and operational data under its own [privacy policy](https://www.cloudflare.com/privacypolicy/).

These settings only control Dawn FM statistics. Normal features such as streaming, sign-in, artwork, update checks and optional integrations still contact their respective services. Local troubleshooting logs are not uploaded by the statistics feature.
