use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use parking_lot::Mutex;
use percent_encoding::percent_decode_str;
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, ETAG, LAST_MODIFIED, RANGE,
    RETRY_AFTER,
};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use url::Url;

use crate::error::{Error, Result};
use crate::types::Segment;

/// Result of probing a remote URL with a one-byte range request.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Probe {
    pub final_url: String,
    pub total_size: Option<u64>,
    pub resumable: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_type: Option<String>,
    pub disposition: Option<String>,
}

/// Global token-bucket speed limiter shared by every active transfer.
pub struct SpeedLimiter {
    rate: AtomicU64,
    bucket: Mutex<Bucket>,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

impl SpeedLimiter {
    pub fn new(rate: Option<u64>) -> Self {
        let rate = rate.unwrap_or(0);
        Self {
            rate: AtomicU64::new(rate),
            bucket: Mutex::new(Bucket {
                tokens: rate as f64,
                last: Instant::now(),
            }),
        }
    }

    pub fn set_rate(&self, rate: Option<u64>) {
        let rate = rate.unwrap_or(0);
        self.rate.store(rate, Ordering::Relaxed);
        let mut bucket = self.bucket.lock();
        bucket.tokens = rate as f64;
        bucket.last = Instant::now();
    }

    pub fn rate(&self) -> Option<u64> {
        match self.rate.load(Ordering::Relaxed) {
            0 => None,
            rate => Some(rate),
        }
    }

    /// Wait until `bytes` may be transferred. Returns immediately when unlimited.
    pub async fn acquire(&self, bytes: u64) {
        let mut remaining = bytes;
        while remaining > 0 {
            let granted = self
                .acquire_up_to(remaining, None, None)
                .await
                .expect("uncontrolled limiter acquisition cannot be interrupted");
            remaining -= granted;
        }
    }

    async fn acquire_up_to(
        &self,
        bytes: u64,
        pause: Option<&AtomicBool>,
        cancel: Option<&AtomicBool>,
    ) -> Result<u64> {
        if bytes == 0 {
            return Ok(0);
        }

        loop {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(Error::Cancelled);
            }
            if pause.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(Error::Paused);
            }

            let wait = {
                let mut bucket = self.bucket.lock();
                let rate = self.rate.load(Ordering::Relaxed);
                if rate == 0 {
                    return Ok(bytes);
                }

                let now = Instant::now();
                let elapsed = now.duration_since(bucket.last).as_secs_f64();
                bucket.last = now;
                let capacity = rate as f64;
                bucket.tokens = (bucket.tokens + elapsed * capacity).min(capacity);

                let target = bytes.min(rate) as f64;
                if bucket.tokens >= target {
                    bucket.tokens -= target;
                    return Ok(target as u64);
                }

                // Poll for control changes while tokens refill. The request is
                // capped at one bucket's capacity, so it can always complete.
                let missing = target - bucket.tokens;
                (missing / capacity).min(0.025)
            };

            tokio::time::sleep(Duration::from_secs_f64(wait.max(0.002))).await;
        }
    }

    #[cfg(test)]
    async fn acquire_all_with_control(
        &self,
        bytes: u64,
        pause: &AtomicBool,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let mut remaining = bytes;
        while remaining > 0 {
            let granted = self
                .acquire_up_to(remaining, Some(pause), Some(cancel))
                .await?;
            remaining -= granted;
        }
        Ok(())
    }
}

/// Return `true` for hop-by-hop, client-managed, or conditional headers that
/// must never be forwarded from arbitrary caller/extension header maps.
pub fn is_blocked_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "expect"
            | "te"
            | "trailer"
            | "upgrade"
            | "range"
            | "transfer-encoding"
            | "content-type"
            | "content-length"
            | "content-encoding"
            | "accept-encoding"
    ) || lower.starts_with("if-")
        || lower.starts_with("proxy-")
}

/// Sanitize and case-insensitively deduplicate request headers.
/// Returned keys are lowercased so each header name appears at most once
/// (last writer wins in input iteration order).
pub fn sanitize_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut sanitized = BTreeMap::new();
    for (name, value) in headers {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() || is_blocked_header(trimmed_name) {
            continue;
        }
        let Ok(header_name) = reqwest::header::HeaderName::from_bytes(trimmed_name.as_bytes())
        else {
            continue;
        };
        if reqwest::header::HeaderValue::from_str(value).is_err() {
            continue;
        }
        sanitized.insert(header_name.as_str().to_string(), value.clone());
    }
    sanitized
}

/// Apply user supplied headers to a request, ignoring malformed, blocked, and
/// duplicate (case-insensitive) entries.
pub fn apply_headers(
    mut request: reqwest::RequestBuilder,
    headers: &BTreeMap<String, String>,
) -> reqwest::RequestBuilder {
    for (name, value) in sanitize_headers(headers) {
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(&value),
        ) {
            request = request.header(name, value);
        }
    }
    request
}

