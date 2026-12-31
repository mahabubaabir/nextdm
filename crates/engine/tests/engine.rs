//! Integration tests for the segmented download engine.
//!
//! A small local HTTP server supports (or deliberately ignores) range
//! requests, so the tests exercise real sockets rather than mocks.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use nextdm_engine::{DownloadSpec, DownloadStatus, Engine, EngineConfig, EngineEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

#[derive(Clone)]
struct ServerConfig {
    data: Arc<Vec<u8>>,
    ranges: bool,
    reject_range_403: bool,
    chunk_delay: Duration,
    resume_requests: Arc<AtomicUsize>,
    /// Return `text/html` for full-body requests while keeping the initial
    /// probe response non-HTML, so the download record can be created first.
    html_for_full_body: bool,
}

impl ServerConfig {
    fn new(data: Vec<u8>, ranges: bool) -> Self {
        Self {
            data: Arc::new(data),
            ranges,
            reject_range_403: false,
            chunk_delay: Duration::ZERO,
            resume_requests: Arc::new(AtomicUsize::new(0)),
            html_for_full_body: false,
        }
    }

    fn reject_range_403(mut self) -> Self {
        self.reject_range_403 = true;
        self
    }

    fn delayed(mut self, delay: Duration) -> Self {
        self.chunk_delay = delay;
        self
    }

    fn html_for_full_body(mut self) -> Self {
        self.html_for_full_body = true;
        self
    }
}

async fn spawn_server(config: ServerConfig) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let config = config.clone();
            tokio::spawn(async move {
                let _ = serve(&mut socket, config).await;
            });
        }
    });
    format!("http://{address}")
}

async fn serve(socket: &mut tokio::net::TcpStream, config: ServerConfig) -> std::io::Result<()> {
    let mut request = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let read = socket.read(&mut buffer).await?;
        if read == 0 {
            return Ok(());
        }
        request.extend_from_slice(&buffer[..read]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if request.len() > 64 * 1024 {
            return Ok(());
        }
    }

    let text = String::from_utf8_lossy(&request);
    let mut range = None;
    for line in text.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("range") {
            range = parse_range(value.trim());
        }
    }

    let total = config.data.len() as u64;
    let full = &config.data[..];

    let (status, body, content_range) = match range {
        Some(_) if config.reject_range_403 => ("403 Forbidden", &[][..], None),
        Some((start, end)) if config.ranges => {
            if start >= total {
                (
                    "416 Range Not Satisfiable",
                    &[][..],
                    Some(format!("bytes */{total}")),
                )
            } else {
                if start > 0 {
                    config.resume_requests.fetch_add(1, Ordering::SeqCst);
                }
                let end = end.unwrap_or(total - 1).min(total - 1);
                let body = &full[start as usize..=end as usize];
                (
                    "206 Partial Content",
                    body,
                    Some(format!("bytes {start}-{end}/{total}")),
                )
            }
        }
        _ => ("200 OK", full, None),
    };

    let is_probe = matches!(range, Some((0, Some(0))));
    let content_type = if config.html_for_full_body && !is_probe {
        "text/html; charset=utf-8"
    } else {
        "application/octet-stream"
    };

    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\n\
         Content-Disposition: attachment; filename=\"payload.bin\"\r\n\
         Accept-Ranges: bytes\r\nETag: \"nextdm-test-v1\"\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(range) = content_range {
        head.push_str(&format!("Content-Range: {range}\r\n"));
    }
    head.push_str("\r\n");
    socket.write_all(head.as_bytes()).await?;

    for chunk in body.chunks(16 * 1024) {
        if !config.chunk_delay.is_zero() {
            tokio::time::sleep(config.chunk_delay).await;
        }
        socket.write_all(chunk).await?;
    }
    let _ = socket.shutdown().await;
    Ok(())
}

fn parse_range(value: &str) -> Option<(u64, Option<u64>)> {
    let value = value.strip_prefix("bytes=")?;
    let (start, end) = value.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let end = end.trim().parse().ok();
    Some((start, end))
}

fn payload(size: usize) -> Vec<u8> {
    (0..size)
        .map(|index| ((index % 251) as u8).wrapping_mul(31))
        .collect()
}

