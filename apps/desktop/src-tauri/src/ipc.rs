//! Local IPC server used by the browser native-messaging host.

use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

#[cfg(unix)]
use nextdm_browser_host::ipc::socket_path;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};

#[cfg(windows)]
use nextdm_browser_host::ipc::WINDOWS_IPC_PORT;
#[cfg(windows)]
use tokio::net::{TcpListener, TcpStream};

use nextdm_browser_host::protocol::{CookieEntry, HostRequest, HostResponse};
use nextdm_engine::{DownloadSpec, Engine};
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{info, warn};

#[cfg(unix)]
pub fn spawn(app: AppHandle, engine: Engine) {
    let path = socket_path();
    tauri::async_runtime::spawn(async move {
        if let Some(parent) = path.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                warn!(%error, path = %parent.display(), "could not create IPC directory");
                return;
            }
        }

        if path.exists() {
            if UnixStream::connect(&path).await.is_ok() {
                info!(path = %path.display(), "IPC socket already served by another instance");
                return;
            }
            let _ = std::fs::remove_file(&path);
        }

        let listener = match UnixListener::bind(&path) {
            Ok(listener) => listener,
            Err(error) => {
                warn!(%error, path = %path.display(), "could not bind IPC socket");
                return;
            }
        };
        restrict_permissions(&path);
        info!(path = %path.display(), "browser integration listening");

        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let app = app.clone();
                    let engine = engine.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(error) = handle_unix(app, engine, stream).await {
                            warn!(%error, "browser IPC request failed");
                        }
                    });
                }
                Err(error) => {
                    warn!(%error, "browser IPC accept failed");
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        }
    });
}

#[cfg(windows)]
pub fn spawn(app: AppHandle, engine: Engine) {
    let addr = ("127.0.0.1", WINDOWS_IPC_PORT);
    tauri::async_runtime::spawn(async move {
        let listener = match TcpListener::bind(addr).await {
            Ok(listener) => listener,
            Err(error) => {
                warn!(%error, "could not bind IPC TCP socket on Windows");
                return;
            }
        };
        info!(
            "browser integration listening on 127.0.0.1:{}",
            WINDOWS_IPC_PORT
        );

        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let app = app.clone();
                    let engine = engine.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(error) = handle_tcp(app, engine, stream).await {
                            warn!(%error, "browser IPC request failed");
                        }
                    });
                }
                Err(error) => {
                    warn!(%error, "browser IPC accept failed");
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        }
    });
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(unix)]
async fn handle_unix(app: AppHandle, engine: Engine, stream: UnixStream) -> io::Result<()> {
    let (reader, writer) = stream.into_split();
    handle_connection_io(app, engine, reader, writer).await
}

#[cfg(windows)]
async fn handle_tcp(app: AppHandle, engine: Engine, stream: TcpStream) -> io::Result<()> {
    let (reader, writer) = stream.into_split();
    handle_connection_io(app, engine, reader, writer).await
}

async fn handle_connection_io<R, W>(
    app: AppHandle,
    engine: Engine,
    reader: R,
    mut writer: W,
) -> io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(reader);
    let mut line = String::new();

    let read = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "timed out reading request"))??;
    if read == 0 {
        return Ok(());
    }

    let response = match serde_json::from_str::<HostRequest>(line.trim()) {
        Ok(request) => dispatch(&app, &engine, request).await,
        Err(error) => HostResponse::error(format!("invalid request: {error}")),
    };

    let mut payload = serde_json::to_vec(&response).map_err(io::Error::other)?;
    payload.push(b'\n');
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