/// Probe a URL using `Range: bytes=0-0` to discover size and resume support,
/// falling back to a plain `GET` when a server rejects range probes.
pub async fn probe(
    client: &Client,
    url: &str,
    headers: &BTreeMap<String, String>,
) -> Result<Probe> {
    let parsed = Url::parse(url)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Error::message("only http and https URLs are supported"));
    }

    match send_probe(client, parsed.clone(), headers, true).await {
        Ok(probe) => Ok(probe),
        Err(Error::Server(message)) if should_retry_plain_probe(&message) => {
            send_probe(client, parsed, headers, false).await
        }
        Err(error) => Err(error),
    }
}

fn parse_http_status_from_error(message: &str) -> Option<u16> {
    let rest = message.strip_prefix("server responded with HTTP ")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u16>().ok()
}

fn should_retry_plain_probe(message: &str) -> bool {
    matches!(
        parse_http_status_from_error(message),
        Some(400 | 403 | 405 | 406 | 416 | 429 | 500 | 501 | 502 | 503)
    )
}

async fn send_probe(
    client: &Client,
    parsed: Url,
    headers: &BTreeMap<String, String>,
    with_range: bool,
) -> Result<Probe> {
    let mut request = client.get(parsed).header(ACCEPT_ENCODING, "identity");
    if with_range {
        request = request.header(RANGE, "bytes=0-0");
    }
    let request = apply_headers(request, headers);

    let response = request.send().await?;
    let status = response.status();
    let final_url = response.url().to_string();
    let etag = header_string(response.headers(), ETAG);
    let last_modified = header_string(response.headers(), LAST_MODIFIED);
    let content_type = header_string(response.headers(), CONTENT_TYPE);
    let disposition = header_string(response.headers(), CONTENT_DISPOSITION);
    let content_range = header_string(response.headers(), CONTENT_RANGE);

    let mut probe = Probe {
        final_url,
        total_size: None,
        resumable: false,
        etag,
        last_modified,
        content_type,
        disposition,
    };

    match status {
        StatusCode::PARTIAL_CONTENT => {
            let (start, _end, total) = content_range
                .as_deref()
                .and_then(parse_content_range)
                .ok_or_else(|| {
                    Error::Server("server sent 206 without a valid Content-Range".into())
                })?;
            if start != Some(0) {
                return Err(Error::Server(
                    "server returned an unexpected range for the probe".into(),
                ));
            }
            probe.resumable = true;
            probe.total_size = total;
        }
        StatusCode::OK => {
            // The server ignored or did not receive a range request: single stream, no resume.
            probe.total_size = response.content_length();
        }
        StatusCode::RANGE_NOT_SATISFIABLE => {
            if let Some((_, _, total)) = content_range.as_deref().and_then(parse_content_range) {
                probe.resumable = true;
                probe.total_size = total;
            } else {
                return Err(Error::Server("server responded with HTTP 416".into()));
            }
        }
        other => {
            return Err(Error::Server(format!(
                "server responded with HTTP {}",
                other.as_u16()
            )));
        }
    }

    Ok(probe)
}

fn header_string(
    headers: &reqwest::header::HeaderMap,
    name: reqwest::header::HeaderName,
) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// Parse `bytes start-end/total`, `bytes start-end/*` or `bytes */total`.
fn parse_content_range(value: &str) -> Option<(Option<u64>, Option<u64>, Option<u64>)> {
    let trimmed = value.trim();
    let prefix = trimmed.get(..5)?;
    if !prefix.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let after_unit = trimmed.get(5..)?;
    if !after_unit.starts_with(|c: char| c.is_ascii_whitespace()) {
        return None;
    }
    let value = after_unit.trim();
    let (range, total) = value.split_once('/')?;
    let total = if total.trim() == "*" {
        None
    } else {
        total.trim().parse::<u64>().ok()
    };
    let range = range.trim();
    if range == "*" {
        return Some((None, None, total));
    }
    let (start, end) = range.split_once('-')?;
    Some((
        start.trim().parse::<u64>().ok(),
        end.trim().parse::<u64>().ok(),
        total,
    ))
}

/// Build evenly sized segments for a known total size.
pub fn build_segments(total: u64, max_connections: usize, chunk_size: u64) -> Vec<Segment> {
    if total == 0 {
        return Vec::new();
    }

    let chunk_size = chunk_size.max(64 * 1024);
    let chunks = total.div_ceil(chunk_size).max(1);
    let count = (max_connections.clamp(1, 32) as u64).min(chunks).max(1);
    let part = total.div_ceil(count);

    let mut segments = Vec::with_capacity(count as usize);
    let mut start = 0u64;
    while start < total {
        let end = (start + part).min(total) - 1;
        segments.push(Segment::new(start, Some(end)));
        start = end + 1;
    }
    segments
}

/// Shared state for an in-flight segmented transfer.
pub struct TransferContext<'a> {
    pub client: &'a Client,
    pub url: &'a str,
    pub headers: &'a BTreeMap<String, String>,
    pub resumable: bool,
    pub temp_path: &'a Path,
    pub limiter: &'a SpeedLimiter,
    pub pause: &'a AtomicBool,
    pub cancel: &'a AtomicBool,
    pub downloaded: &'a AtomicU64,
    pub segments: &'a Mutex<Vec<Segment>>,
}

