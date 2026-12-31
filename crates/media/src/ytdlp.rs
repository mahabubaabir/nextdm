//! Async bridge to the optional `yt-dlp` and `ffmpeg` sidecars.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::{
    MediaFormat, MediaInfo, MediaRequestOptions, base_domain, configure_command_async,
    extract_url_host, extract_url_path, extract_url_scheme, ffmpeg_path, host_matches,
    is_ip_literal, resolve_url, yt_dlp_path,
};

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("yt-dlp is not installed (install it with your package manager or set NEXTDM_YTDLP)")]
    Missing,
    #[error("yt-dlp failed: {0}")]
    Failed(String),
    #[error("download cancelled")]
    Cancelled,
    #[error("could not parse yt-dlp output: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

type Result<T> = std::result::Result<T, MediaError>;

enum AttemptError {
    Missing,
    Failed(String),
    Cancelled,
    Io(std::io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MergeMode {
    Mp4Copy,
    Mp4Transcode,
    MkvCopy,
}

#[derive(Debug, Deserialize)]
struct RawInfo {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    webpage_url: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    thumbnail: Option<String>,
    #[serde(default)]
    uploader: Option<String>,
    #[serde(default)]
    extractor: Option<String>,
    #[serde(default)]
    formats: Vec<RawFormat>,
    #[serde(default)]
    entries: Vec<RawInfo>,
    #[serde(default)]
    format_id: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    ext: Option<String>,
    #[serde(default)]
    vcodec: Option<String>,
    #[serde(default)]
    acodec: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    fps: Option<f32>,
    #[serde(default)]
    filesize: Option<u64>,
    #[serde(default)]
    filesize_approx: Option<u64>,
    #[serde(default)]
    tbr: Option<f64>,
    #[serde(default)]
    format_note: Option<String>,
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawFormat {
    format_id: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    ext: Option<String>,
    #[serde(default)]
    vcodec: Option<String>,
    #[serde(default)]
    acodec: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    fps: Option<f32>,
    #[serde(default)]
    filesize: Option<u64>,
    #[serde(default)]
    filesize_approx: Option<u64>,
    #[serde(default)]
    tbr: Option<f64>,
    #[serde(default)]
    format_note: Option<String>,
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
}

struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn create_temp_file(
    prefix: &str,
    ext: &str,
    contents: &str,
    restrict_mode: bool,
) -> std::io::Result<TempFileGuard> {
    let path = std::env::temp_dir().join(format!("{prefix}-{}.{ext}", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if restrict_mode {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = restrict_mode;
    let mut file = options.open(&path)?;
    if let Err(err) = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.flush())
    {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(err);
    }
    Ok(TempFileGuard { path })
}

fn has_control_or_tab(value: &str) -> bool {
    value
        .chars()
        .any(|c| matches!(c, '\t' | '\r' | '\n' | '\0'))
}

fn has_header_linebreak(value: &str) -> bool {
    value.chars().any(|c| matches!(c, '\r' | '\n' | '\0'))
}

fn is_youtube_url(url: &str) -> bool {
    let Some(host) = extract_url_host(url) else {
        return false;
    };
    host_matches(&host, "youtube.com")
        || host_matches(&host, "youtu.be")
        || host_matches(&host, "youtube-nocookie.com")
        || host_matches(&host, "music.youtube.com")
}

fn is_bilibili_host(host: &str) -> bool {
    host_matches(host, "bilibili.com")
        || host_matches(host, "b23.tv")
        || host_matches(host, "bilibili.tv")
        || host_matches(host, "bilivideo.com")
        || host_matches(host, "bilivideo.cn")
        || host_matches(host, "acgvideo.com")
}

fn is_bilibili_request(url: &str, referrer: Option<&str>) -> bool {
    extract_url_host(url).is_some_and(|h| is_bilibili_host(&h))
        || referrer
            .and_then(extract_url_host)
            .is_some_and(|h| is_bilibili_host(&h))
}

fn is_manifest_url(url: &str) -> bool {
    let path = extract_url_path(url).to_ascii_lowercase();
    path.ends_with(".m3u8") || path.ends_with(".mpd")
}

fn is_direct_video_url(url: &str) -> bool {
    let path = extract_url_path(url).to_ascii_lowercase();
    [
        ".m3u8", ".mpd", ".mp4", ".m4s", ".webm", ".mkv", ".mov", ".ts", ".flv", ".m4a", ".aac",
        ".mp3", ".opus", ".ogg",
    ]
    .iter()
    .any(|ext| path.ends_with(ext))
}

fn is_direct_cdn_url(url: &str) -> bool {
    is_direct_video_url(url)
        || extract_url_host(url).is_some_and(|host| {
            host_matches(&host, "bilivideo.com")
                || host_matches(&host, "bilivideo.cn")
                || host_matches(&host, "acgvideo.com")
        })
}

fn build_netscape_cookies(url: &str, opts: &MediaRequestOptions) -> Option<String> {
    let mut lines = String::from("# Netscape HTTP Cookie File\n# Generated by NextDM\n\n");
    let mut count = 0usize;

    if !opts.cookie_entries.is_empty() {
        for entry in &opts.cookie_entries {
            if has_control_or_tab(&entry.domain)
                || has_control_or_tab(&entry.path)
                || has_control_or_tab(&entry.name)
                || has_control_or_tab(&entry.value)
            {
                continue;
            }
            let domain = entry.domain.trim();
            let name = entry.name.trim();
            if domain.is_empty() || name.is_empty() {
                continue;
            }
            let include_subdomains = if domain.starts_with('.') {
                "TRUE"
            } else {
                "FALSE"
            };
            let path = if entry.path.trim().is_empty() {
                "/"
            } else {
                entry.path.trim()
            };
            let secure = if entry.secure { "TRUE" } else { "FALSE" };
            let expiry = match entry.expiration_date {
                Some(exp) if exp.is_finite() && exp > 0.0 => (exp.floor() as i64).to_string(),
                _ => "0".to_string(),
            };
            lines.push_str(&format!(
                "{domain}\t{include_subdomains}\t{path}\t{secure}\t{expiry}\t{name}\t{}\n",
                entry.value
            ));
            count += 1;
        }
    }

    if count == 0 {
        if let Some(raw_cookies) = opts.cookies.as_deref() {
            let mut domains: Vec<(String, &'static str)> = Vec::new();
            for candidate_url in [Some(url), opts.referrer.as_deref()] {
                if let Some(host) = candidate_url.and_then(extract_url_host) {
                    let entry =
                        if is_ip_literal(&host) || host == "localhost" || !host.contains('.') {
                            (host, "FALSE")
                        } else {
                            (format!(".{}", base_domain(&host)), "TRUE")
                        };
                    if !domains.contains(&entry) {
                        domains.push(entry);
                    }
                }
            }

            if !domains.is_empty() {
                for pair in raw_cookies.split(';') {
                    let Some((raw_name, raw_val)) = pair.split_once('=') else {
                        continue;
                    };
                    if has_control_or_tab(raw_name) || has_control_or_tab(raw_val) {
                        continue;
                    }
                    let name = raw_name.trim();
                    let val = raw_val.trim();
                    if name.is_empty() || name.contains(' ') {
                        continue;
                    }
                    for (domain, include_subdomains) in &domains {
                        lines.push_str(&format!(
                            "{domain}\t{include_subdomains}\t/\tFALSE\t0\t{name}\t{val}\n"
                        ));
                        count += 1;
                    }
                }
            }
        }
    }

    (count > 0).then_some(lines)
}

fn create_cookie_file(url: &str, opts: &MediaRequestOptions) -> Option<TempFileGuard> {
    let contents = build_netscape_cookies(url, opts)?;
    create_temp_file("nextdm-cookies", "txt", &contents, true).ok()
}

fn build_cookie_header_for_url(url: &str, opts: &MediaRequestOptions) -> Option<String> {
    if !opts.cookie_entries.is_empty() {
        let host = extract_url_host(url)?;
        let is_https = extract_url_scheme(url).as_deref() == Some("https");
        let mut pairs = Vec::new();
        for entry in &opts.cookie_entries {
            if has_control_or_tab(&entry.name)
                || has_control_or_tab(&entry.value)
                || entry.name.contains(';')
                || entry.value.contains(';')
            {
                continue;
            }
            let name = entry.name.trim();
            if name.is_empty() || !host_matches(&host, &entry.domain) {
                continue;
            }
            if entry.secure && !is_https {
                continue;
            }
            pairs.push(format!("{name}={}", entry.value));
        }
        if !pairs.is_empty() {
            return Some(pairs.join("; "));
        }
        return None;
    }

    let raw = opts.cookies.as_deref()?;
    let mut pairs = Vec::new();
    for pair in raw.split(';') {
        let Some((raw_name, raw_val)) = pair.split_once('=') else {
            continue;
        };
        if has_control_or_tab(raw_name) || has_control_or_tab(raw_val) {
            continue;
        }
        let name = raw_name.trim();
        let val = raw_val.trim();
        if !name.is_empty() && !name.contains(' ') {
            pairs.push(format!("{name}={val}"));
        }
    }
    (!pairs.is_empty()).then(|| pairs.join("; "))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SanitizedHeaders {
    referer: Option<String>,
    user_agent: Option<String>,
    headers: Vec<(String, String)>,
}

fn is_forbidden_header(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "host"
            | "cookie"
            | "range"
            | "accept-encoding"
            | "content-length"
            | "content-type"
            | "content-encoding"
            | "transfer-encoding"
            | "connection"
            | "expect"
            | "te"
            | "upgrade"
    ) || lower_name.starts_with("if-")
        || lower_name.starts_with("proxy-")
}

fn sanitize_header_value(raw: Option<&str>) -> Option<String> {
    let val = raw?.trim();
    if val.is_empty() || has_header_linebreak(val) {
        return None;
    }
    Some(val.to_string())
}

fn sanitize_headers(url: &str, opts: &MediaRequestOptions) -> SanitizedHeaders {
    let mut referer = sanitize_header_value(opts.referrer.as_deref());
    let mut user_agent = sanitize_header_value(opts.user_agent.as_deref());
    let mut seen: HashSet<String> = HashSet::new();
    let mut headers: Vec<(String, String)> = Vec::new();

    for (raw_name, raw_value) in &opts.headers {
        let name = raw_name.trim();
        if name.is_empty() || name.contains(':') || has_header_linebreak(name) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let Some(value) = sanitize_header_value(Some(raw_value.as_str())) else {
            continue;
        };

        if lower == "referer" {
            if referer.is_none() {
                referer = Some(value);
            }
            continue;
        }
        if lower == "user-agent" {
            if user_agent.is_none() {
                user_agent = Some(value);
            }
            continue;
        }
        if is_forbidden_header(&lower) || !seen.insert(lower) {
            continue;
        }
        headers.push((name.to_string(), value));
    }

    if is_bilibili_request(url, referer.as_deref()) {
        if referer.is_none() {
            referer = Some("https://www.bilibili.com/".to_string());
        }
        if seen.insert("origin".to_string()) {
            headers.push(("Origin".to_string(), "https://www.bilibili.com".to_string()));
        }
    }

    SanitizedHeaders {
        referer,
        user_agent,
        headers,
    }
}

fn apply_ytdlp_headers(cmd: &mut Command, headers: &SanitizedHeaders) {
    if let Some(ref referer) = headers.referer {
        cmd.arg("--referer").arg(referer);
    }
    if let Some(ref user_agent) = headers.user_agent {
        cmd.arg("--user-agent").arg(user_agent);
    }
    for (name, value) in &headers.headers {
        // Defense in depth: never forward raw Cookie via --add-header.
        if name.eq_ignore_ascii_case("cookie") {
            continue;
        }
        cmd.arg("--add-header").arg(format!("{name}: {value}"));
    }
}

fn format_ffmpeg_headers(
    url: &str,
    opts: &MediaRequestOptions,
    headers: &SanitizedHeaders,
) -> Option<String> {
    let mut out = String::new();
    if let Some(ref referer) = headers.referer {
        out.push_str(&format!("Referer: {referer}\r\n"));
    }
    if let Some(ref user_agent) = headers.user_agent {
        out.push_str(&format!("User-Agent: {user_agent}\r\n"));
    }
    for (name, value) in &headers.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(cookie) = build_cookie_header_for_url(url, opts) {
        out.push_str(&format!("Cookie: {cookie}\r\n"));
    }
    (!out.is_empty()).then_some(out)
}

fn needs_youtube_cookies(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    [
        "confirm you're not a bot",
        "confirm you\u{2019}re not a bot",
        "not a bot",
        "sign in",
        "age-restricted",
        "confirm your age",
        "verify your age",
        "private video",
        "members-only",
        "members only",
        "join this channel",
        "login required",
        "log in",
        "cookies",
        "authentication",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_container_compat_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    [
        "could not find tag",
        "not currently supported in container",
        "invalid data",
        "remux",
        "codec not supported",
        "error initializing output stream",
        "could not write header",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || (lower.contains("opus") && lower.contains("mp4"))
}

fn clean_ytdlp_error(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty() && !l.starts_with("Deprecated Feature:") && !l.starts_with("WARNING:")
        })
        .collect();

    let message = if lines.is_empty() {
        tail(stderr, 1200)
    } else {
        tail(&lines.join("\n"), 1200)
    };

    let lower = stderr.to_ascii_lowercase();
    if lower.contains("yt-dlp-ejs") {
        format!(
            "{message}\nThe selected yt-dlp installation is missing its YouTube challenge scripts. Update to the official standalone yt-dlp binary or install the matching yt-dlp-ejs package."
        )
    } else if [
        "javascript runtime",
        "js runtime",
        "no supported javascript",
        "n challenge",
        "challenge solving failed",
        "signature solving failed",
        "only images are available",
        "ejs",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        format!(
            "{message}\nYouTube extraction may need a recent official yt-dlp binary with JS challenge scripts and Deno or Node.js installed. Update yt-dlp (and install Deno or Node.js) and try again."
        )
    } else if lower.contains("bilibili")
        && (lower.contains("412") || lower.contains("precondition failed"))
    {
        format!(
            "{message}\nBilibili blocked automated page extraction (HTTP 412 WAF). Play the video in your browser and select the captured split-track stream from the NextDM extension popup (or retry with browser cookies)."
        )
    } else {
        message
    }
}

fn direct_title_from_url(url: &str) -> String {
    let path = extract_url_path(url);
    if let Some(file_name) = path.rsplit('/').next().filter(|s| !s.is_empty()) {
        let stem = match file_name.rfind('.') {
            Some(idx) if idx > 0 => &file_name[..idx],
            _ => file_name,
        };
        let sanitized = sanitize_stem(stem);
        if sanitized != "media" {
            return sanitized;
        }
    }
    extract_url_host(url)
        .map(|h| sanitize_stem(&h))
        .unwrap_or_else(|| "media".to_string())
}

fn synthesize_direct_media_info(url: &str, opts: &MediaRequestOptions) -> MediaInfo {
    let has_audio_pair = opts
        .media_audio_url
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_playlist_body = opts
        .playlist_body
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let is_hls = has_playlist_body
        || extract_url_path(url)
            .to_ascii_lowercase()
            .ends_with(".m3u8");
    let label = if has_audio_pair {
        "Direct Stream (Video + Audio) · MP4"
    } else if is_hls {
        "Direct HLS Stream · MP4"
    } else {
        "Direct Stream · MP4"
    };
    MediaInfo {
        title: direct_title_from_url(url),
        webpage_url: url.to_string(),
        duration: None,
        thumbnail: None,
        uploader: None,
        extractor: "direct".to_string(),
        formats: vec![MediaFormat {
            format_id: "direct".to_string(),
            label: label.to_string(),
            extension: "mp4".to_string(),
            kind: "video".to_string(),
            width: None,
            height: None,
            fps: None,
            filesize: None,
            bitrate: None,
            has_audio: true,
        }],
    }
}

fn codec_score(label: &str) -> u8 {
    if label.contains("(H.264)") {
        4
    } else if label.contains("(VP9)") {
        3
    } else if label.contains("(HEVC)") {
        2
    } else if label.contains("(AV1)") {
        1
    } else {
        2
    }
}

fn parse_media_info(mut raw: RawInfo, fallback_url: &str) -> MediaInfo {
    while raw.formats.is_empty() && raw.url.is_none() && !raw.entries.is_empty() {
        let mut entry = raw.entries.remove(0);
        if entry.title.is_none() {
            entry.title = raw.title.take();
        }
        if entry.webpage_url.is_none() {
            entry.webpage_url = raw.webpage_url.take();
        }
        if entry.duration.is_none() {
            entry.duration = raw.duration.take();
        }
        if entry.thumbnail.is_none() {
            entry.thumbnail = raw.thumbnail.take();
        }
        if entry.uploader.is_none() {
            entry.uploader = raw.uploader.take();
        }
        if entry.extractor.is_none() {
            entry.extractor = raw.extractor.take();
        }
        raw = entry;
    }

    let title = raw.title.unwrap_or_else(|| "media".to_string());
    let webpage_url = raw.webpage_url.unwrap_or_else(|| fallback_url.to_string());
    let extractor = raw.extractor.unwrap_or_else(|| "generic".to_string());

    let mut raw_formats = raw.formats;
    if raw_formats.is_empty() && raw.url.is_some() {
        raw_formats.push(RawFormat {
            format_id: raw.format_id.unwrap_or_else(|| "direct".to_string()),
            url: raw.url,
            ext: raw.ext,
            vcodec: raw.vcodec,
            acodec: raw.acodec,
            width: raw.width,
            height: raw.height,
            fps: raw.fps,
            filesize: raw.filesize,
            filesize_approx: raw.filesize_approx,
            tbr: raw.tbr,
            format_note: raw.format_note,
            resolution: raw.resolution,
            protocol: raw.protocol,
        });
    }

    let mut formats = Vec::new();
    for format in raw_formats {
        let ext = format.ext.unwrap_or_else(|| "mp4".to_string());
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(ext_lower.as_str(), "mhtml" | "none") {
            continue;
        }

        let protocol_lower = format
            .protocol
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let fmt_url_lower = format.url.as_deref().unwrap_or("").to_ascii_lowercase();
        let is_segmented_or_manifest = ext_lower == "m4s"
            || fmt_url_lower.contains(".m4s")
            || protocol_lower.contains("dash")
            || protocol_lower.contains("m3u8")
            || protocol_lower.contains("hls");

        let is_video_container = matches!(
            ext_lower.as_str(),
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "flv" | "3gp" | "ts" | "m4s"
        );
        let is_audio_container = matches!(
            ext_lower.as_str(),
            "m4a" | "mp3" | "opus" | "ogg" | "aac" | "wav" | "flac"
        );
        let is_progressive_container = !is_segmented_or_manifest
            && matches!(
                ext_lower.as_str(),
                "mp4"
                    | "mkv"
                    | "webm"
                    | "mov"
                    | "avi"
                    | "flv"
                    | "3gp"
                    | "m4a"
                    | "mp3"
                    | "opus"
                    | "ogg"
                    | "aac"
                    | "wav"
                    | "flac"
            );

        let vcodec_str = format.vcodec.as_deref().unwrap_or("").trim();
        let acodec_str = format.acodec.as_deref().unwrap_or("").trim();

        let has_video = if vcodec_str.eq_ignore_ascii_case("none") {
            false
        } else if !vcodec_str.is_empty() {
            true
        } else {
            is_video_container || (!is_audio_container && format.height.unwrap_or(0) > 0)
        };

        let has_audio = if acodec_str.eq_ignore_ascii_case("none") {
            false
        } else if !acodec_str.is_empty() {
            true
        } else {
            vcodec_str.is_empty() && is_progressive_container
        };

        if !has_video && !has_audio {
            continue;
        }

        let mut height = format.height.unwrap_or(0);
        if height == 0 {
            if format.format_id == "hd" {
                height = 720;
            } else if format.format_id == "sd" {
                height = 360;
            } else if let Some(res) = &format.resolution {
                if let Some((_, h_str)) = res.split_once('x') {
                    if let Ok(h) = h_str.trim().parse::<u32>() {
                        height = h;
                    }
                }
            } else if let Some(note) = &format.format_note {
                if let Some(h_str) = note.strip_suffix('p') {
                    if let Ok(h) = h_str.parse::<u32>() {
                        height = h;
                    }
                }
            }
        }

        let vcodec_lower = vcodec_str.to_ascii_lowercase();
        let video_codec_name = if vcodec_lower.starts_with("avc1") || vcodec_lower.contains("h264")
        {
            "H.264"
        } else if vcodec_lower.starts_with("av01") || vcodec_lower.contains("av1") {
            "AV1"
        } else if vcodec_lower.starts_with("vp09") || vcodec_lower.contains("vp9") {
            "VP9"
        } else if vcodec_lower.starts_with("hev1")
            || vcodec_lower.starts_with("hvc1")
            || vcodec_lower.contains("h265")
            || vcodec_lower.contains("hevc")
        {
            "HEVC"
        } else {
            ""
        };

        let acodec_lower = acodec_str.to_ascii_lowercase();
        let audio_codec_name = if acodec_lower.starts_with("mp4a") || acodec_lower.contains("aac") {
            "AAC"
        } else if acodec_lower.contains("opus") {
            "Opus"
        } else if acodec_lower.contains("mp3") {
            "MP3"
        } else if acodec_lower.contains("vorbis") {
            "Vorbis"
        } else if acodec_lower.contains("flac") {
            "FLAC"
        } else {
            ""
        };

        let kind = if has_video { "video" } else { "audio" };
        let base_label = match (
            has_video,
            height,
            format.format_id.as_str(),
            &format.format_note,
        ) {
            (true, _, "hd", _) => "HD 720p".to_string(),
            (true, _, "sd", _) => "SD 360p".to_string(),
            (true, 2160, _, _) => "2160p 4K".to_string(),
            (true, 1440, _, _) => "1440p 2K".to_string(),
            (true, 1080, _, _) => "1080p Full HD".to_string(),
            (true, 720, _, _) => "720p HD".to_string(),
            (true, h, _, _) if h > 0 => format!("{h}p"),
            (true, _, _, Some(note)) if !note.trim().is_empty() => note.clone(),
            (true, _, _, _) => "Video".to_string(),
            (false, _, _, Some(note)) if !note.trim().is_empty() => format!("Audio · {note}"),
            (false, _, _, _) => "Audio".to_string(),
        };

        let label = if has_video {
            if !video_codec_name.is_empty() {
                format!("{base_label} ({video_codec_name}) · {}", ext.to_uppercase())
            } else {
                format!("{base_label} · {}", ext.to_uppercase())
            }
        } else if !audio_codec_name.is_empty() {
            format!("Audio ({audio_codec_name}) · {}", ext.to_uppercase())
        } else {
            format!("{base_label} · {}", ext.to_uppercase())
        };

        let bitrate = format.tbr.map(|tbr| (tbr * 1000.0) as u64);
        let filesize = format.filesize.or(format.filesize_approx);
        formats.push(MediaFormat {
            format_id: format.format_id,
            label,
            extension: ext,
            kind: kind.to_string(),
            width: format.width,
            height: if height > 0 {
                Some(height)
            } else {
                format.height
            },
            fps: format.fps,
            filesize,
            bitrate,
            has_audio,
        });
    }

    formats.sort_by(|a, b| {
        // 1. Video before audio
        match (a.kind.as_str(), b.kind.as_str()) {
            ("video", "audio") => return std::cmp::Ordering::Less,
            ("audio", "video") => return std::cmp::Ordering::Greater,
            _ => {}
        }

        if a.kind == "video" {
            // 2. Resolution (height) descending
            let h_a = a.height.unwrap_or(0);
            let h_b = b.height.unwrap_or(0);
            if h_a != h_b {
                return h_b.cmp(&h_a);
            }

            // 3. Codec preference: H.264 > VP9 > HEVC > other > AV1
            let score_a = codec_score(&a.label);
            let score_b = codec_score(&b.label);
            if score_a != score_b {
                return score_b.cmp(&score_a);
            }

            // 4. Combined audio+video stream over video-only
            if a.has_audio != b.has_audio {
                return b.has_audio.cmp(&a.has_audio);
            }

            // 5. Bitrate descending
            b.bitrate.unwrap_or(0).cmp(&a.bitrate.unwrap_or(0))
        } else {
            // For audio: AAC first, then bitrate
            let aac_a = a.label.contains("AAC") || a.extension.eq_ignore_ascii_case("m4a");
            let aac_b = b.label.contains("AAC") || b.extension.eq_ignore_ascii_case("m4a");
            if aac_a != aac_b {
                return aac_b.cmp(&aac_a);
            }
            b.bitrate.unwrap_or(0).cmp(&a.bitrate.unwrap_or(0))
        }
    });

    // Deduplicate ALL duplicates while preserving sort order (not just adjacent ones).
    let mut seen_formats = HashSet::new();
    formats.retain(|f| {
        seen_formats.insert((f.format_id.clone(), f.extension.clone(), f.kind.clone()))
    });
    formats.truncate(80);

    MediaInfo {
        title,
        webpage_url,
        duration: raw.duration,
        thumbnail: raw.thumbnail,
        uploader: raw.uploader,
        formats,
        extractor,
    }
}

async fn run_ytdlp_probe_attempt(
    url: &str,
    headers: &SanitizedHeaders,
    cookie_path: Option<&Path>,
) -> std::result::Result<Vec<u8>, AttemptError> {
    let mut cmd = Command::new(yt_dlp_path());
    configure_command_async(&mut cmd).await;
    cmd.args(["-J", "--no-playlist", "--no-warnings", "--skip-download"]);
    apply_ytdlp_headers(&mut cmd, headers);
    if let Some(cookies) = cookie_path {
        cmd.arg("--cookies").arg(cookies);
    }
    cmd.arg(url).stdin(Stdio::null());

    let output = cmd.output().await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AttemptError::Missing
        } else {
            AttemptError::Io(error)
        }
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        return Err(AttemptError::Failed(stderr));
    }
    Ok(output.stdout)
}

/// Ask yt-dlp for metadata and a flat list of downloadable formats.
pub async fn probe(url: &str, cookies: Option<&str>) -> Result<MediaInfo> {
    let opts = MediaRequestOptions {
        cookies: cookies.map(str::to_string),
        ..Default::default()
    };
    probe_with_options(url, &opts).await
}

/// Ask yt-dlp for metadata using structured cookies, headers, and stream fallbacks.
pub async fn probe_with_options(url: &str, opts: &MediaRequestOptions) -> Result<MediaInfo> {
    let clean_url = url.trim();

    // Avoid re-fetching one-shot signed HLS playlists or direct split-track CDN pairs during probing.
    if opts
        .playlist_body
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || (is_direct_cdn_url(clean_url)
            && opts
                .media_audio_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()))
    {
        return Ok(synthesize_direct_media_info(clean_url, opts));
    }

    let headers = sanitize_headers(clean_url, opts);
    let cookie_file = create_cookie_file(clean_url, opts);
    let can_synthesize_fallback = is_manifest_url(clean_url)
        || opts
            .media_audio_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

    let youtube = is_youtube_url(clean_url);
    let first_cookie_path = if youtube {
        None
    } else {
        cookie_file.as_ref().map(TempFileGuard::path)
    };

    let stdout_result = match run_ytdlp_probe_attempt(clean_url, &headers, first_cookie_path).await
    {
        Ok(bytes) => Ok(bytes),
        Err(AttemptError::Failed(stderr))
            if youtube && cookie_file.is_some() && needs_youtube_cookies(&stderr) =>
        {
            let retry_cookies = cookie_file.as_ref().map(TempFileGuard::path);
            run_ytdlp_probe_attempt(clean_url, &headers, retry_cookies).await
        }
        Err(other) => Err(other),
    };

    let stdout = match stdout_result {
        Ok(bytes) => bytes,
        Err(AttemptError::Missing) => {
            if can_synthesize_fallback {
                return Ok(synthesize_direct_media_info(clean_url, opts));
            }
            return Err(MediaError::Missing);
        }
        Err(AttemptError::Failed(stderr)) => {
            if can_synthesize_fallback {
                return Ok(synthesize_direct_media_info(clean_url, opts));
            }
            return Err(MediaError::Failed(clean_ytdlp_error(&stderr)));
        }
        Err(AttemptError::Io(err)) => {
            if can_synthesize_fallback {
                return Ok(synthesize_direct_media_info(clean_url, opts));
            }
            return Err(MediaError::Io(err));
        }
        Err(AttemptError::Cancelled) => return Err(MediaError::Cancelled),
    };

    let raw: RawInfo = serde_json::from_slice(&stdout)?;
    Ok(parse_media_info(raw, clean_url))
}

/// Download a media URL with yt-dlp and return the produced file.
///
/// `format_id` selects a specific format. When the chooser picks a video-only
/// stream, yt-dlp merges it with the best audio track.
pub async fn download(
    url: &str,
    format_id: Option<&str>,
    output_dir: &Path,
    file_stem: Option<&str>,
) -> Result<PathBuf> {
    download_with_progress(url, format_id, output_dir, file_stem, None, |_, _, _, _| {}).await
}

/// Download a media URL with yt-dlp with live progress callbacks.
pub async fn download_with_progress<F>(
    url: &str,
    format_id: Option<&str>,
    output_dir: &Path,
    file_stem: Option<&str>,
    cookies: Option<&str>,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>, u64, Option<u64>) + Send + 'static,
{
    download_media_with_progress(
        url,
        format_id,
        output_dir,
        file_stem,
        cookies,
        false,
        on_progress,
    )
    .await
}

/// Download a media URL with yt-dlp with live progress callbacks and audio-only support.
pub async fn download_media_with_progress<F>(
    url: &str,
    format_id: Option<&str>,
    output_dir: &Path,
    file_stem: Option<&str>,
    cookies: Option<&str>,
    audio_only: bool,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>, u64, Option<u64>) + Send + 'static,
{
    let opts = MediaRequestOptions {
        cookies: cookies.map(str::to_string),
        ..Default::default()
    };
    download_media_with_options(
        url,
        format_id,
        output_dir,
        file_stem,
        &opts,
        audio_only,
        None,
        on_progress,
    )
    .await
}

#[derive(Default)]
struct ProgressTracker {
    last_downloaded: u64,
    last_total: Option<u64>,
}

impl ProgressTracker {
    fn parse_ytdlp_line(&mut self, line: &str) -> Option<(u64, Option<u64>, u64, Option<u64>)> {
        let rest = line.trim().strip_prefix("PROGRESS:")?;
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() < 5 {
            return None;
        }
        let parse_opt_u64 = |raw: &str| -> Option<u64> {
            let s = raw.trim();
            if s.is_empty() || s.eq_ignore_ascii_case("NA") || s.eq_ignore_ascii_case("None") {
                return None;
            }
            let val = s.parse::<f64>().ok()?;
            if val.is_finite() && val >= 0.0 {
                Some(val as u64)
            } else {
                None
            }
        };

        let downloaded = match parse_opt_u64(parts[0]) {
            Some(d) => {
                self.last_downloaded = d;
                d
            }
            None => self.last_downloaded,
        };
        let total = match parse_opt_u64(parts[1]).or_else(|| parse_opt_u64(parts[2])) {
            Some(t) => {
                self.last_total = Some(t);
                Some(t)
            }
            None => self.last_total,
        };
        let speed = parse_opt_u64(parts[3]).unwrap_or(0);
        let eta = parse_opt_u64(parts[4]);
        Some((downloaded, total, speed, eta))
    }
}

async fn wait_for_cancel(cancel_rx: &mut Option<tokio::sync::oneshot::Receiver<()>>) {
    match cancel_rx {
        Some(rx) => {
            if rx.await.is_ok() {
                return;
            }
            // Sender dropped without cancelling; disable cancel branch.
            *cancel_rx = None;
            std::future::pending::<()>().await
        }
        None => std::future::pending::<()>().await,
    }
}

fn configure_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.as_std_mut().process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

async fn kill_process_group(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let pgid = format!("-{pid}");
        let _ = Command::new("kill")
            .args(["-TERM", &pgid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if tokio::time::timeout(std::time::Duration::from_millis(400), child.wait())
            .await
            .is_ok()
        {
            return;
        }
        let _ = Command::new("kill")
            .args(["-KILL", &pgid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

async fn snapshot_dir_files(dir: &Path) -> HashSet<PathBuf> {
    let mut files = HashSet::new();
    if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.is_file() {
                files.insert(path);
            }
        }
    }
    files
}

fn is_temp_download_artifact(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "part" | "ytdl" | "temp" | "aria2"
    )
}

#[allow(clippy::too_many_arguments)]
async fn run_ytdlp_attempt<F>(
    url: &str,
    format_id: Option<&str>,
    template: &str,
    output_dir: &Path,
    existing_files: &HashSet<PathBuf>,
    headers: &SanitizedHeaders,
    cookie_path: Option<&Path>,
    audio_only: bool,
    format_has_audio: Option<bool>,
    merge_mode: MergeMode,
    cancel_rx: &mut Option<tokio::sync::oneshot::Receiver<()>>,
    progress_tracker: &mut ProgressTracker,
    on_progress: &mut F,
) -> std::result::Result<PathBuf, AttemptError>
where
    F: FnMut(u64, Option<u64>, u64, Option<u64>) + Send + 'static,
{
    let cleaned_format_id = format_id
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "direct");
    let format = match (audio_only, cleaned_format_id, format_has_audio) {
        (true, Some(id), _) => format!("{id}/bestaudio/best"),
        (true, None, _) => "ba[acodec^=mp4a]/ba[ext=m4a]/bestaudio/best".to_string(),
        (false, Some(id), Some(true)) => format!("{id}/best"),
        (false, Some(id), _) => {
            format!("{id}+ba[acodec^=mp4a]/{id}+ba[ext=m4a]/{id}+ba/{id}/best")
        }
        (false, None, _) => {
            "bv*+ba[acodec^=mp4a]/bv*+ba[ext=m4a]/bv*+ba/best[ext=mp4]/b".to_string()
        }
    };

    let mut cmd = Command::new(yt_dlp_path());
    configure_command_async(&mut cmd).await;
    configure_process_group(&mut cmd);
    cmd.arg("--no-playlist")
        .arg("--no-warnings")
        .arg("--newline")
        .arg("--no-quiet");

    if !audio_only {
        // Resolution first so 1080p/4K streams are never downgraded to 720p H.264.
        cmd.arg("-S")
            .arg("res,vcodec:h264,vcodec:vp9,acodec:m4a,acodec:aac");
        match merge_mode {
            MergeMode::Mp4Copy => {
                cmd.arg("--merge-output-format")
                    .arg("mp4")
                    .arg("--postprocessor-args")
                    .arg("Merger+ffmpeg_o:-movflags +faststart");
            }
            MergeMode::Mp4Transcode => {
                cmd.arg("--merge-output-format")
                    .arg("mp4")
                    .arg("--postprocessor-args")
                    .arg("Merger+ffmpeg_o:-c:v copy -c:a aac -b:a 192k -movflags +faststart");
            }
            MergeMode::MkvCopy => {
                cmd.arg("--merge-output-format").arg("mkv");
            }
        }
    }

    apply_ytdlp_headers(&mut cmd, headers);
    if let Some(cookies) = cookie_path {
        cmd.arg("--cookies").arg(cookies);
    }

    cmd.arg("-f")
        .arg(format)
        .arg("-o")
        .arg(template)
        .arg("--progress-template")
        .arg("download:PROGRESS:%(progress.downloaded_bytes)s:%(progress.total_bytes)s:%(progress.total_bytes_estimate)s:%(progress.speed)s:%(progress.eta)s")
        .arg("--print")
        .arg("after_move:FINISHED:%(filepath)s")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AttemptError::Missing
        } else {
            AttemptError::Io(error)
        }
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AttemptError::Failed("could not capture yt-dlp stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AttemptError::Failed("could not capture yt-dlp stderr".into()))?;

    let stderr_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        let mut buffer = String::new();
        while let Ok(Some(line)) = reader.next_line().await {
            buffer.push_str(&line);
            buffer.push('\n');
            if buffer.len() > 4000 {
                buffer = tail_bytes(&buffer, 4000).to_string();
            }
        }
        buffer
    });

    let mut reader = BufReader::new(stdout).lines();
    let mut finished_path: Option<PathBuf> = None;
    let mut last_progress = std::time::Instant::now();

    loop {
        let next = tokio::select! {
            biased;
            () = wait_for_cancel(cancel_rx) => {
                stderr_handle.abort();
                drop(reader);
                kill_process_group(&mut child).await;
                return Err(AttemptError::Cancelled);
            }
            res = reader.next_line() => res,
        };

        match next {
            Ok(Some(line)) => {
                let line = line.trim();
                if let Some((downloaded, total, speed, eta)) =
                    progress_tracker.parse_ytdlp_line(line)
                {
                    if last_progress.elapsed() >= std::time::Duration::from_millis(150) {
                        on_progress(downloaded, total, speed, eta);
                        last_progress = std::time::Instant::now();
                    }
                } else if let Some(path_str) = line.strip_prefix("FINISHED:") {
                    let path = PathBuf::from(path_str.trim());
                    if path.is_file() {
                        finished_path = Some(path);
                    }
                }
            }
            Ok(None) | Err(_) => break,
        }
    }

    let status = tokio::select! {
        biased;
        () = wait_for_cancel(cancel_rx) => {
            stderr_handle.abort();
            kill_process_group(&mut child).await;
            return Err(AttemptError::Cancelled);
        }
        res = child.wait() => res.map_err(AttemptError::Io)?,
    };

    let stderr_output = stderr_handle.await.unwrap_or_default();

    if !status.success() {
        return Err(AttemptError::Failed(stderr_output));
    }

    if let Some(path) = finished_path {
        return Ok(path);
    }

    // Fallback: only consider newly created, non-temporary files.
    if let Ok(mut entries) = tokio::fs::read_dir(output_dir).await {
        let mut newest: Option<(PathBuf, std::time::SystemTime)> = None;
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if existing_files.contains(&path) || is_temp_download_artifact(&path) || !path.is_file()
            {
                continue;
            }
            if let Ok(meta) = entry.metadata().await {
                if let Ok(modified) = meta.modified() {
                    if newest.as_ref().map(|(_, m)| modified > *m).unwrap_or(true) {
                        newest = Some((path, modified));
                    }
                }
            }
        }
        if let Some((path, _)) = newest {
            return Ok(path);
        }
    }

    Err(AttemptError::Failed(
        "yt-dlp reported success but no output file was detected".into(),
    ))
}

fn rewrite_uri_attributes(line: &str, base_url: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(pos) = rest.find("URI=\"") {
        let valid_boundary = pos == 0
            || matches!(
                rest[..pos].chars().next_back(),
                Some(',' | ':' | ' ' | '\t')
            );
        if !valid_boundary {
            let split = pos + 5;
            out.push_str(&rest[..split]);
            rest = &rest[split..];
            continue;
        }
        let uri_start = pos + 5;
        out.push_str(&rest[..uri_start]);
        let after_open = &rest[uri_start..];
        if let Some(end_quote) = after_open.find('"') {
            let raw_uri = &after_open[..end_quote];
            if raw_uri.is_empty() {
                out.push_str(raw_uri);
            } else {
                out.push_str(&resolve_url(base_url, raw_uri));
            }
            out.push('"');
            rest = &after_open[end_quote + 1..];
        } else {
            out.push_str(after_open);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn rewrite_hls_playlist(body: &str, base_url: &str) -> String {
    let mut out = String::with_capacity(body.len());
    for raw_line in body.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push('\n');
        } else if trimmed.starts_with('#') {
            out.push_str(&rewrite_uri_attributes(line, base_url));
            out.push('\n');
        } else {
            out.push_str(&resolve_url(base_url, trimmed));
            out.push('\n');
        }
    }
    out
}

fn direct_output_path(output_dir: &Path, file_stem: Option<&str>, url: &str, ext: &str) -> PathBuf {
    let stem = file_stem
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_stem)
        .unwrap_or_else(|| direct_title_from_url(url));
    let first = output_dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 2..=1000 {
        let candidate = output_dir.join(format!("{stem} ({n}).{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    output_dir.join(format!("{stem}-{}.{ext}", uuid::Uuid::new_v4()))
}

async fn run_ffmpeg_command<F>(
    ffmpeg: &str,
    args: &[String],
    output_path: &Path,
    cancel_rx: &mut Option<tokio::sync::oneshot::Receiver<()>>,
    on_progress: &mut F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>, u64, Option<u64>) + Send + 'static,
{
    let mut cmd = Command::new(ffmpeg);
    configure_process_group(&mut cmd);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            MediaError::Failed("ffmpeg is not installed".into())
        } else {
            MediaError::Io(error)
        }
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| MediaError::Failed("could not capture ffmpeg stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| MediaError::Failed("could not capture ffmpeg stderr".into()))?;

    let stderr_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        let mut buffer = String::new();
        while let Ok(Some(line)) = reader.next_line().await {
            buffer.push_str(&line);
            buffer.push('\n');
            if buffer.len() > 4000 {
                buffer = tail_bytes(&buffer, 4000).to_string();
            }
        }
        buffer
    });

    let mut reader = BufReader::new(stdout).lines();
    let mut last_downloaded = 0u64;
    let mut prev_bytes = 0u64;
    let mut last_emit: Option<std::time::Instant> = None;

    loop {
        let next = tokio::select! {
            biased;
            () = wait_for_cancel(cancel_rx) => {
                stderr_handle.abort();
                drop(reader);
                kill_process_group(&mut child).await;
                let _ = tokio::fs::remove_file(output_path).await;
                return Err(MediaError::Cancelled);
            }
            res = reader.next_line() => res,
        };

        match next {
            Ok(Some(line)) => {
                let line = line.trim();
                if let Some(raw_size) = line.strip_prefix("total_size=") {
                    if let Ok(bytes) = raw_size.trim().parse::<u64>() {
                        last_downloaded = bytes;
                    }
                } else if let Some(state) = line.strip_prefix("progress=") {
                    let now = std::time::Instant::now();
                    let should_emit = state == "end"
                        || last_emit
                            .map(|t| now.duration_since(t) >= std::time::Duration::from_millis(150))
                            .unwrap_or(true);
                    if should_emit {
                        let speed = match last_emit {
                            Some(t) => {
                                let secs = now.duration_since(t).as_secs_f64();
                                if secs > 0.0 {
                                    (last_downloaded.saturating_sub(prev_bytes) as f64 / secs)
                                        as u64
                                } else {
                                    0
                                }
                            }
                            None => 0,
                        };
                        on_progress(last_downloaded, None, speed, None);
                        prev_bytes = last_downloaded;
                        last_emit = Some(now);
                    }
                }
            }
            Ok(None) | Err(_) => break,
        }
    }

    let status = tokio::select! {
        biased;
        () = wait_for_cancel(cancel_rx) => {
            stderr_handle.abort();
            kill_process_group(&mut child).await;
            let _ = tokio::fs::remove_file(output_path).await;
            return Err(MediaError::Cancelled);
        }
        res = child.wait() => res?,
    };

    let stderr_output = stderr_handle.await.unwrap_or_default();
    if !status.success() {
        let _ = tokio::fs::remove_file(output_path).await;
        return Err(MediaError::Failed(format!(
            "ffmpeg failed: {}",
            tail(&stderr_output, 1200)
        )));
    }

    if !output_path.is_file() {
        return Err(MediaError::Failed(
            "ffmpeg reported success but no output file was created".into(),
        ));
    }

    Ok(output_path.to_path_buf())
}

#[allow(clippy::too_many_arguments)]
async fn download_hls_playlist_with_ffmpeg<F>(
    url: &str,
    playlist_body: &str,
    output_dir: &Path,
    file_stem: Option<&str>,
    opts: &MediaRequestOptions,
    headers: &SanitizedHeaders,
    cancel_rx: &mut Option<tokio::sync::oneshot::Receiver<()>>,
    on_progress: &mut F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>, u64, Option<u64>) + Send + 'static,
{
    let ffmpeg = ffmpeg_path().ok_or_else(|| {
        MediaError::Failed("ffmpeg is required for HLS playlist downloads".into())
    })?;
    let rewritten = rewrite_hls_playlist(playlist_body, url);
    let playlist_file = create_temp_file("nextdm-playlist", "m3u8", &rewritten, true)?;
    let output_path = direct_output_path(output_dir, file_stem, url, "mp4");
    let ffmpeg_headers = format_ffmpeg_headers(url, opts, headers);

    let build_args = |use_bsf: bool| -> Vec<String> {
        let mut args = vec![
            "-y".to_string(),
            "-nostats".to_string(),
            "-progress".to_string(),
            "pipe:1".to_string(),
            "-allowed_extensions".to_string(),
            "ALL".to_string(),
            "-protocol_whitelist".to_string(),
            "file,http,https,tcp,tls,crypto".to_string(),
        ];
        if let Some(ref hdrs) = ffmpeg_headers {
            args.push("-headers".to_string());
            args.push(hdrs.clone());
        }
        args.push("-i".to_string());
        args.push(playlist_file.path().to_string_lossy().to_string());
        args.push("-c".to_string());
        args.push("copy".to_string());
        if use_bsf {
            args.push("-bsf:a".to_string());
            args.push("aac_adtstoasc".to_string());
        }
        args.push("-movflags".to_string());
        args.push("+faststart".to_string());
        args.push(output_path.to_string_lossy().to_string());
        args
    };

    match run_ffmpeg_command(
        &ffmpeg,
        &build_args(true),
        &output_path,
        cancel_rx,
        on_progress,
    )
    .await
    {
        Ok(path) => Ok(path),
        Err(MediaError::Failed(msg))
            if {
                let lower = msg.to_ascii_lowercase();
                lower.contains("aac_adtstoasc") || lower.contains("bitstream filter")
            } =>
        {
            run_ffmpeg_command(
                &ffmpeg,
                &build_args(false),
                &output_path,
                cancel_rx,
                on_progress,
            )
            .await
        }
        Err(err) => Err(err),
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_paired_with_ffmpeg<F>(
    video_url: &str,
    audio_url: &str,
    output_dir: &Path,
    file_stem: Option<&str>,
    opts: &MediaRequestOptions,
    headers: &SanitizedHeaders,
    cancel_rx: &mut Option<tokio::sync::oneshot::Receiver<()>>,
    on_progress: &mut F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>, u64, Option<u64>) + Send + 'static,
{
    let ffmpeg = ffmpeg_path().ok_or_else(|| {
        MediaError::Failed("ffmpeg is required to merge split video and audio streams".into())
    })?;
    let output_path = direct_output_path(output_dir, file_stem, video_url, "mp4");
    let video_headers = format_ffmpeg_headers(video_url, opts, headers);
    let audio_headers = format_ffmpeg_headers(audio_url, opts, headers);

    let build_args = |transcode_audio: bool| -> Vec<String> {
        let mut args = vec![
            "-y".to_string(),
            "-nostats".to_string(),
            "-progress".to_string(),
            "pipe:1".to_string(),
        ];
        if let Some(ref hdrs) = video_headers {
            args.push("-headers".to_string());
            args.push(hdrs.clone());
        }
        args.push("-i".to_string());
        args.push(video_url.to_string());
        if let Some(ref hdrs) = audio_headers {
            args.push("-headers".to_string());
            args.push(hdrs.clone());
        }
        args.push("-i".to_string());
        args.push(audio_url.to_string());
        if transcode_audio {
            args.extend([
                "-c:v".to_string(),
                "copy".to_string(),
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                "192k".to_string(),
            ]);
        } else {
            args.extend(["-c".to_string(), "copy".to_string()]);
        }
        args.extend([
            "-movflags".to_string(),
            "+faststart".to_string(),
            output_path.to_string_lossy().to_string(),
        ]);
        args
    };

    match run_ffmpeg_command(
        &ffmpeg,
        &build_args(false),
        &output_path,
        cancel_rx,
        on_progress,
    )
    .await
    {
        Ok(path) => Ok(path),
        Err(MediaError::Failed(msg)) if is_container_compat_error(&msg) => {
            run_ffmpeg_command(
                &ffmpeg,
                &build_args(true),
                &output_path,
                cancel_rx,
                on_progress,
            )
            .await
        }
        Err(err) => Err(err),
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_direct_with_ffmpeg<F>(
    url: &str,
    output_dir: &Path,
    file_stem: Option<&str>,
    opts: &MediaRequestOptions,
    headers: &SanitizedHeaders,
    audio_only: bool,
    cancel_rx: &mut Option<tokio::sync::oneshot::Receiver<()>>,
    on_progress: &mut F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>, u64, Option<u64>) + Send + 'static,
{
    let ffmpeg = ffmpeg_path().ok_or_else(|| {
        MediaError::Failed("ffmpeg is required for direct stream fallback".into())
    })?;
    let ffmpeg_headers = format_ffmpeg_headers(url, opts, headers);
    let ext = if audio_only { "m4a" } else { "mp4" };
    let output_path = direct_output_path(output_dir, file_stem, url, ext);

    let build_args = |target: &Path, transcode_audio: bool, faststart: bool| -> Vec<String> {
        let mut args = vec![
            "-y".to_string(),
            "-nostats".to_string(),
            "-progress".to_string(),
            "pipe:1".to_string(),
        ];
        if let Some(ref hdrs) = ffmpeg_headers {
            args.push("-headers".to_string());
            args.push(hdrs.clone());
        }
        args.push("-i".to_string());
        args.push(url.to_string());
        if audio_only {
            args.extend([
                "-vn".to_string(),
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                "192k".to_string(),
            ]);
        } else if transcode_audio {
            args.extend([
                "-c:v".to_string(),
                "copy".to_string(),
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                "192k".to_string(),
            ]);
        } else {
            args.extend(["-c".to_string(), "copy".to_string()]);
        }
        if faststart {
            args.extend(["-movflags".to_string(), "+faststart".to_string()]);
        }
        args.push(target.to_string_lossy().to_string());
        args
    };

    match run_ffmpeg_command(
        &ffmpeg,
        &build_args(&output_path, false, !audio_only),
        &output_path,
        cancel_rx,
        on_progress,
    )
    .await
    {
        Ok(path) => Ok(path),
        Err(MediaError::Failed(msg)) if !audio_only && is_container_compat_error(&msg) => {
            match run_ffmpeg_command(
                &ffmpeg,
                &build_args(&output_path, true, true),
                &output_path,
                cancel_rx,
                on_progress,
            )
            .await
            {
                Ok(path) => Ok(path),
                Err(MediaError::Failed(msg2)) if is_container_compat_error(&msg2) => {
                    let mkv_path = direct_output_path(output_dir, file_stem, url, "mkv");
                    run_ffmpeg_command(
                        &ffmpeg,
                        &build_args(&mkv_path, false, false),
                        &mkv_path,
                        cancel_rx,
                        on_progress,
                    )
                    .await
                }
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    }
}

/// Download a media URL with structured cookies, headers, cancellation, and `ffmpeg` fallbacks.
#[allow(clippy::too_many_arguments)]
pub async fn download_media_with_options<F>(
    url: &str,
    format_id: Option<&str>,
    output_dir: &Path,
    file_stem: Option<&str>,
    opts: &MediaRequestOptions,
    audio_only: bool,
    mut cancel_rx: Option<tokio::sync::oneshot::Receiver<()>>,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>, u64, Option<u64>) + Send + 'static,
{
    let clean_url = url.trim();
    tokio::fs::create_dir_all(output_dir).await?;

    let headers = sanitize_headers(clean_url, opts);

    // 1. One-shot signed HLS playlist captured directly from the browser.
    if let Some(playlist_body) = opts
        .playlist_body
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return download_hls_playlist_with_ffmpeg(
            clean_url,
            playlist_body,
            output_dir,
            file_stem,
            opts,
            &headers,
            &mut cancel_rx,
            &mut on_progress,
        )
        .await;
    }

    let paired_audio_url = opts
        .media_audio_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let requested_direct = format_id.map(str::trim).is_some_and(|id| id == "direct");

    // 2. Paired direct CDN DASH streams (e.g., Bilibili / Meta split .m4s pairs).
    if let Some(audio_url) = paired_audio_url {
        if is_direct_cdn_url(clean_url) || requested_direct {
            return download_paired_with_ffmpeg(
                clean_url,
                audio_url,
                output_dir,
                file_stem,
                opts,
                &headers,
                &mut cancel_rx,
                &mut on_progress,
            )
            .await;
        }
    }

    // 3. Explicit direct format selection on a manifest or media stream URL.
    if requested_direct && is_direct_video_url(clean_url) {
        return download_direct_with_ffmpeg(
            clean_url,
            output_dir,
            file_stem,
            opts,
            &headers,
            audio_only,
            &mut cancel_rx,
            &mut on_progress,
        )
        .await;
    }

    let cookie_file = create_cookie_file(clean_url, opts);
    let existing_files = snapshot_dir_files(output_dir).await;
    let template = match file_stem.map(str::trim).filter(|stem| !stem.is_empty()) {
        Some(stem) => output_dir
            .join(format!("{} [%(id)s].%(ext)s", sanitize_stem(stem)))
            .to_string_lossy()
            .to_string(),
        None => output_dir
            .join("%(title).160s [%(id)s].%(ext)s")
            .to_string_lossy()
            .to_string(),
    };

    let youtube = is_youtube_url(clean_url);
    let mut use_cookies = !youtube && cookie_file.is_some();
    let mut tried_cookies = use_cookies;
    let mut merge_mode = MergeMode::Mp4Copy;
    let mut progress_tracker = ProgressTracker::default();

    let ytdlp_result = loop {
        let cookie_path = cookie_file
            .as_ref()
            .filter(|_| use_cookies)
            .map(TempFileGuard::path);

        match run_ytdlp_attempt(
            clean_url,
            format_id,
            &template,
            output_dir,
            &existing_files,
            &headers,
            cookie_path,
            audio_only,
            opts.format_has_audio,
            merge_mode,
            &mut cancel_rx,
            &mut progress_tracker,
            &mut on_progress,
        )
        .await
        {
            Ok(path) => break Ok(path),
            Err(AttemptError::Cancelled) => return Err(MediaError::Cancelled),
            Err(AttemptError::Missing) => break Err(MediaError::Missing),
            Err(AttemptError::Io(err)) => break Err(MediaError::Io(err)),
            Err(AttemptError::Failed(raw_stderr)) => {
                if youtube
                    && !tried_cookies
                    && cookie_file.is_some()
                    && needs_youtube_cookies(&raw_stderr)
                {
                    use_cookies = true;
                    tried_cookies = true;
                    continue;
                }
                if !audio_only && is_container_compat_error(&raw_stderr) {
                    match merge_mode {
                        MergeMode::Mp4Copy => {
                            merge_mode = MergeMode::Mp4Transcode;
                            continue;
                        }
                        MergeMode::Mp4Transcode => {
                            merge_mode = MergeMode::MkvCopy;
                            continue;
                        }
                        MergeMode::MkvCopy => {}
                    }
                }
                break Err(MediaError::Failed(clean_ytdlp_error(&raw_stderr)));
            }
        }
    };

    match ytdlp_result {
        Ok(path) => Ok(path),
        Err(MediaError::Cancelled) => Err(MediaError::Cancelled),
        Err(err) => {
            if let Some(audio_url) = paired_audio_url {
                return download_paired_with_ffmpeg(
                    clean_url,
                    audio_url,
                    output_dir,
                    file_stem,
                    opts,
                    &headers,
                    &mut cancel_rx,
                    &mut on_progress,
                )
                .await;
            }
            if is_direct_video_url(clean_url) {
                return download_direct_with_ffmpeg(
                    clean_url,
                    output_dir,
                    file_stem,
                    opts,
                    &headers,
                    audio_only,
                    &mut cancel_rx,
                    &mut on_progress,
                )
                .await;
            }
            Err(err)
        }
    }
}

fn sanitize_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|character| !character.is_control())
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            character => character,
        })
        .take(160)
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "media".to_string()
    } else {
        trimmed.to_string()
    }
}

fn tail_bytes(value: &str, limit: usize) -> &str {
    if value.len() <= limit {
        return value;
    }
    let mut start = value.len() - limit;
    while !value.is_char_boundary(start) {
        start += 1;
    }
    &value[start..]
}

fn tail(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.trim().to_string();
    }
    format!("…{}", tail_bytes(value, limit).trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MediaCookie;

    #[test]
    fn sanitize_stem_strips_illegal_chars_and_falls_back() {
        assert_eq!(sanitize_stem("a/b:c*d?\"<>|"), "a_b_c_d_____");
        assert_eq!(sanitize_stem("  ...\n\t "), "media");
    }

    #[test]
    fn tail_respects_utf8_char_boundaries() {
        let sample = "prefix-বাংলা-টুকরো-end";
        let truncated = tail(sample, 10);
        assert!(truncated.starts_with('…'));
        assert!(!tail_bytes(sample, 10).is_empty());
    }

    #[test]
    fn missing_ejs_error_includes_recovery_steps() {
        let message = clean_ytdlp_error("ERROR: could not load yt-dlp-ejs package");
        assert!(message.contains("official standalone yt-dlp binary"));
        assert!(message.contains("matching yt-dlp-ejs package"));

        let js_msg = clean_ytdlp_error("ERROR: Signature solving failed: n challenge");
        assert!(js_msg.contains("Deno or Node.js"));
    }

    #[test]
    fn youtube_url_matching_uses_hosts_not_substrings() {
        assert!(is_youtube_url("https://www.youtube.com/watch?v=abc"));
        assert!(is_youtube_url("https://music.youtube.com/watch?v=abc"));
        assert!(is_youtube_url("https://www.youtube-nocookie.com/embed/abc"));
        assert!(is_youtube_url("https://youtu.be/abc"));
        assert!(!is_youtube_url(
            "https://evil.com/?next=https://youtube.com/watch?v=1"
        ));
        assert!(!is_youtube_url("https://notyoutube.com/watch?v=1"));
    }

    #[test]
    fn netscape_cookies_from_entries_and_sanitization() {
        let opts = MediaRequestOptions {
            cookie_entries: vec![
                MediaCookie {
                    domain: ".bilibili.com".into(),
                    path: "/".into(),
                    secure: true,
                    http_only: true,
                    expiration_date: Some(1_893_456_000.9),
                    name: "SESSDATA".into(),
                    value: "abc123".into(),
                },
                MediaCookie {
                    domain: "example.com".into(),
                    path: "/videos".into(),
                    secure: false,
                    http_only: false,
                    expiration_date: None,
                    name: "sid".into(),
                    value: "xyz".into(),
                },
                MediaCookie {
                    domain: ".evil.com".into(),
                    path: "/".into(),
                    secure: false,
                    http_only: false,
                    expiration_date: None,
                    name: "bad\tname".into(),
                    value: "val".into(),
                },
                MediaCookie {
                    domain: ".evil.com".into(),
                    path: "/".into(),
                    secure: false,
                    http_only: false,
                    expiration_date: None,
                    name: "badline".into(),
                    value: "val\ninjected".into(),
                },
            ],
            ..Default::default()
        };

        let text = build_netscape_cookies("https://www.bilibili.com/video/BV1xx", &opts)
            .expect("should build Netscape cookie jar");
        assert!(text.contains("# Netscape HTTP Cookie File"));
        assert!(text.contains(".bilibili.com\tTRUE\t/\tTRUE\t1893456000\tSESSDATA\tabc123\n"));
        assert!(text.contains("example.com\tFALSE\t/videos\tFALSE\t0\tsid\txyz\n"));
        assert!(!text.contains("bad\tname"));
        assert!(!text.contains("injected"));

        let guard = create_cookie_file("https://www.bilibili.com/video/BV1xx", &opts)
            .expect("cookie temp file should be created");
        let path = guard.path().to_path_buf();
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        drop(guard);
        assert!(!path.exists(), "cookie temp file should be deleted on drop");
    }

    #[test]
    fn netscape_cookies_raw_fallback_uses_url_and_referrer_domains() {
        let opts = MediaRequestOptions {
            cookies: Some("a=1; bad\tk=2; c=v\n3; d=x=y".into()),
            referrer: Some("https://www.bilibili.com/".into()),
            ..Default::default()
        };
        let text = build_netscape_cookies("https://b23.tv/abc", &opts)
            .expect("raw cookies should synthesize Netscape entries");
        assert!(text.contains(".b23.tv\tTRUE\t/\tFALSE\t0\ta\t1\n"));
        assert!(text.contains(".bilibili.com\tTRUE\t/\tFALSE\t0\ta\t1\n"));
        assert!(text.contains(".b23.tv\tTRUE\t/\tFALSE\t0\td\tx=y\n"));
        assert!(!text.contains("bad"));
        assert!(!text.contains("c\t"));
    }

    #[test]
    fn header_sanitization_strips_forbidden_and_applies_bilibili_defaults() {
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("Host".into(), "evil.example".into());
        headers.insert("Cookie".into(), "secret=1".into());
        headers.insert("Range".into(), "bytes=0-10".into());
        headers.insert("If-None-Match".into(), "\"etag\"".into());
        headers.insert("Proxy-Authorization".into(), "Basic abc".into());
        headers.insert("Accept-Encoding".into(), "gzip".into());
        headers.insert("Content-Length".into(), "12".into());
        headers.insert("Content-Type".into(), "application/json".into());
        headers.insert("Content-Encoding".into(), "br".into());
        headers.insert("Transfer-Encoding".into(), "chunked".into());
        headers.insert("Connection".into(), "keep-alive".into());
        headers.insert("Expect".into(), "100-continue".into());
        headers.insert("TE".into(), "trailers".into());
        headers.insert("Upgrade".into(), "websocket".into());
        headers.insert("X-Custom".into(), "one".into());
        headers.insert("x-custom".into(), "two".into());
        headers.insert("X-Bad".into(), "line1\r\nInjected: 1".into());
        headers.insert("User-Agent".into(), "CustomUA/1.0".into());

        let opts = MediaRequestOptions {
            headers,
            ..Default::default()
        };
        let sanitized = sanitize_headers("https://upos-sz.bilivideo.com/v.m4s", &opts);
        assert_eq!(
            sanitized.referer.as_deref(),
            Some("https://www.bilibili.com/")
        );
        assert_eq!(sanitized.user_agent.as_deref(), Some("CustomUA/1.0"));
        assert_eq!(sanitized.headers.len(), 2);
        assert!(
            sanitized
                .headers
                .iter()
                .any(|(k, v)| k == "X-Custom" && v == "one")
        );
        assert!(
            sanitized
                .headers
                .iter()
                .any(|(k, v)| k == "Origin" && v == "https://www.bilibili.com")
        );
        assert!(
            !sanitized
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("cookie"))
        );
    }

    #[test]
    fn hls_playlist_rewrites_relative_segments_and_uri_attributes() {
        let playlist = "\
#EXTM3U\r\n\
#EXT-X-VERSION:7\r\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"keys/enc.key?v=1\",IV=0x01\r\n\
#EXT-X-MAP:URI=\"/init/seg0.mp4\"\r\n\
#EXT-X-CUSTOM:FOOURI=\"leave.me\"\r\n\
#EXTINF:4.0,\r\n\
seg1.ts?tok=abc\r\n\
../alt/seg2.ts\r\n\
https://other.cdn/seg3.ts\r\n";

        let rewritten =
            rewrite_hls_playlist(playlist, "https://cdn.example.com/hls/v1/index.m3u8?sig=9");
        assert!(rewritten.contains(
            "#EXT-X-KEY:METHOD=AES-128,URI=\"https://cdn.example.com/hls/v1/keys/enc.key?v=1\",IV=0x01\n"
        ));
        assert!(rewritten.contains("#EXT-X-MAP:URI=\"https://cdn.example.com/init/seg0.mp4\"\n"));
        assert!(rewritten.contains("#EXT-X-CUSTOM:FOOURI=\"leave.me\"\n"));
        assert!(rewritten.contains("https://cdn.example.com/hls/v1/seg1.ts?tok=abc\n"));
        assert!(rewritten.contains("https://cdn.example.com/hls/alt/seg2.ts\n"));
        assert!(rewritten.contains("https://other.cdn/seg3.ts\n"));
    }

    #[test]
    fn parse_media_info_audio_codec_detection_and_missing_vcodec() {
        let raw: RawInfo = serde_json::from_str(
            r#"{
                "title": "Test",
                "formats": [
                    {"format_id": "dash_no_codec", "ext": "mp4", "protocol": "http_dash_segments", "height": 1080},
                    {"format_id": "m4s_chunk", "ext": "m4s", "height": 720},
                    {"format_id": "hls_no_codec", "ext": "mp4", "protocol": "m3u8_native", "height": 480},
                    {"format_id": "prog_mp4", "ext": "mp4", "height": 360},
                    {"format_id": "v_only_empty_a", "ext": "mp4", "vcodec": "avc1.640028", "height": 1080}
                ]
            }"#,
        )
        .unwrap();

        let info = parse_media_info(raw, "https://example.com/v");
        let by_id = |id: &str| info.formats.iter().find(|f| f.format_id == id).unwrap();

        assert!(!by_id("dash_no_codec").has_audio);
        assert!(!by_id("dash_no_codec").label.contains("(H.264)"));
        assert!(!by_id("m4s_chunk").has_audio);
        assert!(!by_id("hls_no_codec").has_audio);
        assert!(by_id("prog_mp4").has_audio);
        assert!(!by_id("prog_mp4").label.contains("(H.264)"));
        assert!(!by_id("v_only_empty_a").has_audio);
        assert!(by_id("v_only_empty_a").label.contains("(H.264)"));
    }