fn host_matches(host: &str, domain: &str) -> bool {
    let host = host.trim_end_matches('.');
    let domain = domain.trim_end_matches('.');
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn path_segment_starts_with(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn path_has_ext(path: &str, ext: &str) -> bool {
    path.ends_with(ext) || path.contains(&format!("{ext}/"))
}

fn has_manifest_path(path: &str) -> bool {
    path_has_ext(path, ".m3u8")
        || path_has_ext(path, ".mpd")
        || path_has_ext(path, ".f4m")
        || path.contains(".ism/")
}

fn is_scontent_host(host: &str) -> bool {
    host.starts_with("scontent") || host.contains(".scontent.") || host.contains(".scontent-")
}

fn is_vod_progressive_host(host: &str) -> bool {
    host.starts_with("vod-progressive") || host.contains(".vod-progressive")
}

fn is_twitch_live_channel_path(path: &str) -> bool {
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    let Some(first) = segments.next() else {
        return false;
    };
    if segments.next().is_some() {
        return false;
    }
    !matches!(
        first,
        "directory"
            | "downloads"
            | "settings"
            | "subscriptions"
            | "inventory"
            | "wallet"
            | "turbo"
            | "jobs"
            | "search"
            | "p"
            | "u"
            | "login"
            | "signup"
            | "moderator"
            | "popout"
    )
}

fn is_raw_media_stream_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url.trim()) else {
        return false;
    };
    let Some(host_raw) = parsed.host_str() else {
        return false;
    };
    let host = host_raw.to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();

    has_manifest_path(&path)
        || path_has_ext(&path, ".m4s")
        || (host_matches(&host, "googlevideo.com") && path.starts_with("/videoplayback"))
        || host_matches(&host, "bilivideo.com")
        || host_matches(&host, "bilivideo.cn")
        || host_matches(&host, "acgvideo.com")
        || (host_matches(&host, "hdslb.com") && path.contains(".m4s"))
        || host_matches(&host, "fbcdn.net")
        || is_scontent_host(&host)
        || host_matches(&host, "cdninstagram.com")
        || host_matches(&host, "tiktokcdn.com")
        || host_matches(&host, "v.redd.it")
        || host_matches(&host, "video.twimg.com")
        || host_matches(&host, "vimeocdn.com")
        || is_vod_progressive_host(&host)
        || path.contains("/vod-progressive")
}