const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug)]
struct AttemptFailure {
    error: Error,
    retry_after: Option<Duration>,
}

impl AttemptFailure {
    fn from_error(error: Error, retry_after: Option<Duration>) -> Self {
        Self { error, retry_after }
    }

    fn server(message: impl Into<String>, retry_after: Option<Duration>) -> Self {
        Self {
            error: Error::Server(message.into()),
            retry_after,
        }
    }
}

impl From<Error> for AttemptFailure {
    fn from(error: Error) -> Self {
        Self::from_error(error, None)
    }
}

impl From<reqwest::Error> for AttemptFailure {
    fn from(error: reqwest::Error) -> Self {
        Self::from_error(Error::Http(error), None)
    }
}

impl From<std::io::Error> for AttemptFailure {
    fn from(error: std::io::Error) -> Self {
        Self::from_error(Error::Io(error), None)
    }
}

enum TransferOutcome {
    Complete,
    FallbackSingleStream,
}

enum WorkerOutcome {
    Complete,
    FallbackSingleStream,
}

fn parse_retry_after(value: &str) -> Option<Duration> {
    let secs = value.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER))
}

async fn sleep_interruptible(
    duration: Duration,
    pause: &AtomicBool,
    cancel: &AtomicBool,
) -> Result<()> {
    let deadline = Instant::now() + duration;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if pause.load(Ordering::Relaxed) {
            return Err(Error::Paused);
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(());
        }
        tokio::time::sleep((deadline - now).min(Duration::from_millis(100))).await;
    }
}

/// Run all segments with at most `max_connections` concurrent workers.
pub async fn run_segments(ctx: &TransferContext<'_>, max_connections: usize) -> Result<()> {
    let fell_back = AtomicBool::new(false);
    run_segments_tracking_fallback(ctx, max_connections, &fell_back).await
}

