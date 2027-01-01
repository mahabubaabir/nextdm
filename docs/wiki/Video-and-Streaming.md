# Video and Streaming

NextDM uses an **XDM-inspired** multi-layer media pipeline so it works reliably across modern streaming sites:

## 1. Split-Track CDN Pairing (Bilibili & Meta)
Sites like **Bilibili** (`bilivideo.com`, `bilivideo.cn`, `acgvideo.com`) and **Meta** (`fbcdn.net`, `cdninstagram.com`) serve separate video-only and audio-only DASH `.m4s` streams without a manifest.
- **Bilibili rule:** Matches `/upgcxcode/<id>/<id>/<cid>/<cid>-<n>-<track>.m4s` (`30200..30299` = audio). Strips `bytestart`/`byteend` params and pairs best video + audio (`mediaAudioUrl`).
- **Meta rule:** Matches `.fbcdn.net`/`.cdninstagram.com` requests with `bytestart`/`byteend` and base64 `efg=` JSON (`dash`, skipping ads).
- **Direct muxing:** When `mediaAudioUrl` is present, NextDM keeps the direct CDN URL and muxes video + audio straight to MP4 via `ffmpeg -c copy -movflags +faststart` — bypassing WAF blocks like Bilibili's `HTTP 412`.

## 2. One-Shot Signed HLS Capture
- **Chromium:** `hls-hook.js` (`world: "MAIN"`) passively clones `fetch`/`XHR` responses starting with `#EXTM3U` (up to 256 KB) and relays them via `hls-relay.js`.
- **Firefox:** Uses guarded `browser.webRequest.filterResponseData` to tee `#EXTM3U` bodies unchanged.
- **Backend:** Rewrites relative segment, `#EXT-X-KEY`, and `#EXT-X-MAP` URIs against the original manifest URL and downloads via `ffmpeg` with full captured headers.

## 3. `yt-dlp` + `ffmpeg` Extraction
- Uses a `0600` temporary Netscape `cookies.txt` file (deleted automatically on drop) instead of leaking raw `Cookie:` headers.
- **YouTube:** Tries cookie-free first, and automatically retries with cookies on age-restricted / bot-check / sign-in errors. Automatically configures `--js-runtimes` for `deno` or `node`.
- **Merge strategy:** Fast stream copy to MP4 first, falling back to AAC transcode in MP4, then MKV copy only when a container rejects a codec.
- **Strict hostname matching:** Exact domain/subdomain matching prevents false positives (e.g., `box.com` and `dropbox.com` are never treated as `x.com`).
