---
name: nextdm-linux
description: Build, debug, test, and release NextDM (Rust + Tauri + Chromium/Firefox download manager) including XDM-inspired media sniffing, Bilibili/Meta split-track pairing, one-shot HLS capture, native messaging, and Linux Mint packaging.
---

# NextDM Linux — Agent Guide

## Repository Layout
- `apps/desktop/` — React + TypeScript + Vite UI (`src/`) and Tauri v2 shell (`src-tauri/src/`).
- `crates/engine/` — Segmented HTTP downloader, SQLite storage, speed limiter, resume/retry, HTML error guard.
- `crates/media/` — `yt-dlp` + `ffmpeg` bridge (`lib.rs`, `ytdlp.rs`), Netscape cookie jar, JS-runtime discovery (`deno`/`node`), and direct `ffmpeg` fallbacks.
- `crates/browser-host/` — Native messaging stdio host (`com.nextdm.host`) and IPC protocol (`protocol.rs`, `host.rs`).
- `extensions/chromium/` & `extensions/firefox/` — MV3 browser extensions (full parity; Chromium adds `hls-hook.js` + `hls-relay.js`, Firefox uses `filterResponseData`).
- `packaging/` — Linux Mint APT repository (`packaging/apt/`) and native-host manifests.
- `dist-chromium/`, `dist-firefox/`, `dist-linux/`, `releases/` — Packaged extension archives and `.deb`/`.exe` builds.
- `archive/reference/` — Local reference files (gitignored).

## Key Architecture & Site Handling
1. **No in-app Update Manager**: Removed (`UpdateManagerDialog.tsx` and `launch_package_installer`). Updates are distributed via GitHub Releases and `packaging/apt/`.
2. **XDM-inspired media capture**:
   - **Bilibili split-track (`BilibiliCdnRule`)**: Matches `/upgcxcode/\d+/\d+/(\d+)/\1-\d+-(\d+)\.m4s$` on `bilivideo.com`/`bilivideo.cn`/`acgvideo.com` (`30200..30299` = audio). Strips `bytestart`/`byteend` and pairs video + `mediaAudioUrl`. Bilibili enforces `HTTP 412` WAF on unauthenticated `yt-dlp` page fetches, so `ipc.rs::normalize_media_url` preserves raw CDN URLs whenever `mediaAudioUrl` or `playlistBody` is present and routes them straight to `ffmpeg -c copy`.
   - **Meta split-track (`MetaCdnRule`)**: Matches `.fbcdn.net`/`.cdninstagram.com` DASH streams (`efg=` JSON + `bytestart`/`byteend`), skipping ads.
   - **One-shot signed HLS**: Chromium captures `#EXTM3U` via `hls-hook.js` (`world: "MAIN"`) + `hls-relay.js`; Firefox uses guarded `webRequest.filterResponseData`. `crates/media` rewrites relative segment/`URI="..."` references and muxes directly with `ffmpeg`.
   - **Strict hostname matching**: Always use `hostMatches(host, domain)` (`h === d || h.endsWith("." + d)`). Never use substring checks like `includes("x.com")` (which falsely matches `box.com`, `dropbox.com`, `yandex.com`).
3. **Cookies & headers**:
   - Extensions forward both `cookies` header strings and structured `cookieEntries` (including `pageUrl`/`referrer`, `storeId` on Firefox).
   - `crates/media` writes a `0600` RAII Netscape `cookies.txt` for `--cookies` (YouTube tries cookie-free first and retries with cookies on auth/bot cues; other sites pass cookies immediately).
   - Strip hop-by-hop/client-managed headers (`host`, `connection`, `content-length`, `range`, `if-*`, `proxy-*`, `accept-encoding`, `transfer-encoding`, `content-type`, `content-encoding`).
4. **Cold-start IPC**: `ipc.rs` queues `"browser://media_grab"` payloads in `pending_media_grabs` before emitting so React drains them via `take_pending_media_grabs` after mounting.
5. **Subprocess cancellation**: Active `yt-dlp`/`ffmpeg` child processes are tracked in `AppState::media_cancel` and terminated via process group kill on `pause_download`/`cancel_download`.

## Common Commands

### Tests (no webkit2gtk required)
```bash
cargo test -p nextdm-browser-host -p nextdm-engine -p nextdm-media -- --skip test_yt_dlp_download_youtube_shorts_merges_cleanly
```

### Frontend Typecheck & Build
```bash
cd apps/desktop
node node_modules/typescript/bin/tsc --noEmit -p tsconfig.json
node node_modules/vite/bin/vite.js build
```

### Extension Syntax & Staging
```bash
for f in extensions/chromium/*.js extensions/firefox/*.js; do node --check "$f"; done
rm -f apps/desktop/src-tauri/extensions/nextdm-chromium.zip apps/desktop/src-tauri/extensions/nextdm-firefox.xpi
(cd extensions/chromium && zip -r ../../apps/desktop/src-tauri/extensions/nextdm-chromium.zip ./*)
(cd extensions/firefox && zip -r ../../apps/desktop/src-tauri/extensions/nextdm-firefox.xpi ./*)
```

### Full Local `.deb` Build (requires system libs)
```bash
sudo apt update && sudo apt install -y \
  libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev \
  libayatana-appindicator3-dev patchelf build-essential
cargo build --release -p nextdm-browser-host --bin nextdm-host
cp target/release/nextdm-host apps/desktop/src-tauri/bin/nextdm-host
cd apps/desktop && npm run tauri build
```

## Release Checklist
1. Bump version in all 8 files:
   - `Cargo.toml`
   - `apps/desktop/package.json`
   - `apps/desktop/src-tauri/tauri.conf.json`
   - `apps/desktop/src/App.tsx`
   - `apps/desktop/src/components/OptionsDialog.tsx`
   - `crates/media/src/lib.rs` (`install_yt_dlp` User-Agent)
   - `extensions/chromium/manifest.json`
   - `extensions/firefox/manifest.json`
2. Rebuild staged extensions and copy versioned archives into `dist-chromium/` and `dist-firefox/`.
3. Push to `main` (GitHub Actions runs `CI`, `Build Linux Release`, and `Build Windows Release`, publishes the release, and updates `packaging/apt/`).
4. Upload `dist-firefox/nextdm-firefox-v<version>.zip` to Firefox Add-ons (AMO).

## Troubleshooting
- **Installed new `.deb` but old app still runs / old extension gets restored**: Check `which nextdm-desktop nextdm-host`. If stale binaries exist in `~/.local/bin/`, they shadow `/usr/bin/` because `NextDM.desktop` runs `Exec=nextdm-desktop`. Stop the stale process, remove `~/.local/bin/nextdm-desktop` and `~/.local/bin/nextdm-host`, and launch `/usr/bin/nextdm-desktop` so it refreshes all native-messaging manifests and `~/.local/share/nextdm/browser-extension/`.
- **Avoid `pkill -f`** with a string that appears in your own command line (self-matches). Kill exact PIDs instead.
- **`npm ci` / `npx tsc`**: On this mount, invoke `node node_modules/typescript/bin/tsc` and `node node_modules/vite/bin/vite.js` directly if `.bin/` symlinks are missing.