fn config(temp: &tempfile::TempDir) -> EngineConfig {
    EngineConfig::new(temp.path().join("data"), temp.path().join("downloads"))
}

#[test]
fn settings_import_rejects_invalid_values_without_partial_updates() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();
    let new_directory = temp.path().join("must-not-be-created");
    engine
        .set_setting("theme", serde_json::json!("classic"))
        .unwrap();

    let settings = BTreeMap::from([
        ("theme".to_string(), serde_json::json!("dark")),
        ("max_connections".to_string(), serde_json::json!("many")),
        (
            "default_dir".to_string(),
            serde_json::json!(new_directory.to_string_lossy().to_string()),
        ),
    ]);
    let error = engine.import_settings(settings).unwrap_err();

    assert!(error.to_string().contains("max_connections"));
    assert_eq!(
        engine.setting("theme").unwrap(),
        Some(serde_json::json!("classic"))
    );
    assert!(!new_directory.exists());
}

#[test]
fn settings_import_applies_runtime_values_after_validation() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();
    let new_directory = temp.path().join("restored-downloads");
    let settings = BTreeMap::from([
        ("theme".to_string(), serde_json::json!("dark")),
        ("speed_limit".to_string(), serde_json::json!(0)),
        ("max_connections".to_string(), serde_json::json!(64)),
        (
            "default_dir".to_string(),
            serde_json::json!(new_directory.to_string_lossy().to_string()),
        ),
    ]);

    engine.import_settings(settings).unwrap();

    assert_eq!(engine.speed_limit(), None);
    assert_eq!(engine.max_connections(), 32);
    assert_eq!(engine.default_dir(), new_directory);
    assert_eq!(
        engine.setting("max_connections").unwrap(),
        Some(serde_json::json!(32))
    );
}