fn is_media_site_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url.trim()) else {
        return false;
    };
    let Some(host_raw) = parsed.host_str() else {
        return false;
    };
    let host = host_raw.to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    let query = parsed.query().unwrap_or("").to_ascii_lowercase();

    if has_manifest_path(&path) {
        return true;
    }

    // YouTube
    if host_matches(&host, "youtube.com")
        || host_matches(&host, "music.youtube.com")
        || host_matches(&host, "youtube-nocookie.com")
    {
        return path_segment_starts_with(&path, "/watch")
            || path_segment_starts_with(&path, "/shorts")
            || path_segment_starts_with(&path, "/live")
            || path_segment_starts_with(&path, "/embed")
            || path_segment_starts_with(&path, "/clip")
            || path_segment_starts_with(&path, "/playlist");
    }
    if host_matches(&host, "youtu.be") {
        return path.len() > 1;
    }

    // Bilibili
    if host_matches(&host, "live.bilibili.com") {
        return path.len() > 1;
    }
    if host_matches(&host, "player.bilibili.com") {
        return true;
    }
    if host_matches(&host, "bilibili.com") {
        return path.starts_with("/video/")
            || path.starts_with("/bangumi/play/")
            || path.starts_with("/cheese/")
            || path.starts_with("/list/")
            || path.starts_with("/festival/");
    }
    if host_matches(&host, "b23.tv") || host_matches(&host, "bilibili.tv") {
        return path.len() > 1;
    }

    // Facebook
    if host_matches(&host, "facebook.com") {
        return path_segment_starts_with(&path, "/watch")
            || path_segment_starts_with(&path, "/reel")
            || path_segment_starts_with(&path, "/reels")
            || path_segment_starts_with(&path, "/videos")
            || path.contains("/videos/")
            || path.starts_with("/share/v/")
            || path.starts_with("/share/r/");
    }
    if host_matches(&host, "fb.watch") {
        return path.len() > 1;
    }

    // Instagram
    if host_matches(&host, "instagram.com") {
        return path_segment_starts_with(&path, "/reel")
            || path_segment_starts_with(&path, "/reels")
            || path.starts_with("/p/")
            || path.starts_with("/tv/")
            || path.starts_with("/stories/");
    }

    // TikTok
    if host_matches(&host, "tiktok.com") {
        return path.len() > 1;
    }

    // Twitter / X
    if host_matches(&host, "twitter.com") || host_matches(&host, "x.com") {
        return path.contains("/status/")
            || path.starts_with("/i/spaces/")
            || path.starts_with("/i/broadcasts/");
    }

    // Reddit
    if host_matches(&host, "reddit.com") {
        return path.contains("/comments/") || (path.starts_with("/r/") && path.contains("/s/"));
    }
    if host_matches(&host, "redd.it") {
        return path.len() > 1;
    }

    // Vimeo (covers player.vimeo.com too)
    if host_matches(&host, "vimeo.com") {
        return path.len() > 1;
    }

    // Dailymotion
    if host_matches(&host, "dailymotion.com") {
        return path_segment_starts_with(&path, "/video");
    }
    if host_matches(&host, "dai.ly") {
        return path.len() > 1;
    }

    // Twitch
    if host_matches(&host, "clips.twitch.tv") {
        return path.len() > 1;
    }
    if host_matches(&host, "twitch.tv") {
        return path.starts_with("/videos/")
            || path.contains("/clip/")
            || is_twitch_live_channel_path(&path);
    }

    // Other supported video/audio platforms
    if host_matches(&host, "kick.com")
        || host_matches(&host, "odysee.com")
        || host_matches(&host, "streamable.com")
        || host_matches(&host, "soundcloud.com")
        || host_matches(&host, "rumble.com")
        || host_matches(&host, "streamtape.com")
        || host_matches(&host, "loom.com")
        || host_matches(&host, "bitchute.com")
        || host_matches(&host, "vkvideo.ru")
    {
        return path.len() > 1;
    }

    if host_matches(&host, "wistia.com")
        || host_matches(&host, "wistia.net")
        || host_matches(&host, "jwplatform.com")
        || host_matches(&host, "kaltura.com")
    {
        return true;
    }

    if host_matches(&host, "vk.com") {
        return path.starts_with("/video")
            || path.starts_with("/clip")
            || query.contains("z=video")
            || query.contains("z=clip");
    }

    if host_matches(&host, "ok.ru") {
        return path.starts_with("/video")
            || path.starts_with("/live")
            || path.starts_with("/videoembed");
    }

    false
}

/// Prefer the video webpage URL when an extension captures a raw single-stream fragment
/// (e.g. `googlevideo.com/videoplayback`, `bilivideo.com/*.m4s`) from a platform page yt-dlp
/// handles natively, unless an inline `playlist_body` or paired `media_audio_url` split-track
/// (e.g. Bilibili / Meta DASH `.m4s` pair bypassing WAF HTTP 412) was captured.
fn normalize_media_url(
    url: &str,
    page_url: Option<&str>,
    referrer: Option<&str>,
    playlist_body: Option<&str>,
    media_audio_url: Option<&str>,
) -> String {
    if playlist_body.is_some_and(|body| !body.trim().is_empty())
        || media_audio_url.is_some_and(|audio| !audio.trim().is_empty())
    {
        return url.to_string();
    }
    if is_raw_media_stream_url(url) {
        for candidate in [page_url, referrer].into_iter().flatten() {
            let trimmed = candidate.trim();
            if !trimmed.is_empty()
                && is_media_site_url(trimmed)
                && !is_raw_media_stream_url(trimmed)
            {
                return trimmed.to_string();
            }
        }
    }
    url.to_string()
}

