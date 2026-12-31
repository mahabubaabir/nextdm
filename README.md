# NextDM

<p align="center">
  <strong>A fast, private, multi-connection download manager for Linux & Windows</strong><br>
  <em>Crafted by <strong>Marbor Tech by Mahabub H. Aabir</strong></em>
</p>

<p align="center">
  <a href="https://github.com/mahabubaabir/nextdm/releases/latest"><img src="https://img.shields.io/badge/Release-v0.2.6-blue.svg?style=flat-square" alt="Release"></a>
  <img src="https://img.shields.io/badge/Platform-Linux%20Mint%20%7C%20Ubuntu%20%7C%20Windows-emerald.svg?style=flat-square" alt="Platform">
  <img src="https://img.shields.io/badge/License-GPL--3.0-orange.svg?style=flat-square" alt="License">
  <img src="https://img.shields.io/badge/Privacy-100%25%20Local-purple.svg?style=flat-square" alt="Privacy">
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/Changelog-Tracked-informational.svg?style=flat-square" alt="Changelog"></a>
</p>

---

<p align="center">
  <img src="docs/screenshots/nextdm-window.png" alt="NextDM Desktop Window" width="820">
</p>

NextDM is a native download manager built with **Rust**, **Tauri**, and **React**. It combines segmented multi-connection acceleration with XDM-inspired browser media detection (HLS, DASH, Bilibili/Meta split-track pairing, and `yt-dlp` + `ffmpeg` extraction) — with zero ads, zero telemetry, and no account required.

---

## Download & Install

### Linux (Linux Mint / Ubuntu / Debian)
- **APT Repository (recommended for easy upgrades):**
  ```bash
  echo "deb [arch=amd64 trusted=yes] https://raw.githubusercontent.com/mahabubaabir/nextdm/main/packaging/apt stable main" | sudo tee /etc/apt/sources.list.d/nextdm.list
  sudo apt update
  sudo apt install next-dm
  ```
- **Direct `.deb`:** [NextDM_0.2.6_amd64.deb](https://github.com/mahabubaabir/nextdm/releases/download/v0.2.6/NextDM_0.2.6_amd64.deb) (`sudo dpkg -i NextDM_0.2.6_amd64.deb`)

### Windows (10 / 11)
- **Setup Installer:** [NextDM_0.2.6_x64-setup.exe](https://github.com/mahabubaabir/nextdm/releases/download/v0.2.6/NextDM_0.2.6_x64-setup.exe)
- **Portable:** [NextDM_0.2.6_x64_portable.exe](https://github.com/mahabubaabir/nextdm/releases/download/v0.2.6/NextDM_0.2.6_x64_portable.exe)

All releases and notes: [GitHub Releases](https://github.com/mahabubaabir/nextdm/releases) · [Changelog](CHANGELOG.md)

---

## Browser Extension Setup

1. Open NextDM → **Options → Browser** and click **Register Native Messaging Host** (supports Chrome, Chromium, Brave, Edge, Vivaldi, Opera, and Firefox).
2. Install the companion extension:
   - **Mozilla Firefox:** [NextDM Integration on Firefox Add-ons](https://addons.mozilla.org/en-US/firefox/addon/nextdm-integration/)
   - **Chrome / Chromium / Brave / Edge / Vivaldi:** Open `chrome://extensions`, enable **Developer mode**, click **Load unpacked**, and select `~/.local/share/nextdm/browser-extension/chromium` (or download [nextdm-chromium-v0.2.6.zip](https://github.com/mahabubaabir/nextdm/raw/main/dist-chromium/nextdm-chromium-v0.2.6.zip)).
3. Click the extension icon on any video page to see the **Media on this page** list with 1-click downloads.

---

## Key Features

- **Segmented Acceleration:** Up to 32 parallel connections per download, resilient `408`/`429` + `Retry-After` retries, `200`/`416` single-stream fallback, and HTML error-page guards.
- **Universal Media Detection (XDM-inspired):**
  - **Bilibili & Meta split-track pairing:** Captures separate DASH `.m4s` video and audio streams directly from the browser (`bilivideo.com`, `fbcdn.net`, `cdninstagram.com`) and muxes them with `ffmpeg -c copy` — bypassing WAF blocks like Bilibili's HTTP 412.
  - **One-shot signed HLS capture:** Captures `#EXTM3U` playlists in-browser (`hls-hook.js` on Chromium, `filterResponseData` on Firefox) and rewrites relative segment URIs cleanly.
  - **Cookie jar & header forwarding:** Sends structured cookies (`--cookies` Netscape jar), `Referer`, `Origin`, and `User-Agent` to `yt-dlp`/`ffmpeg` while stripping hop-by-hop headers.
  - **Floating video badge:** Works inside iframes (`all_frames`) and Shadow DOM players (`<bwp-video>`), with **Compact** and **Full** styles.
- **Pre-Download Inspector & Category Routing:** Detects size, MIME type, filename (RFC 5987 `Content-Disposition`), and auto-sorts into category folders.
- **Themes & Tray Integration:** Classic Linux Mint, Dark, Liquid Glass, and Material 3 themes, system tray background mode, autostart, and atomic settings backup/restore.
- **100% Local & Private:** No tracking, no ads, no cloud services, and no intrusive in-app Update Manager.

---

## System Requirements

- **OS:** Linux Mint 21+, Ubuntu 22.04+, Debian 12+, or Windows 10/11.
- **Media helpers (optional, for site extraction & muxing):** `yt-dlp` and `ffmpeg` (`sudo apt install yt-dlp ffmpeg`), plus Node.js or Deno for YouTube JS challenges. NextDM also includes a 1-click **Install yt-dlp** button inside the Video dialog.

---

## Troubleshooting

- **New `.deb` installed, but old version still opens:** Check `which nextdm-desktop nextdm-host`. If old copies exist in `~/.local/bin/`, remove them so `/usr/bin/nextdm-desktop` runs and refreshes your browser manifests and extensions.
- **Reload extension after upgrading:** Reload the unpacked extension in `chrome://extensions` or reinstall from Firefox Add-ons after updating NextDM.
- **Bilibili HTTP 412:** Play the video in your browser and select the captured **Video+Audio** paired stream in the NextDM extension popup.

---

## Project Structure

```text
apps/desktop/          React + TypeScript UI and Tauri v2 shell
crates/engine/         Segmented HTTP download engine & SQLite store
crates/media/          yt-dlp + ffmpeg bridge, cookie jar & fallbacks
crates/browser-host/   Native messaging host (com.nextdm.host)
extensions/            Chromium & Firefox MV3 browser extensions
packaging/             APT repository & native-host manifests
docs/                  Screenshots & documentation
```

<details>
<summary><b>Building from Source</b></summary>

### Prerequisites
- Rust 1.85+ (`rustup`), Node.js 20+
- Linux system packages:
  ```bash
  sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev \
    libayatana-appindicator3-dev patchelf build-essential curl wget file
  ```

### Run Tests (pure Rust crates)
```bash
cargo test -p nextdm-browser-host -p nextdm-engine -p nextdm-media -- --skip test_yt_dlp_download_youtube_shorts_merges_cleanly
```

### Build Desktop `.deb`
```bash
cargo build --release -p nextdm-browser-host --bin nextdm-host
cp target/release/nextdm-host apps/desktop/src-tauri/bin/nextdm-host
cd apps/desktop
npm install
npm run tauri build -- --bundles deb
```
</details>

---

## License

Licensed under **GPL-3.0-or-later**. Created and maintained by **Marbor Tech by Mahabub H. Aabir**.
