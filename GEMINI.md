# Dawn FM (`GEMINI.md`)

Project rules, release invariants, irreversible boundaries, and development conventions for AI agents and contributors working in `/Users/wenujaliyanamana/Desktop/DawnFM`.

---

## 1. Release & Versioning Rules

- **Keep versions synchronized in every release commit (`chore(release): bump version to X.Y.Z`):**
  1. `Cargo.toml` (`[package] version = "X.Y.Z"`)
  2. `Cargo.lock` (`[[package]] name = "dawnfm"` version — refresh with `cargo check --offline` / `cargo update -p dawnfm --offline` so `--locked` stays valid)
  3. `installer/dawnfm.iss` (`#define MyAppVersion "X.Y.Z"`)
  4. Git release tag `vX.Y.Z` (must match `CARGO_PKG_VERSION`, because `.github/workflows/release.yml` packages artifacts with `${GITHUB_REF_NAME#v}` while the running app compares `CARGO_PKG_VERSION` against GitHub's `tag_name`).
- **CI `--locked` rule:** Every CI check and release job runs `cargo test --locked` and `cargo build --locked`. Never modify `Cargo.toml` without updating `Cargo.lock`.
- **Never push, tag, or publish a release without explicit user approval.** When fixing bugs between releases, commit cleanly on `main` first and wait for explicit confirmation before pushing or tagging.

---

## 2. Irreversible & Breaking-Change Boundaries

Treat these boundaries as strict compatibility invariants — mistakes here affect already-installed users and cannot be silently rolled back server-side:

1. **In-app Auto-Updater (`src/update.rs`) runs inside users' existing binaries:**
   - Already-shipped clients check `https://api.github.com/repos/wenujacodes/DawnFM/releases/latest` and look up exact asset filenames from `asset_name()`:
     - macOS DMG: `DawnFM-<version>-macos-<arch>.dmg` (`arm64`, `x64`)
     - macOS portable: `DawnFM-<version>-macos-<arch>-portable.zip`
     - Windows setup: `DawnFM-<version>-windows-x64-setup.exe`
     - Windows portable: `DawnFM-<version>-windows-x64-portable.zip`
   - Never rename these asset filenames without updating both `.github/workflows/release.yml` and `src/update.rs` (and accounting for older versions still looking for the old names).
   - Never run OS-specific unpackers across OSes (e.g., `open_dmg` / `hdiutil` must remain strictly gated to `#[cfg(target_os = "macos")]` non-portable builds; Windows setups use the downloaded `.exe` directly and portable builds use `unzip_exe`).
   - Do not remove a platform's installer/portable asset from a release to "hide" an update: older clients treat a missing matching asset as `State::UpToDate` (`"You're up to date."`).
2. **Windows Inno Setup `AppId` (`installer/dawnfm.iss`):**
   - Never change `AppId={{9B73C488-8422-4B1D-8FE9-DAWNFM2024}}`. Changing it breaks in-place upgrades on Windows and leaves duplicate installations.
   - Keep `unins000.exe` / `portable.txt` marker checks in `src/update.rs::installed()` and `portable_dir()` consistent with `installer/dawnfm.iss` and `macos/bundle.sh`.
   - Windows CI/releases compile with `RUSTFLAGS="-C target-feature=+crt-static"` — never introduce dependencies incompatible with static CRT linkage on `x86_64-pc-windows-msvc`.
3. **Local Data Directory, Vault Secrets, and `app.ron` Persistence (`src/lib.rs`, `src/vault.rs`, `src/ui/mod.rs`):**
   - Preserve `DATA_NAME = "DawnFM"` and `OLD_DATA_NAMES = ["ytm-rs"]` migration behavior.
   - On macOS/Linux (`#[cfg(not(windows))]`), secrets live in mode `0o600` `.secret` files inside the app data folder via `vault::file` — do **not** switch ad-hoc signed macOS builds back to macOS login Keychain prompts (`security`/Keyring), which cause repeated OS password modals on launch.
   - Any new field serialized into `app.ron` (`Settings`, `Shortcuts`, `CollSort`, `playlist_track_orders`, etc.) must use `#[serde(default)]` or `.unwrap_or_default()` so existing user configs never fail to load on upgrade.
4. **Never commit credentials, cookies, private API keys, signing identities, or local user profile directories.**

---

## 3. Platform Architecture Rules (macOS & Windows)

- **Cross-platform compilation:** CI runs `build-and-test-macos` (`macos-latest`) and `build-and-test-windows` (`windows-latest`). Keep platform-specific functions/imports cleanly gated with `#[cfg(target_os = "macos")]`, `#[cfg(windows)]`, or `#[cfg(not(windows))]` with zero dead-code warnings on either OS.
- **macOS Settings Window vs Windows Settings Page (`src/ui/pages/settings_workspace.rs`, `src/ui/pages.rs`, `src/ui/mod.rs`):**
  - macOS opens Settings in an auxiliary deferred viewport (`settings-window`, child of `Dawn FM`). Do **not** render `shell::toast(...)` inside `settings_workspace.rs` — surface Settings errors/status inline inside Settings (and clear transient error banners like `app.lastfm_error` when closing Settings), while keeping `shell::toast(...)` in the main window (which also covers Windows `Page::Settings`).
- **Liquid Glass & Secondary Viewports (`src/glass.rs`):**
  - OpenGL Liquid Glass shader programs (`liquid-glass-programs`) and FBO targets (`GlassTarget`) must stay keyed by both `egui::ViewportId` and live `Weak<glow::Context>` lifecycle so utility windows (`settings-window`) never share/leak VAOs or FBOs across GL contexts.
- **Sign-in Popups (`src/login.rs`):**
  - Keep macOS login windows out of the Dock (`ActivationPolicy::Accessory` / `set_dock_visibility(false)`) while ordering them cleanly in front of `Dawn FM` / `Settings` (`NSWindowCollectionBehaviorMoveToActiveSpace`, `makeKeyAndOrderFront:`, `orderFrontRegardless`, `activateWithOptions:`).
  - On Windows, keep `AllowSetForegroundWindow(child.id())` when spawning child `--login` processes so Windows permits the popup to take foreground focus.
- **Keyboard Shortcuts & Native Menus (`src/shortcuts.rs`, `src/menubar.rs`):**
  - When recording a new shortcut (`App::set_capturing_shortcut(Some(_))`), call `menubar::set_capturing(true)` so AppKit `NSMenu` key equivalents (`Cmd+W`, `Cmd+L`, `Cmd+Q`, etc.) temporarily pause instead of closing or triggering actions before `egui` sees the keystroke.
  - Inspect `egui::Event::Copy`, `Event::Cut`, and `Event::Paste` alongside `Event::Key`, and keep standard OS/editing combos (`Cmd/Ctrl+C`, `V`, `X`, `A`, `Z`, `Q`, Zoom, etc.) flagged in `reserved_conflict`.
- **Platform Switching (`src/ui/playback.rs`, `src/ui/responses.rs`):**
  - Always clear active audio, queue, lyrics, art backdrop, and player bar state (`App::clear_playback()`) when switching between non-logged-in, YouTube Music accounts/channels, and Spotify mode.
- **Playlists vs Albums (`src/ui/pages.rs`, `src/ui/actions.rs`):**
  - Drag-to-reorder tracks applies strictly to **playlists** (`!is_album`) in `"Custom order"` (`CollSort::Default`) when unfiltered, syncing server-side for owned playlists (`Req::MovePlaylistTrack`) and persisting local custom order (`playlist_track_orders`). Albums keep fixed track order.
  - Both albums and playlists support full Downloads (including paginated Spotify playlist fetching via `Spotify::playlist_full` / `Action::DownloadPlaylist`).

---

## 4. Development, Testing, & Git Workflow

- **Preferred test commands:**
  - Full suite (host / CI): `cargo test --locked`
  - Inside restricted sandboxes where `hdiutil` cannot mount DMGs: `cargo test --locked -- --skip finds_the_app_in_release_downloads`
  - Targeted compile check: `cargo check --bins --tests --locked`
- **macOS local app build & launch verification:**
  ```sh
  cargo build --release --locked
  sh macos/bundle.sh target/release/dawnfm <version> out
  open "out/Dawn FM.app"
  ```
- **Git commit convention:** Make focused, individual commits per logical change using Conventional Commits (`feat(...)`, `fix(...)`, `perf(...)`, `chore(...)`), ensuring every commit builds cleanly on its own.
- **Code & UI standards:**
  - Never paint over unrelated comments/docstrings or duplicate shared helpers.
  - Do not draw `favourite_star` badges over album cover art in song lists.
  - Never use `egui::Id::new` (use `egui::Id::unique` or `IdSalt`) or deprecated `ui.id()` (use `ui.scope_id()`).