    #[test]
    fn parse_media_info_top_level_single_format_and_playlist_wrapper() {
        let single: RawInfo = serde_json::from_str(
            r#"{
                "title": "Direct Clip",
                "url": "https://cdn.example.com/clip.mp4",
                "ext": "mp4",
                "width": 1280,
                "height": 720,
                "vcodec": "avc1.4d401f",
                "acodec": "mp4a.40.2"
            }"#,
        )
        .unwrap();
        let info = parse_media_info(single, "https://example.com/page");
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].format_id, "direct");
        assert!(info.formats[0].has_audio);
        assert_eq!(info.formats[0].height, Some(720));

        let wrapped: RawInfo = serde_json::from_str(
            r#"{
                "title": "Wrapper",
                "entries": [
                    {
                        "url": "https://cdn.example.com/inner.mp4",
                        "ext": "mp4",
                        "format_id": "inner0"
                    }
                ]
            }"#,
        )
        .unwrap();
        let wrapped_info = parse_media_info(wrapped, "https://example.com/playlist");
        assert_eq!(wrapped_info.title, "Wrapper");
        assert_eq!(wrapped_info.formats.len(), 1);
        assert_eq!(wrapped_info.formats[0].format_id, "inner0");
    }

    #[test]
    fn parse_media_info_sorts_resolution_then_codec_and_dedups_non_adjacent() {
        let raw: RawInfo = serde_json::from_str(
            r#"{
                "title": "Sort Test",
                "formats": [
                    {"format_id": "720_h264", "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a", "height": 720, "tbr": 2000},
                    {"format_id": "1080_av1", "ext": "mp4", "vcodec": "av01", "acodec": "none", "height": 1080, "tbr": 1500},
                    {"format_id": "1080_vp9", "ext": "webm", "vcodec": "vp09", "acodec": "none", "height": 1080, "tbr": 1800},
                    {"format_id": "1080_h264", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 1080, "tbr": 1200},
                    {"format_id": "720_h264", "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a", "height": 720, "tbr": 1000},
                    {"format_id": "1080_hevc", "ext": "mp4", "vcodec": "hvc1", "acodec": "none", "height": 1080, "tbr": 1600}
                ]
            }"#,
        )
        .unwrap();

        let info = parse_media_info(raw, "https://example.com/v");
        let ids: Vec<&str> = info.formats.iter().map(|f| f.format_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["1080_h264", "1080_vp9", "1080_hevc", "1080_av1", "720_h264"]
        );
    }

    #[test]
    fn progress_tracker_preserves_totals_across_na_values() {
        let mut tracker = ProgressTracker::default();
        assert_eq!(
            tracker.parse_ytdlp_line("PROGRESS:512:1024:NA:256:2"),
            Some((512, Some(1024), 256, Some(2)))
        );
        assert_eq!(
            tracker.parse_ytdlp_line("PROGRESS:NA:NA:NA:NA:NA"),
            Some((512, Some(1024), 0, None))
        );
        assert_eq!(
            tracker.parse_ytdlp_line("PROGRESS:768:NA:2048:128:10"),
            Some((768, Some(2048), 128, Some(10)))
        );
    }

    #[test]
    fn cookie_and_compat_error_matchers_work() {
        assert!(needs_youtube_cookies(
            "ERROR: Sign in to confirm you're not a bot"
        ));
        assert!(needs_youtube_cookies("ERROR: Private video"));
        assert!(!needs_youtube_cookies("ERROR: HTTP Error 404: Not Found"));
        assert!(is_container_compat_error(
            "Could not find tag for codec opus in stream #1"
        ));
        assert!(is_container_compat_error(
            "opus not supported in mp4 container"
        ));
        assert!(!is_container_compat_error("ERROR: Network unreachable"));
        assert!(is_temp_download_artifact(Path::new("/tmp/a.mp4.part")));
        assert!(is_temp_download_artifact(Path::new("/tmp/a.ytdl")));
        assert!(!is_temp_download_artifact(Path::new("/tmp/a.mp4")));
    }
}