/// Run all segments, recording in `fell_back` when a ranged transfer falls
/// back to a single non-ranged stream from offset 0.
pub async fn run_segments_tracking_fallback(
    ctx: &TransferContext<'_>,
    max_connections: usize,
    fell_back: &AtomicBool,
) -> Result<()> {
    let count = ctx.segments.lock().len();
    if count == 0 {
        return Ok(());
    }

    let abort_for_fallback = AtomicBool::new(false);
    let mut needs_fallback = false;
    {
        let concurrency = max_connections.clamp(1, 32).min(count);
        let tasks = futures_util::stream::iter(0..count)
            .map(|index| segment_worker(ctx, index, &abort_for_fallback))
            .buffer_unordered(concurrency);

        futures_util::pin_mut!(tasks);
        while let Some(result) = tasks.next().await {
            match result {
                Ok(WorkerOutcome::Complete) => {}
                Ok(WorkerOutcome::FallbackSingleStream) => {
                    needs_fallback = true;
                    break;
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(Error::Paused) => return Err(Error::Paused),
                Err(error) => {
                    if abort_for_fallback.load(Ordering::Relaxed) {
                        needs_fallback = true;
                        break;
                    }
                    return Err(error);
                }
            }
        }
    }

    if !needs_fallback {
        return Ok(());
    }

    if ctx.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    if ctx.pause.load(Ordering::Relaxed) {
        return Err(Error::Paused);
    }

    fell_back.store(true, Ordering::Relaxed);
    let total_end = {
        let segments = ctx.segments.lock();
        if segments.iter().any(|segment| segment.end.is_none()) {
            None
        } else {
            segments.iter().filter_map(|segment| segment.end).max()
        }
    };
    *ctx.segments.lock() = vec![Segment::new(0, total_end)];
    ctx.downloaded.store(0, Ordering::SeqCst);

    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .open(ctx.temp_path)
        .await?;
    file.set_len(0).await?;
    drop(file);

    let fallback_ctx = TransferContext {
        client: ctx.client,
        url: ctx.url,
        headers: ctx.headers,
        resumable: false,
        temp_path: ctx.temp_path,
        limiter: ctx.limiter,
        pause: ctx.pause,
        cancel: ctx.cancel,
        downloaded: ctx.downloaded,
        segments: ctx.segments,
    };
    let no_fallback = AtomicBool::new(false);
    segment_worker(&fallback_ctx, 0, &no_fallback).await?;
    Ok(())
}

async fn segment_worker(
    ctx: &TransferContext<'_>,
    index: usize,
    abort_for_fallback: &AtomicBool,
) -> Result<WorkerOutcome> {
    let mut attempts = 0u32;
    loop {
        if ctx.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if ctx.pause.load(Ordering::Relaxed) {
            return Err(Error::Paused);
        }
        if abort_for_fallback.load(Ordering::Relaxed) {
            return Ok(WorkerOutcome::FallbackSingleStream);
        }

        let (start, end, written) = {
            let segments = ctx.segments.lock();
            let segment = &segments[index];
            (segment.start, segment.end, segment.written)
        };

        if end
            .map(|end| written > end.saturating_sub(start))
            .unwrap_or(false)
        {
            return Ok(WorkerOutcome::Complete);
        }
        match transfer_once(ctx, index, start, end, written).await {
            Ok(TransferOutcome::Complete) => return Ok(WorkerOutcome::Complete),
            Ok(TransferOutcome::FallbackSingleStream) => {
                abort_for_fallback.store(true, Ordering::Relaxed);
                return Ok(WorkerOutcome::FallbackSingleStream);
            }
            Err(AttemptFailure {
                error: Error::Paused,
                ..
            }) => return Err(Error::Paused),
            Err(AttemptFailure {
                error: Error::Cancelled,
                ..
            }) => return Err(Error::Cancelled),
            Err(AttemptFailure { error, retry_after }) => {
                if abort_for_fallback.load(Ordering::Relaxed) {
                    return Ok(WorkerOutcome::FallbackSingleStream);
                }
                if !ctx.resumable {
                    // The server cannot resume; rewind this segment before retrying.
                    let rewind = {
                        let mut segments = ctx.segments.lock();
                        let segment = &mut segments[index];
                        let rewind = segment.written;
                        segment.written = 0;
                        rewind
                    };
                    if rewind > 0 {
                        ctx.downloaded.fetch_sub(rewind, Ordering::Relaxed);
                        if let Ok(file) = tokio::fs::OpenOptions::new()
                            .write(true)
                            .open(ctx.temp_path)
                            .await
                        {
                            let _ = file.set_len(0).await;
                        }
                    }
                }

                let current = {
                    let segments = ctx.segments.lock();
                    segments[index].written
                };
                if current > written {
                    attempts = 0;
                } else {
                    attempts += 1;
                }

                if attempts >= 4 || error_is_fatal(&error) {
                    return Err(error);
                }

                let backoff = retry_after
                    .unwrap_or_else(|| Duration::from_millis(400 * (1 << attempts.min(3))));
                sleep_interruptible(backoff, ctx.pause, ctx.cancel).await?;
            }
        }
    }
}

fn error_is_fatal(error: &Error) -> bool {
    match error {
        Error::Http(_) => false,
        Error::Server(message) => {
            if message.starts_with("remote server returned an HTML webpage") {
                return true;
            }
            if let Some(status) = parse_http_status_from_error(message) {
                if matches!(status, 408 | 429) {
                    return false;
                }
                return (400..500).contains(&status);
            }
            message.starts_with("server responded with HTTP 4")
        }
        _ => true,
    }
}

async fn transfer_once(
    ctx: &TransferContext<'_>,
    index: usize,
    start: u64,
    end: Option<u64>,
    written: u64,
) -> std::result::Result<TransferOutcome, AttemptFailure> {
    let expected = end.map(|end| end.saturating_sub(start) + 1);
    if let Some(expected) = expected {
        if written >= expected {
            return Ok(TransferOutcome::Complete);
        }
    }

    let range_start = start + written;
    let mut request = ctx.client.get(ctx.url).header(ACCEPT_ENCODING, "identity");
    request = apply_headers(request, ctx.headers);
    if ctx.resumable {
        if let Some(end) = end {
            request = request.header(RANGE, format!("bytes={range_start}-{end}"));
        }
    }

    let response = request.send().await?;
    let status = response.status();

    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        if expected
            .map(|expected| written >= expected)
            .unwrap_or(false)
        {
            return Ok(TransferOutcome::Complete);
        }
        if ctx.resumable && range_start == 0 {
            return Ok(TransferOutcome::FallbackSingleStream);
        }
        return Err(AttemptFailure::server(
            "server rejected the resume range (HTTP 416)",
            None,
        ));
    }

    if !status.is_success() {
        let retry_after = header_string(response.headers(), RETRY_AFTER)
            .as_deref()
            .and_then(parse_retry_after);
        return Err(AttemptFailure::server(
            format!("server responded with HTTP {}", status.as_u16()),
            retry_after,
        ));
    }

    if range_start == 0 && written == 0 {
        if let Some(ct) = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
        {
            let file_str = ctx.temp_path.to_string_lossy();
            // Temp files end in `.nextdm` (and older builds used `.part`),
            // so strip both before checking the intended extension.
            let clean_name = file_str
                .trim_end_matches(".nextdm")
                .trim_end_matches(".part");
            if let Some(error) = html_response_error(ct, clean_name) {
                return Err(error.into());
            }
        }
    }

    if ctx.resumable {
        if status == StatusCode::OK {
            return Ok(TransferOutcome::FallbackSingleStream);
        }
        if status != StatusCode::PARTIAL_CONTENT {
            return Err(AttemptFailure::server(
                "server did not honor the range request",
                None,
            ));
        }
        if let Some(value) = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
        {
            if let Some(response_start) = value.0 {
                if response_start != range_start {
                    return Err(AttemptFailure::server(
                        format!("server resumed at byte {response_start}, expected {range_start}"),
                        None,
                    ));
                }
            }
        }
    }

    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true);
    if !ctx.resumable {
        options.truncate(true);
    }
    let mut file = options.open(ctx.temp_path).await?;
    if ctx.resumable {
        file.seek(std::io::SeekFrom::Start(range_start)).await?;
    }

    let mut written = written;
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        if ctx.cancel.load(Ordering::Relaxed) {
            file.flush().await?;
            return Err(Error::Cancelled.into());
        }
        if ctx.pause.load(Ordering::Relaxed) {
            file.flush().await?;
            return Err(Error::Paused.into());
        }

        let chunk = chunk?;
        if chunk.is_empty() {
            continue;
        }
        let mut offset = 0usize;
        while offset < chunk.len() {
            let allowed = ctx
                .limiter
                .acquire_up_to(
                    (chunk.len() - offset) as u64,
                    Some(ctx.pause),
                    Some(ctx.cancel),
                )
                .await? as usize;
            if ctx.cancel.load(Ordering::Relaxed) {
                file.flush().await?;
                return Err(Error::Cancelled.into());
            }
            if ctx.pause.load(Ordering::Relaxed) {
                file.flush().await?;
                return Err(Error::Paused.into());
            }

            file.write_all(&chunk[offset..offset + allowed]).await?;
            offset += allowed;
            written += allowed as u64;
            ctx.downloaded.fetch_add(allowed as u64, Ordering::Relaxed);

            let mut segments = ctx.segments.lock();
            segments[index].written = written;
        }
    }

    file.flush().await?;

    if let Some(expected) = expected {
        if written < expected {
            return Err(AttemptFailure::server(
                format!("connection closed early ({written} of {expected} bytes)"),
                None,
            ));
        }
    }

    Ok(TransferOutcome::Complete)
}