async fn wait_for_status(
    engine: &Engine,
    id: Uuid,
    status: DownloadStatus,
    seconds: u64,
) -> nextdm_engine::DownloadInfo {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(info) = engine.get(id).unwrap() {
            if info.status == status {
                return info;
            }
            if info.status == DownloadStatus::Error {
                panic!("download failed: {:?}", info.error);
            }
        }
        if Instant::now() >= deadline {
            let info = engine.get(id).unwrap();
            panic!("timed out waiting for {status:?}, last state: {info:?}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_segmented_file() {
    let data = payload(2 * 1024 * 1024);
    let url = spawn_server(ServerConfig::new(data.clone(), true)).await;
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();

    let info = engine.add(DownloadSpec::new(url.clone())).await.unwrap();
    let info = wait_for_status(&engine, info.id, DownloadStatus::Completed, 20).await;

    assert!(info.resumable);
    assert_eq!(info.total_size, Some(data.len() as u64));
    assert_eq!(info.downloaded, data.len() as u64);
    assert_eq!(info.file_name, "payload.bin");
    assert_eq!(std::fs::read(&info.path).unwrap(), data);
    assert!(!info.temp_path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pauses_and_resumes_without_relisting() {
    let data = payload(8 * 1024 * 1024);
    let server = ServerConfig::new(data.clone(), true).delayed(Duration::from_millis(18));
    let resume_requests = server.resume_requests.clone();
    let url = spawn_server(server).await;
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();
    let mut events = engine.subscribe();

    let mut spec = DownloadSpec::new(url);
    spec.max_connections = Some(4);
    let info = engine.add(spec).await.unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("no progress events")
            .expect("event channel closed");
        if let EngineEvent::Progress { downloaded, .. } = event {
            if downloaded > 800 * 1024 {
                break;
            }
        }
        if Instant::now() >= deadline {
            panic!("download finished before it could be paused");
        }
    }

    engine.pause(info.id).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;

    let paused = engine.get(info.id).unwrap().unwrap();
    assert_eq!(paused.status, DownloadStatus::Paused);
    assert!(paused.downloaded > 0);
    assert!(paused.temp_path.exists());

    engine.resume(info.id).unwrap();
    let completed = wait_for_status(&engine, info.id, DownloadStatus::Completed, 30).await;

    assert_eq!(std::fs::read(&completed.path).unwrap(), data);
    assert!(
        resume_requests.load(Ordering::SeqCst) > 0,
        "expected the server to receive a mid-file range request"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn persists_queue_across_restarts() {
    let url = spawn_server(ServerConfig::new(payload(4096), true)).await;
    let temp = tempfile::tempdir().unwrap();

    let id = {
        let engine = Engine::new(config(&temp)).unwrap();
        let mut spec = DownloadSpec::new(url.clone());
        spec.start_immediately = false;
        let info = engine.add(spec).await.unwrap();
        assert_eq!(info.status, DownloadStatus::Queued);
        info.id
    };

    let engine = Engine::new(config(&temp)).unwrap();
    let downloads = engine.list().unwrap();
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].id, id);
    assert_eq!(downloads[0].url, url);
    assert_eq!(downloads[0].status, DownloadStatus::Queued);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn falls_back_for_servers_without_ranges() {
    let data = payload(512 * 1024);
    let url = spawn_server(ServerConfig::new(data.clone(), false)).await;
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();

    let info = engine.add(DownloadSpec::new(url)).await.unwrap();
    assert!(!info.resumable);
    let info = wait_for_status(&engine, info.id, DownloadStatus::Completed, 20).await;
    assert_eq!(std::fs::read(&info.path).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_response_chunks_larger_than_the_speed_limit() {
    let data = payload(16 * 1024);
    let url = spawn_server(ServerConfig::new(data.clone(), true)).await;
    let temp = tempfile::tempdir().unwrap();
    let mut engine_config = config(&temp);
    engine_config.speed_limit = Some(8 * 1024);
    let engine = Engine::new(engine_config).unwrap();

    let info = engine.add(DownloadSpec::new(url)).await.unwrap();
    let completed = wait_for_status(&engine, info.id, DownloadStatus::Completed, 5).await;

    assert_eq!(std::fs::read(completed.path).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_removes_partial_file() {
    let data = payload(8 * 1024 * 1024);
    let url = spawn_server(ServerConfig::new(data, true).delayed(Duration::from_millis(18))).await;
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();
    let mut events = engine.subscribe();

    let info = engine.add(DownloadSpec::new(url)).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("no progress events")
            .expect("event channel closed");
        if let EngineEvent::Progress { downloaded, .. } = event {
            if downloaded > 100 * 1024 {
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
    }

    let paused = engine.get(info.id).unwrap().unwrap();
    let temp_path = paused.temp_path.clone();
    engine.cancel(info.id).unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;

    let cancelled = engine.get(info.id).unwrap().unwrap();
    assert_eq!(cancelled.status, DownloadStatus::Cancelled);
    assert!(!temp_path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_downloads_are_not_resumed_as_http() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();

    let info = engine
        .create_media_download(
            "https://www.youtube.com/watch?v=example".to_string(),
            "bad/title.mp4".to_string(),
            temp.path().join("downloads"),
            None,
        )
        .unwrap();

    assert!(info.media);
    assert_eq!(info.file_name, "bad_title.mp4");
    assert!(
        !info.temp_path.to_string_lossy().contains("bad/title"),
        "media temp path must not contain the unsanitized title"
    );

    let resumed = engine.resume_pending().unwrap();
    assert_eq!(resumed, 0, "media downloads must not enter the HTTP engine");

    let stored = engine.get(info.id).unwrap().unwrap();
    assert_eq!(stored.status, DownloadStatus::Error);
    assert!(
        stored
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("interrupted"),
        "unexpected error: {:?}",
        stored.error
    );
    assert!(engine.start(info.id).is_err());
    assert!(engine.resume(info.id).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejects_html_served_for_media_file() {
    let body = b"<!DOCTYPE html><html>blocked</html>".to_vec();
    let url = spawn_server(ServerConfig::new(body, false).html_for_full_body()).await;
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();

    let mut spec = DownloadSpec::new(url);
    spec.file_name = Some("video.mp4".to_string());
    spec.start_immediately = false;
    let info = engine.add(spec).await.unwrap();
    assert_eq!(info.file_name, "video.mp4");
    engine.start(info.id).unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let current = engine.get(info.id).unwrap().unwrap();
        if current.status == DownloadStatus::Error {
            assert!(
                current
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains("HTML webpage"),
                "unexpected error: {:?}",
                current.error
            );
            break;
        }
        if current.status == DownloadStatus::Completed {
            panic!("HTML page was saved as a media file");
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for the HTML guard, last state: {current:?}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert!(!temp.path().join("downloads").join("video.mp4").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removed_or_cancelled_media_download_is_not_resurrected() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();
    let media_dir = temp.path().join("downloads");
    std::fs::create_dir_all(&media_dir).unwrap();
    let finished_file = media_dir.join("finished.mp4");
    std::fs::write(&finished_file, b"mp4bytes").unwrap();

    // Removed while yt-dlp is still finishing must not resurrect via register_completed_file.
    let removed = engine
        .create_media_download(
            "https://www.youtube.com/watch?v=removed".to_string(),
            "removed.mp4".to_string(),
            media_dir.clone(),
            None,
        )
        .unwrap();
    engine.remove(removed.id, false).unwrap();
    assert!(
        engine
            .complete_media_download(removed.id, finished_file.clone())
            .is_err()
    );
    assert!(engine.get(removed.id).unwrap().is_none());

    // Cancelled media job must stay Cancelled even if progress/failure/completion callbacks fire later.
    let cancelled = engine
        .create_media_download(
            "https://www.youtube.com/watch?v=cancelled".to_string(),
            "cancelled.mp4".to_string(),
            media_dir,
            None,
        )
        .unwrap();
    engine.cancel(cancelled.id).unwrap();
    engine
        .update_media_progress(cancelled.id, 128, Some(1024), 64, Some(10))
        .unwrap();
    engine
        .fail_media_download(cancelled.id, "process killed".to_string())
        .unwrap();
    assert!(
        engine
            .complete_media_download(cancelled.id, finished_file)
            .is_err()
    );
    assert_eq!(
        engine.get(cancelled.id).unwrap().unwrap().status,
        DownloadStatus::Cancelled
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn range_rejected_origin_falls_back_to_plain_get() {
    let body = payload(256 * 1024);
    let url = spawn_server(ServerConfig::new(body.clone(), false).reject_range_403()).await;
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();

    let mut spec = DownloadSpec::new(url);
    spec.file_name = Some("fallback.bin".to_string());
    let info = engine.add(spec).await.unwrap();
    assert!(!info.resumable);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let current = engine.get(info.id).unwrap().unwrap();
        if current.status == DownloadStatus::Completed {
            assert_eq!(std::fs::read(current.path).unwrap(), body);
            break;
        }
        if current.status == DownloadStatus::Error {
            panic!("download failed unexpectedly: {:?}", current.error);
        }
        assert!(Instant::now() < deadline, "timed out: {current:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn read_http_headers(
    socket: &mut tokio::net::TcpStream,
) -> std::io::Result<Vec<(String, String)>> {
    let mut request = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let read = socket.read(&mut buffer).await?;
        if read == 0 {
            return Ok(Vec::new());
        }
        request.extend_from_slice(&buffer[..read]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if request.len() > 64 * 1024 {
            return Ok(Vec::new());
        }
    }

    let text = String::from_utf8_lossy(&request);
    Ok(text
        .lines()
        .skip(1)
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_accepts_wider_206_and_sanitizes_headers() {
    let data = Arc::new(payload(4096));
    let observed = Arc::new(parking_lot::Mutex::new(Vec::<(String, String)>::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address: SocketAddr = listener.local_addr().unwrap();
    let server_data = data.clone();
    let server_observed = observed.clone();
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let headers = read_http_headers(&mut socket).await.unwrap_or_default();
            *server_observed.lock() = headers;
            let total = server_data.len();
            let slice = &server_data[..1024];
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\
                 Content-Range: bytes 0-1023/{total}\r\nConnection: close\r\n\r\n",
                slice.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(slice).await;
            let _ = socket.shutdown().await;
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();
    let headers = BTreeMap::from([
        ("Host".to_string(), "spoofed.example".to_string()),
        ("Range".to_string(), "bytes=10-20".to_string()),
        ("If-None-Match".to_string(), "\"abc\"".to_string()),
        ("Cookie".to_string(), "a=1".to_string()),
        ("cookie".to_string(), "b=2".to_string()),
        (
            "Referer".to_string(),
            "https://origin.example/page".to_string(),
        ),
    ]);

    let result = engine
        .probe_url_with_headers(&format!("http://{address}/wide.bin"), &headers)
        .await
        .unwrap();
    assert!(result.resumable);
    assert_eq!(result.total_size, Some(data.len() as u64));

    let seen = observed.lock().clone();
    assert!(
        seen.iter().any(|(k, v)| k == "range" && v == "bytes=0-0"),
        "expected probe range to stay bytes=0-0, got {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|(k, v)| k == "host" && v == &address.to_string()),
        "expected real Host header, got {seen:?}"
    );
    assert!(!seen.iter().any(|(k, _)| k == "if-none-match"));
    let cookie_headers: Vec<&str> = seen
        .iter()
        .filter(|(k, _)| k == "cookie")
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(cookie_headers, vec!["b=2"]);
    assert!(
        seen.iter()
            .any(|(k, v)| k == "referer" && v == "https://origin.example/page")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejects_html_served_for_zip_and_streaming_files() {
    let body = b"<!DOCTYPE html><html>login</html>".to_vec();
    let url = spawn_server(ServerConfig::new(body, false).html_for_full_body()).await;
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();

    for name in ["archive.zip", "chunk.m4s", "playlist.m3u8"] {
        let mut spec = DownloadSpec::new(url.clone());
        spec.file_name = Some(name.to_string());
        let info = engine.add(spec).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let current = engine.get(info.id).unwrap().unwrap();
            if current.status == DownloadStatus::Error {
                assert!(
                    current
                        .error
                        .as_deref()
                        .unwrap_or_default()
                        .contains("HTML webpage"),
                    "unexpected error for {name}: {:?}",
                    current.error
                );
                break;
            }
            if current.status == DownloadStatus::Completed {
                panic!("HTML page was saved as {name}");
            }
            assert!(
                Instant::now() < deadline,
                "timed out for {name}: {current:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retries_429_with_retry_after_and_completes() {
    let data = Arc::new(payload(64 * 1024));
    let full_requests = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address: SocketAddr = listener.local_addr().unwrap();
    let server_data = data.clone();
    let server_full_requests = full_requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let data = server_data.clone();
            let full_requests = server_full_requests.clone();
            tokio::spawn(async move {
                let headers = read_http_headers(&mut socket).await.unwrap_or_default();
                let is_probe = headers
                    .iter()
                    .any(|(k, v)| k == "range" && v == "bytes=0-0");
                let head = if is_probe {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                        data.len()
                    )
                } else {
                    let count = full_requests.fetch_add(1, Ordering::SeqCst);
                    if count == 0 {
                        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                            data.len()
                        )
                    }
                };
                let _ = socket.write_all(head.as_bytes()).await;
                if head.starts_with("HTTP/1.1 200 OK") {
                    let _ = socket.write_all(&data).await;
                }
                let _ = socket.shutdown().await;
            });
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::new(config(&temp)).unwrap();
    let mut spec = DownloadSpec::new(format!("http://{address}/throttled.bin"));
    spec.file_name = Some("throttled.bin".to_string());
    let info = engine.add(spec).await.unwrap();
    let completed = wait_for_status(&engine, info.id, DownloadStatus::Completed, 10).await;
    assert_eq!(std::fs::read(completed.path).unwrap(), *data);
    assert!(full_requests.load(Ordering::SeqCst) >= 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ranged_200_response_falls_back_to_single_stream() {
    let data = Arc::new(payload(4 * 1024 * 1024));
    let non_ranged_requests = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address: SocketAddr = listener.local_addr().unwrap();
    let server_data = data.clone();
    let server_non_ranged = non_ranged_requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let data = server_data.clone();
            let non_ranged = server_non_ranged.clone();
            tokio::spawn(async move {
                let headers = read_http_headers(&mut socket).await.unwrap_or_default();
                let range = headers
                    .iter()
                    .find(|(k, _)| k == "range")
                    .map(|(_, v)| v.as_str());
                match range {
                    Some("bytes=0-0") => {
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nContent-Type: application/octet-stream\r\n\
                             Content-Range: bytes 0-0/{}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = socket.write_all(head.as_bytes()).await;
                        let _ = socket.write_all(&data[..1]).await;
                    }
                    Some(_) => {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = socket.write_all(head.as_bytes()).await;
                        let _ = socket.write_all(&data).await;
                    }
                    None => {
                        non_ranged.fetch_add(1, Ordering::SeqCst);
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = socket.write_all(head.as_bytes()).await;
                        let _ = socket.write_all(&data).await;
                    }
                }
                let _ = socket.shutdown().await;
            });
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let mut engine_config = config(&temp);
    engine_config.chunk_size = 1024 * 1024;
    let engine = Engine::new(engine_config).unwrap();
    let mut spec = DownloadSpec::new(format!("http://{address}/fallback200.bin"));
    spec.max_connections = Some(4);
    let info = engine.add(spec).await.unwrap();
    assert!(info.resumable);
    let completed = wait_for_status(&engine, info.id, DownloadStatus::Completed, 20).await;
    assert_eq!(std::fs::read(completed.path).unwrap(), *data);
    assert!(!completed.resumable);
    assert!(non_ranged_requests.load(Ordering::SeqCst) >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn segments_use_final_url_without_leaking_cross_host_credentials() {
    let data = Arc::new(payload(4 * 1024 * 1024));
    let cdn_leaked = Arc::new(AtomicUsize::new(0));
    let cdn_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cdn_addr: SocketAddr = cdn_listener.local_addr().unwrap();
    let cdn_data = data.clone();
    let cdn_leaked_srv = cdn_leaked.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = cdn_listener.accept().await else {
                break;
            };
            let data = cdn_data.clone();
            let leaked = cdn_leaked_srv.clone();
            tokio::spawn(async move {
                let headers = read_http_headers(&mut socket).await.unwrap_or_default();
                if headers
                    .iter()
                    .any(|(k, _)| k == "cookie" || k == "authorization")
                {
                    leaked.fetch_add(1, Ordering::SeqCst);
                }
                let range = headers
                    .iter()
                    .find(|(k, _)| k == "range")
                    .and_then(|(_, v)| parse_range(v));
                let total = data.len() as u64;
                if let Some((start, end)) = range {
                    let end = end.unwrap_or(total - 1).min(total - 1);
                    let body = &data[start as usize..=end as usize];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\
                         Content-Range: bytes {start}-{end}/{total}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(body).await;
                }
                let _ = socket.shutdown().await;
            });
        }
    });

    let origin_hits = Arc::new(AtomicUsize::new(0));
    let origin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr: SocketAddr = origin_listener.local_addr().unwrap();
    let origin_hits_srv = origin_hits.clone();
    let target = format!("http://{cdn_addr}/payload.bin");
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = origin_listener.accept().await else {
                break;
            };
            let hits = origin_hits_srv.clone();
            let location = target.clone();
            tokio::spawn(async move {
                let _ = read_http_headers(&mut socket).await;
                hits.fetch_add(1, Ordering::SeqCst);
                let head = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let mut engine_config = config(&temp);
    engine_config.chunk_size = 1024 * 1024;
    let engine = Engine::new(engine_config).unwrap();
    let mut spec = DownloadSpec::new(format!("http://{origin_addr}/download"));
    spec.cookies = Some("session=secret".to_string());
    spec.headers
        .insert("Authorization".to_string(), "Bearer secret".to_string());
    spec.max_connections = Some(4);
    let info = engine.add(spec).await.unwrap();
    let completed = wait_for_status(&engine, info.id, DownloadStatus::Completed, 20).await;

    assert_eq!(std::fs::read(completed.path).unwrap(), *data);
    assert_eq!(
        origin_hits.load(Ordering::SeqCst),
        2,
        "expected origin to serve only the add and start probes"
    );
    assert_eq!(
        cdn_leaked.load(Ordering::SeqCst),
        0,
        "cross-host final_url must not receive origin Cookie/Authorization"
    );
}