pub(crate) fn is_stripped_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.is_empty()
        || matches!(
            lower.as_str(),
            "host"
                | "connection"
                | "content-length"
                | "range"
                | "accept-encoding"
                | "transfer-encoding"
                | "content-type"
                | "content-encoding"
        )
        || lower.starts_with("if-")
        || lower.starts_with("proxy-")
}

/// Strip hop-by-hop headers and deduplicate header names case-insensitively.
pub(crate) fn merge_request_headers(
    headers: BTreeMap<String, String>,
    user_agent: Option<&str>,
    referrer: Option<&str>,
    cookies: Option<&str>,
) -> BTreeMap<String, String> {
    let mut deduped: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (name, value) in headers {
        let trimmed_name = name.trim();
        if is_stripped_header(trimmed_name) {
            continue;
        }
        let lower = trimmed_name.to_ascii_lowercase();
        deduped.insert(lower, (trimmed_name.to_string(), value));
    }
    if let Some(ua) = user_agent.map(str::trim).filter(|s| !s.is_empty()) {
        deduped.insert(
            "user-agent".to_string(),
            ("User-Agent".to_string(), ua.to_string()),
        );
    }
    if let Some(ref_val) = referrer.map(str::trim).filter(|s| !s.is_empty()) {
        deduped.insert(
            "referer".to_string(),
            ("Referer".to_string(), ref_val.to_string()),
        );
    }
    if let Some(cookie_val) = cookies.map(str::trim).filter(|s| !s.is_empty()) {
        deduped.insert(
            "cookie".to_string(),
            ("Cookie".to_string(), cookie_val.to_string()),
        );
    }
    deduped.into_values().collect()
}

fn remove_header_case_insensitive(
    headers: &mut BTreeMap<String, String>,
    target: &str,
) -> Option<String> {
    let target_lower = target.to_ascii_lowercase();
    let matching: Vec<String> = headers
        .keys()
        .filter(|k| k.to_ascii_lowercase() == target_lower)
        .cloned()
        .collect();
    let mut value = None;
    for key in matching {
        value = headers.remove(&key);
    }
    value
}

pub(crate) fn build_media_request_options(
    cookies: Option<String>,
    cookie_entries: Vec<CookieEntry>,
    referrer: Option<String>,
    user_agent: Option<String>,
    headers: BTreeMap<String, String>,
    media_audio_url: Option<String>,
    playlist_body: Option<String>,
    format_has_audio: Option<bool>,
) -> nextdm_media::MediaRequestOptions {
    let clean_headers = merge_request_headers(headers, None, None, None);
    let converted_cookies = cookie_entries
        .into_iter()
        .map(|entry| nextdm_media::MediaCookie {
            domain: entry.domain,
            path: entry.path,
            secure: entry.secure,
            http_only: entry.http_only,
            expiration_date: entry.expiration_date,
            name: entry.name,
            value: entry.value,
        })
        .collect();
    nextdm_media::MediaRequestOptions {
        cookies: cookies.filter(|s| !s.trim().is_empty()),
        cookie_entries: converted_cookies,
        referrer: referrer.filter(|s| !s.trim().is_empty()),
        user_agent: user_agent.filter(|s| !s.trim().is_empty()),
        headers: clean_headers,
        media_audio_url: media_audio_url.filter(|s| !s.trim().is_empty()),
        playlist_body: playlist_body.filter(|s| !s.trim().is_empty()),
        format_has_audio,
    }
}