/// Derive a file name from a URL when the server provides no hint.
pub fn file_name_from_url(url: &str) -> String {
    let Ok(parsed) = Url::parse(url) else {
        return "download".to_string();
    };
    let name = parsed
        .path_segments()
        .and_then(|segments| segments.filter(|segment| !segment.is_empty()).next_back())
        .map(|segment| percent_decode_str(segment).decode_utf8_lossy().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        "download".to_string()
    } else {
        name
    }
}

/// Pick the best available remote file name.
pub fn suggested_name(
    spec_name: Option<&str>,
    disposition: Option<&str>,
    url: &str,
    content_type: Option<&str>,
) -> String {
    let mut name = spec_name
        .map(str::to_string)
        .or_else(|| disposition.and_then(file_name_from_disposition))
        .unwrap_or_else(|| file_name_from_url(url));
    name = sanitize_file_name(&name);

    if Path::new(&name).extension().is_none() {
        if let Some(extension) = content_type.and_then(extension_for_mime) {
            name = format!("{name}.{extension}");
        }
    }
    name
}

fn split_disposition_params(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, ch) in value.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ';' {
            parts.push(&value[start..idx]);
            start = idx + ch.len_utf8();
        }
    }
    parts.push(&value[start..]);
    parts
}

fn unquote_disposition_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                } else {
                    out.push('\\');
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        trimmed.to_string()
    }
}

fn decode_ext_value(raw: &str) -> String {
    let mut iter = raw.splitn(3, '\'');
    let encoded = match (iter.next(), iter.next(), iter.next()) {
        (Some(charset), Some(_lang), Some(rest))
            if charset.eq_ignore_ascii_case("utf-8")
                || charset.eq_ignore_ascii_case("utf8")
                || charset.eq_ignore_ascii_case("iso-8859-1")
                || charset.eq_ignore_ascii_case("us-ascii")
                || charset.is_empty() =>
        {
            if charset.eq_ignore_ascii_case("iso-8859-1") {
                let bytes = percent_decode_str(rest).collect::<Vec<u8>>();
                return bytes.into_iter().map(char::from).collect();
            }
            rest
        }
        _ => raw,
    };
    // percent_decode_str performs standard %XX decoding without converting literal '+' to space.
    percent_decode_str(encoded).decode_utf8_lossy().to_string()
}

fn file_name_from_disposition(value: &str) -> Option<String> {
    let mut plain = None;
    let mut extended = None;
    for part in split_disposition_params(value) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = unquote_disposition_value(value);
        if key.eq_ignore_ascii_case("filename*") {
            let decoded = decode_ext_value(&value);
            if !decoded.trim().is_empty() {
                extended = Some(decoded);
            }
        } else if key.eq_ignore_ascii_case("filename") && !value.trim().is_empty() {
            plain = Some(value);
        }
    }
    extended.or(plain)
}

pub fn sanitize_file_name(name: &str) -> String {
    let mut cleaned: String = name
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();

    cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.chars().count() > 180 {
        cleaned = cleaned
            .chars()
            .take(180)
            .collect::<String>()
            .trim()
            .to_string();
    }
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "download".to_string();
    }
    cleaned
}

