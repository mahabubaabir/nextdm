# Building from Source

## Prerequisites
- Rust 1.85+ (`rustup`)
- Node.js 20+
- Linux system libraries:
  ```bash
  sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev \
    libayatana-appindicator3-dev patchelf build-essential curl wget file
  ```

## Run Tests
Pure-Rust crate tests (do not require `webkit2gtk`):
```bash
cargo test -p nextdm-browser-host -p nextdm-engine -p nextdm-media -- --skip test_yt_dlp_download_youtube_shorts_merges_cleanly
```

Frontend typecheck & build:
```bash
cd apps/desktop
npm install
npm run build
```

## Stage Extensions & Build `.deb`
```bash
rm -f apps/desktop/src-tauri/extensions/nextdm-chromium.zip apps/desktop/src-tauri/extensions/nextdm-firefox.xpi
(cd extensions/chromium && zip -r ../../apps/desktop/src-tauri/extensions/nextdm-chromium.zip ./*)
(cd extensions/firefox && zip -r ../../apps/desktop/src-tauri/extensions/nextdm-firefox.xpi ./*)

cargo build --release -p nextdm-browser-host --bin nextdm-host
cp target/release/nextdm-host apps/desktop/src-tauri/bin/nextdm-host

cd apps/desktop
npm run tauri build -- --bundles deb
```

## Releases
Pushing to `main` triggers GitHub Actions (`CI`, `Build Linux Release`, `Build Windows Release`), publishes release binaries, and updates `packaging/apt/`.