async fn dispatch(app: &AppHandle, engine: &Engine, request: HostRequest) -> HostResponse {
    match request {
        HostRequest::Ping | HostRequest::GetConfig => {
            let badge_style = engine
                .setting("video_badge_style")
                .ok()
                .flatten()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_else(|| "compact".to_string());
            let mut res = HostResponse::ok();
            res.data = Some(serde_json::json!({
                "badgeStyle": badge_style
            }));
            res
        }
        HostRequest::GetVersion => HostResponse::ok().with_version(env!("CARGO_PKG_VERSION")),
        HostRequest::ShowWindow => {
            show_main(app);
            HostResponse::ok()
        }
        HostRequest::AddDownload {
            url,
            filename,
            referrer,
            cookies,
            cookie_entries,
            page_url,
            source_url,
            playlist_body,
            media_audio_url,
            user_agent,
            headers,
            is_media,
        } => {
            let clean_referrer = referrer.filter(|value| !value.trim().is_empty());
            let clean_page_url = page_url.filter(|value| !value.trim().is_empty());
            let clean_source_url = source_url.filter(|value| !value.trim().is_empty());
            let clean_playlist_body = playlist_body.filter(|value| !value.trim().is_empty());
            let clean_media_audio_url = media_audio_url.filter(|value| !value.trim().is_empty());
            let clean_cookies = cookies.filter(|value| !value.trim().is_empty());
            let clean_user_agent = user_agent.filter(|value| !value.trim().is_empty());
            let clean_headers = merge_request_headers(headers, None, None, None);

            if is_media || is_media_site_url(&url) {
                let target_url = normalize_media_url(
                    &url,
                    clean_page_url.as_deref(),
                    clean_referrer.as_deref(),
                    clean_playlist_body.as_deref(),
                    clean_media_audio_url.as_deref(),
                );
                let grab_id = uuid::Uuid::new_v4().to_string();
                let effective_referrer = clean_referrer.as_deref().or(clean_page_url.as_deref());
                info!(url = %target_url, raw_url = %url, grab_id = %grab_id, "intercepted media download URL, opening media dialog");
                show_main(app);
                crate::queue_media_grab(
                    app,
                    serde_json::json!({
                        "grabId": grab_id,
                        "url": target_url,
                        "title": filename,
                        "cookies": clean_cookies,
                        "cookieEntries": cookie_entries,
                        "referrer": effective_referrer,
                        "pageUrl": clean_page_url,
                        "sourceUrl": clean_source_url.as_deref().or(Some(url.as_str())),
                        "userAgent": clean_user_agent,
                        "headers": clean_headers,
                        "playlistBody": clean_playlist_body,
                        "mediaAudioUrl": clean_media_audio_url,
                    }),
                );
                return HostResponse::ok();
            }

            let err_url = url.clone();
            let mut spec = DownloadSpec::new(url);
            spec.file_name = filename.filter(|value| !value.trim().is_empty());
            spec.referrer = clean_referrer.or(clean_page_url);
            spec.cookies = clean_cookies;
            let mut merged_headers =
                merge_request_headers(clean_headers, clean_user_agent.as_deref(), None, None);
            if let Some(cookie_val) = remove_header_case_insensitive(&mut merged_headers, "cookie")
            {
                if spec.cookies.is_none() && !cookie_val.trim().is_empty() {
                    spec.cookies = Some(cookie_val);
                }
            }
            if let Some(ref_val) = remove_header_case_insensitive(&mut merged_headers, "referer") {
                if spec.referrer.is_none() && !ref_val.trim().is_empty() {
                    spec.referrer = Some(ref_val);
                }
            }
            spec.headers = merged_headers;

            match engine.add(spec).await {
                Ok(info) => {
                    info!(id = %info.id, file = %info.file_name, "browser download added");
                    show_main(app);
                    let _ = tauri::Emitter::emit(app, "browser://download_added", &info);
                    HostResponse::ok().with_download(info.id.to_string())
                }
                Err(error) => {
                    let error_msg = format!("failed to queue download: {error}");
                    let _ = tauri::Emitter::emit(
                        app,
                        "browser://download_error",
                        serde_json::json!({
                            "url": err_url,
                            "error": error_msg,
                        }),
                    );
                    HostResponse::error(error_msg)
                }
            }
        }
        HostRequest::ProbeMedia {
            url,
            referrer,
            cookies,
            user_agent,
            headers,
            cookie_entries,
        } => {
            let opts = build_media_request_options(
                cookies,
                cookie_entries,
                referrer,
                user_agent,
                headers,
                None,
                None,
                None,
            );
            match nextdm_media::ytdlp::probe_with_options(&url, &opts).await {
                Ok(info) => match serde_json::to_value(info) {
                    Ok(value) => HostResponse::ok().with_data(value),
                    Err(error) => HostResponse::error(error.to_string()),
                },
                Err(error) => HostResponse::error(error.to_string()),
            }
        }
    }
}