fn lowercase_extension(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
}

pub fn is_media_filename(name: &str) -> bool {
    matches!(
        lowercase_extension(name).as_deref(),
        Some(
            "mp4"
                | "mkv"
                | "webm"
                | "avi"
                | "mov"
                | "flv"
                | "wmv"
                | "ts"
                | "m4v"
                | "m4s"
                | "m3u8"
                | "mpd"
                | "3gp"
                | "mpeg"
                | "mpg"
                | "mp3"
                | "m4a"
                | "aac"
                | "wav"
                | "flac"
                | "ogg"
                | "opus"
        )
    )
}

pub fn is_non_html_download_filename(name: &str) -> bool {
    is_media_filename(name)
        || matches!(
            lowercase_extension(name).as_deref(),
            Some(
                "zip"
                    | "rar"
                    | "7z"
                    | "tar"
                    | "gz"
                    | "bz2"
                    | "xz"
                    | "zst"
                    | "iso"
                    | "deb"
                    | "rpm"
                    | "appimage"
                    | "exe"
                    | "msi"
                    | "dmg"
                    | "pkg"
                    | "apk"
                    | "pdf"
            )
        )
}

pub fn is_html_content_type(content_type: &str) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim()
        .to_ascii_lowercase();
    matches!(mime.as_str(), "text/html" | "application/xhtml+xml")
}

pub(crate) fn html_response_error(content_type: &str, file_name: &str) -> Option<Error> {
    if !is_html_content_type(content_type) || !is_non_html_download_filename(file_name) {
        return None;
    }
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim()
        .to_ascii_lowercase();
    if is_media_filename(file_name) {
        Some(Error::Server(format!(
            "remote server returned an HTML webpage ({mime}) instead of media content. For streaming or embedded video, please use the NextDM Video Extractor."
        )))
    } else {
        let display_name = Path::new(file_name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(file_name);
        Some(Error::Server(format!(
            "remote server returned an HTML webpage ({mime}) instead of the requested file ({display_name}). Check authentication or open the download link in your browser."
        )))
    }
}

fn extension_for_mime(content_type: &str) -> Option<&'static str> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim()
        .to_ascii_lowercase();
    Some(match mime.as_str() {
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "video/quicktime" => "mov",
        "video/mp2t" => "ts",
        "audio/mpeg" => "mp3",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/aac" => "aac",
        "audio/flac" => "flac",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/ogg" => "ogg",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/x-7z-compressed" => "7z",
        "application/x-rar-compressed" => "rar",
        "application/x-tar" => "tar",
        "application/gzip" => "gz",
        "application/x-iso9660-image" => "iso",
        "application/vnd.android.package-archive" => "apk",
        "application/x-msdownload" => "exe",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "text/plain" => "txt",
        "text/html" => "html",
        _ => return None,
    })
}

/// Content category used by the sidebar tree.
pub fn classify(name: &str) -> &'static str {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "flv" | "m4v" | "ts" | "mpg" | "mpeg" | "wmv"
        | "3gp" => "video",
        "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "opus" | "wma" => "music",
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso" | "tgz" | "zst" => "compressed",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "epub" | "mobi"
        | "odt" | "rtf" | "csv" => "documents",
        "exe" | "msi" | "deb" | "rpm" | "appimage" | "dmg" | "pkg" | "apk" | "sh" => "programs",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff" => "images",
        _ => "other",
    }
}

/// Avoid clobbering existing files by adding ` (1)`, ` (2)`, ...
pub fn unique_path(directory: &Path, name: &str) -> PathBuf {
    let candidate = directory.join(name);
    if !candidate.exists() {
        return candidate;
    }

    let path = Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("download");
    let extension = path.extension().and_then(|extension| extension.to_str());

    for index in 1..10_000u32 {
        let candidate = match extension {
            Some(extension) => format!("{stem} ({index}).{extension}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = directory.join(candidate);
        if !candidate.exists() {
            return candidate;
        }
    }

    directory.join(format!("{stem}-{}", uuid::Uuid::new_v4()))
}

/// Partial data lives next to the target file with a `.nextdm` suffix.
pub fn temp_path_for(final_path: &Path) -> PathBuf {
    let mut value = final_path.as_os_str().to_os_string();
    value.push(".nextdm");
    PathBuf::from(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn parses_content_range() {
        assert_eq!(
            parse_content_range("bytes 0-0/1234"),
            Some((Some(0), Some(0), Some(1234)))
        );
        assert_eq!(
            parse_content_range("bytes */99"),
            Some((None, None, Some(99)))
        );
        assert_eq!(parse_content_range("garbage"), None);
    }

    #[test]
    fn splits_evenly() {
        let segments = build_segments(10, 4, 1024);
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].total_len(), Some(10));

        let segments = build_segments(10 * 1024 * 1024, 4, 1024 * 1024);
        assert_eq!(segments.len(), 4);
        assert_eq!(
            segments.iter().map(|s| s.total_len().unwrap()).sum::<u64>(),
            10 * 1024 * 1024
        );
        assert_eq!(segments[0].start, 0);
        assert_eq!(segments.last().unwrap().end, Some(10 * 1024 * 1024 - 1));
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_file_name("../evil.txt"), "_evil.txt");
        assert_eq!(sanitize_file_name("   "), "download");
        assert_eq!(sanitize_file_name(".."), "download");
    }

    #[test]
    fn reads_disposition() {
        assert_eq!(
            file_name_from_disposition("attachment; filename=\"report.pdf\"; size=1"),
            Some("report.pdf".into())
        );
        assert_eq!(
            file_name_from_disposition("attachment; filename*=UTF-8''na%C3%AFve.txt"),
            Some("naïve.txt".into())
        );
    }

    #[test]
    fn reads_quoted_and_rfc5987_disposition() {
        assert_eq!(
            file_name_from_disposition("attachment; filename=\"a;b.pdf\"; size=12"),
            Some("a;b.pdf".into())
        );
        assert_eq!(
            file_name_from_disposition("attachment; filename=\"a\\\"b.pdf\""),
            Some("a\"b.pdf".into())
        );
        assert_eq!(
            file_name_from_disposition("attachment; filename*=utf-8''file%20name.zip"),
            Some("file name.zip".into())
        );
        assert_eq!(
            file_name_from_disposition("attachment; FILENAME*=UTF-8'en'file.pdf"),
            Some("file.pdf".into())
        );
        assert_eq!(
            file_name_from_disposition("attachment; filename*=UTF-8'en'a+b%20c.pdf"),
            Some("a+b c.pdf".into())
        );
        assert_eq!(
            file_name_from_disposition(
                "attachment; filename*=utf-8''real.pdf; filename=\"fallback.pdf\""
            ),
            Some("real.pdf".into())
        );
        assert_eq!(
            file_name_from_disposition("attachment; filename*=utf-8''; filename=\"fallback.pdf\""),
            Some("fallback.pdf".into())
        );
        assert_eq!(
            file_name_from_disposition("attachment; filename*=ISO-8859-1''caf%E9.pdf"),
            Some("café.pdf".into())
        );
    }

    #[test]
    fn sanitizes_and_deduplicates_headers() {
        let input = BTreeMap::from([
            ("Host".to_string(), "evil.example".to_string()),
            ("Connection".to_string(), "keep-alive".to_string()),
            ("Keep-Alive".to_string(), "timeout=5".to_string()),
            ("Expect".to_string(), "100-continue".to_string()),
            ("TE".to_string(), "trailers".to_string()),
            ("Trailer".to_string(), "Expires".to_string()),
            ("Upgrade".to_string(), "h2c".to_string()),
            ("Range".to_string(), "bytes=0-10".to_string()),
            ("Transfer-Encoding".to_string(), "chunked".to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Content-Length".to_string(), "42".to_string()),
            ("Content-Encoding".to_string(), "gzip".to_string()),
            ("Accept-Encoding".to_string(), "br".to_string()),
            ("If-Range".to_string(), "\"abc\"".to_string()),
            (
                "if-modified-since".to_string(),
                "Wed, 21 Oct 2015".to_string(),
            ),
            ("IF-NONE-MATCH".to_string(), "\"def\"".to_string()),
            ("Proxy-Authorization".to_string(), "Basic xxx".to_string()),
            ("proxy-connection".to_string(), "keep-alive".to_string()),
            (
                "Referer".to_string(),
                "https://example.com/page".to_string(),
            ),
            ("User-Agent".to_string(), "CustomUA/1.0".to_string()),
            ("Cookie".to_string(), "a=1".to_string()),
            ("Authorization".to_string(), "Bearer tok".to_string()),
            ("Accept-Language".to_string(), "en-US".to_string()),
            ("X-Token".to_string(), "old".to_string()),
            ("x-token".to_string(), "new".to_string()),
        ]);

        let sanitized = sanitize_headers(&input);
        assert_eq!(sanitized.len(), 6);
        assert_eq!(
            sanitized.get("referer").map(String::as_str),
            Some("https://example.com/page")
        );
        assert!(!sanitized.contains_key("origin"));
        assert_eq!(
            sanitized.get("user-agent").map(String::as_str),
            Some("CustomUA/1.0")
        );
        assert_eq!(sanitized.get("cookie").map(String::as_str), Some("a=1"));
        assert_eq!(
            sanitized.get("authorization").map(String::as_str),
            Some("Bearer tok")
        );
        assert_eq!(
            sanitized.get("accept-language").map(String::as_str),
            Some("en-US")
        );
        assert_eq!(sanitized.get("x-token").map(String::as_str), Some("new"));
    }

    #[test]
    fn html_guard_covers_media_and_binary_extensions() {
        assert!(is_html_content_type("text/html; charset=utf-8"));
        assert!(is_html_content_type("APPLICATION/XHTML+XML"));
        assert!(!is_html_content_type("application/octet-stream"));
        assert!(!is_html_content_type("text/html-custom"));

        for name in [
            "archive.zip",
            "part.rar",
            "pack.7z",
            "backup.tar",
            "bundle.gz",
            "data.bz2",
            "data.xz",
            "data.zst",
            "disk.iso",
            "pkg.deb",
            "pkg.rpm",
            "tool.AppImage",
            "setup.exe",
            "setup.msi",
            "disk.dmg",
            "inst.pkg",
            "app.apk",
            "doc.pdf",
            "song.mp3",
            "song.m4a",
            "song.flac",
            "song.wav",
            "song.ogg",
            "song.opus",
            "song.aac",
            "clip.mp4",
            "clip.mkv",
            "clip.webm",
            "clip.mov",
            "clip.avi",
            "clip.flv",
            "seg.m4s",
            "list.m3u8",
            "manifest.mpd",
            "old.3gp",
            "old.mpeg",
            "old.mpg",
        ] {
            assert!(
                is_non_html_download_filename(name),
                "expected guard for {name}"
            );
            let err = html_response_error("text/html; charset=utf-8", name)
                .expect("expected HTML guard error");
            assert!(err.to_string().contains("HTML webpage"));
        }

        assert!(html_response_error("application/xhtml+xml", "archive.zip").is_some());
        assert!(html_response_error("text/html", "index.html").is_none());
        assert!(html_response_error("text/html", "notes.txt").is_none());
        assert!(html_response_error("application/zip", "archive.zip").is_none());
    }

    #[test]
    fn retry_policy_and_probe_status_rules() {
        for status in [408, 429, 500, 502, 503] {
            assert!(
                !error_is_fatal(&Error::Server(format!(
                    "server responded with HTTP {status}"
                ))),
                "expected HTTP {status} to be retryable"
            );
        }
        for status in [400, 401, 403, 404, 405] {
            assert!(
                error_is_fatal(&Error::Server(format!(
                    "server responded with HTTP {status}"
                ))),
                "expected HTTP {status} to be fatal"
            );
        }
        assert!(error_is_fatal(&Error::Server(
            "remote server returned an HTML webpage (text/html) instead of media content.".into()
        )));

        for status in [400, 403, 405, 406, 416, 429, 500, 501, 502, 503] {
            assert!(
                should_retry_plain_probe(&format!("server responded with HTTP {status}")),
                "expected plain probe retry for HTTP {status}"
            );
        }
        assert!(!should_retry_plain_probe("server responded with HTTP 404"));
        assert!(!should_retry_plain_probe("server responded with HTTP 401"));

        assert_eq!(parse_retry_after("5"), Some(Duration::from_secs(5)));
        assert_eq!(parse_retry_after("120"), Some(Duration::from_secs(30)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);

        assert_eq!(
            parse_content_range("Bytes 0-1023/4096"),
            Some((Some(0), Some(1023), Some(4096)))
        );
        assert_eq!(parse_content_range("bytesfoo 0-0/1"), None);
    }

    #[test]
    fn classifies_extensions() {
        assert_eq!(classify("movie.MP4"), "video");
        assert_eq!(classify("song.mp3"), "music");
        assert_eq!(classify("archive.7z"), "compressed");
        assert_eq!(classify("unknown.bin"), "other");
    }

    #[tokio::test]
    async fn limiter_accepts_a_chunk_larger_than_its_rate() {
        let limiter = SpeedLimiter::new(Some(8_000));
        let pause = AtomicBool::new(false);
        let cancel = AtomicBool::new(false);
        tokio::time::timeout(
            Duration::from_secs(3),
            limiter.acquire_all_with_control(16_000, &pause, &cancel),
        )
        .await
        .expect("oversized acquisition waited forever")
        .expect("acquisition should complete");
    }

    #[tokio::test]
    async fn limiter_wait_is_interruptible_by_pause_and_cancel() {
        for cancel_download in [false, true] {
            let limiter = Arc::new(SpeedLimiter::new(Some(1_024)));
            let pause = Arc::new(AtomicBool::new(false));
            let cancel = Arc::new(AtomicBool::new(false));
            let task_limiter = limiter.clone();
            let task_pause = pause.clone();
            let task_cancel = cancel.clone();
            let task = tokio::spawn(async move {
                task_limiter
                    .acquire_all_with_control(1_000_000, &task_pause, &task_cancel)
                    .await
            });

            tokio::time::sleep(Duration::from_millis(50)).await;
            if cancel_download {
                cancel.store(true, Ordering::Relaxed);
            } else {
                pause.store(true, Ordering::Relaxed);
            }

            let result = tokio::time::timeout(Duration::from_millis(250), task)
                .await
                .expect("limiter ignored a control change")
                .expect("limiter task panicked");
            match (cancel_download, result) {
                (true, Err(Error::Cancelled)) | (false, Err(Error::Paused)) => {}
                (_, unexpected) => panic!("unexpected limiter result: {unexpected:?}"),
            }
        }
    }
}