pub fn show_main(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    let _ = window.set_always_on_top(true);
    let _ = window.set_always_on_top(false);
    let _ = window.request_user_attention(Some(tauri::UserAttentionType::Critical));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_platform_referrer_over_raw_stream_chunk() {
        let chunk = "https://rr2---sn-nnpcq-q5jk.googlevideo.com/videoplayback?expire=123&itag=399";
        let page = "https://www.youtube.com/watch?v=DyODoiABQLM";
        assert_eq!(
            normalize_media_url(chunk, None, Some(page), None, None),
            page
        );

        let bili_chunk = "https://upos-sz-mirrorcos.bilivideo.com/upgcxcode/12/34.m4s?e=123";
        let bili_audio = "https://upos-sz-mirrorcos.bilivideo.com/upgcxcode/12/34-30280.m4s?e=123";
        let bili_page = "https://www.bilibili.com/video/BV1xx411c7mD";
        assert_eq!(
            normalize_media_url(bili_chunk, Some(bili_page), None, None, None),
            bili_page
        );
        assert_eq!(
            normalize_media_url(bili_chunk, Some(bili_page), None, None, Some(bili_audio)),
            bili_chunk
        );

        let hls = "https://cdn.example.com/course/master.m3u8";
        let course_page = "https://www.urbanforex.com/products/course/posts/123";
        assert_eq!(
            normalize_media_url(hls, Some(course_page), None, None, None),
            hls
        );

        let manifest_with_body = "https://upos-sz-mirrorcos.bilivideo.com/master.m3u8";
        assert_eq!(
            normalize_media_url(
                manifest_with_body,
                Some(bili_page),
                None,
                Some("#EXTM3U\n#EXT-X-ENDLIST"),
                None,
            ),
            manifest_with_body
        );
    }

    #[test]
    fn host_matching_avoids_substring_false_positives() {
        assert!(!is_media_site_url("https://box.com/status/12345"));
        assert!(!is_media_site_url("https://www.dropbox.com/status/12345"));
        assert!(!is_media_site_url("https://yandex.com/status/12345"));
        assert!(is_media_site_url("https://x.com/user/status/12345"));
        assert!(is_media_site_url("https://mobile.x.com/i/spaces/123"));
        assert!(is_media_site_url("https://twitter.com/i/broadcasts/123"));
    }

    #[test]
    fn recognizes_expanded_media_sites_and_streams() {
        assert!(is_media_site_url(
            "https://www.bilibili.com/bangumi/play/ep12345"
        ));
        assert!(is_media_site_url(
            "https://www.bilibili.com/cheese/play/ep1"
        ));
        assert!(is_media_site_url(
            "https://www.bilibili.com/list/watchlater"
        ));
        assert!(is_media_site_url("https://www.bilibili.com/festival/2025"));
        assert!(is_media_site_url("https://live.bilibili.com/12345"));
        assert!(is_media_site_url(
            "https://player.bilibili.com/player.html?bvid=BV1"
        ));
        assert!(is_media_site_url("https://b23.tv/abcdef"));
        assert!(is_media_site_url("https://www.bilibili.tv/en/video/123"));
        assert!(is_raw_media_stream_url(
            "https://upos-sz.bilivideo.com/upgcxcode/video.m4s"
        ));
        assert!(is_raw_media_stream_url(
            "https://cn-bj.bilivideo.cn/upgcxcode/video.m4s"
        ));
        assert!(is_raw_media_stream_url(
            "https://data.acgvideo.com/stream/part.flv"
        ));
        assert!(is_raw_media_stream_url(
            "https://i0.hdslb.com/bfs/video/seg1.m4s"
        ));
        assert!(is_raw_media_stream_url(
            "https://scontent.fxyz1-1.fna.fbcdn.net/v/t42/video.mp4"
        ));
        assert!(is_raw_media_stream_url(
            "https://scontent-iad3-1.cdninstagram.com/v/t50/reel.mp4"
        ));
        assert!(is_raw_media_stream_url(
            "https://vod-progressive-ak.vimeocdn.com/exp/video.mp4"
        ));
        assert!(is_media_site_url(
            "https://www.facebook.com/share/v/abc123/"
        ));
        assert!(is_media_site_url(
            "https://www.facebook.com/share/r/abc123/"
        ));
        assert!(is_media_site_url(
            "https://www.instagram.com/stories/user/12345/"
        ));
        assert!(is_media_site_url(
            "https://www.reddit.com/r/videos/s/AbCd123"
        ));
        assert!(is_media_site_url("https://music.youtube.com/watch?v=abc"));
        assert!(is_media_site_url(
            "https://www.youtube-nocookie.com/embed/abc"
        ));
        assert!(is_media_site_url("https://www.youtube.com/clip/Ugkx123"));
        assert!(is_media_site_url(
            "https://www.youtube.com/playlist?list=PL123"
        ));
        assert!(is_media_site_url("https://www.twitch.tv/shroud"));
        assert!(!is_media_site_url("https://www.twitch.tv/directory"));
        assert!(is_media_site_url("https://kick.com/streamer"));
        assert!(is_media_site_url("https://odysee.com/@channel:1/video:2"));
        assert!(is_media_site_url("https://streamable.com/abc123"));
        assert!(is_media_site_url("https://vk.com/video-12345_67890"));
        assert!(is_media_site_url("https://ok.ru/video/123456"));
    }

    #[test]
    fn deduplicates_and_strips_hop_by_hop_headers() {
        let mut raw = BTreeMap::new();
        raw.insert("Host".to_string(), "example.com".to_string());
        raw.insert("Connection".to_string(), "keep-alive".to_string());
        raw.insert("Content-Length".to_string(), "123".to_string());
        raw.insert("Range".to_string(), "bytes=0-10".to_string());
        raw.insert("If-Modified-Since".to_string(), "Wed".to_string());
        raw.insert("Proxy-Authorization".to_string(), "Basic x".to_string());
        raw.insert("Accept-Encoding".to_string(), "gzip".to_string());
        raw.insert("Transfer-Encoding".to_string(), "chunked".to_string());
        raw.insert("Content-Type".to_string(), "video/mp4".to_string());
        raw.insert("Content-Encoding".to_string(), "br".to_string());
        raw.insert("user-agent".to_string(), "OldUA/1.0".to_string());
        raw.insert("Origin".to_string(), "https://example.com".to_string());

        let merged = merge_request_headers(
            raw,
            Some("NewUA/2.0"),
            Some("https://example.com/page"),
            Some("sid=1"),
        );
        assert_eq!(merged.len(), 4);
        assert_eq!(
            merged.get("User-Agent").map(String::as_str),
            Some("NewUA/2.0")
        );
        assert!(!merged.contains_key("user-agent"));
        assert_eq!(
            merged.get("Referer").map(String::as_str),
            Some("https://example.com/page")
        );
        assert_eq!(merged.get("Cookie").map(String::as_str), Some("sid=1"));
        assert_eq!(
            merged.get("Origin").map(String::as_str),
            Some("https://example.com")
        );
    }
}
