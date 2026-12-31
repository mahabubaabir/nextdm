//! Media helpers for NextDM.
//!
//! Direct HTTP, HLS and DASH downloads are handled by `nextdm-engine`; this
//! crate adds site-aware media extraction (YouTube, Facebook, Bilibili, ...)
//! on top of the optional `yt-dlp` and `ffmpeg` sidecars.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

pub mod ytdlp;

fn default_cookie_path() -> String {
    "/".to_string()
}

/// A structured cookie entry exported from the browser extension.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaCookie {
    pub domain: String,
    #[serde(default = "default_cookie_path")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default, alias = "http_only")]
    pub http_only: bool,
    #[serde(default, alias = "expiration_date")]
    pub expiration_date: Option<f64>,
    pub name: String,
    pub value: String,
}

/// Request context forwarded to `yt-dlp` and `ffmpeg`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaRequestOptions {
    pub cookies: Option<String>,
    #[serde(default)]
    pub cookie_entries: Vec<MediaCookie>,
    pub referrer: Option<String>,
    pub user_agent: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub media_audio_url: Option<String>,
    pub playlist_body: Option<String>,
    pub format_has_audio: Option<bool>,
}

/// A selectable media format reported by the extractor.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaFormat {
    pub format_id: String,
    pub label: String,
    pub extension: String,
    pub kind: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f32>,
    pub filesize: Option<u64>,
    pub bitrate: Option<u64>,
    pub has_audio: bool,
}

/// Result of media probing.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
    pub title: String,
    pub webpage_url: String,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    pub uploader: Option<String>,
    pub formats: Vec<MediaFormat>,
    pub extractor: String,
}

/// Returns true if `host` exactly matches `domain` or is a subdomain of it.
/// Never performs loose substring matching.
pub fn host_matches(host: &str, domain: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let d = domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if h.is_empty() || d.is_empty() {
        return false;
    }
    h.strip_suffix(&d)
        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
}

pub(crate) fn extract_url_scheme(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let (scheme, _) = trimmed.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

fn split_url_authority_and_rest(url: &str) -> Option<(String, &str, &str)> {
    let trimmed = url.trim();
    let (scheme, after_scheme) = if let Some(idx) = trimmed.find("://") {
        let s = &trimmed[..idx];
        if s.is_empty()
            || !s
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
        (s.to_ascii_lowercase(), &trimmed[idx + 3..])
    } else if let Some(rest) = trimmed.strip_prefix("//") {
        ("https".to_string(), rest)
    } else {
        return None;
    };
    let end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..end];
    if authority.is_empty() {
        return None;
    }
    Some((scheme, authority, &after_scheme[end..]))
}

pub(crate) fn extract_url_host(url: &str) -> Option<String> {
    let (_, authority, _) = split_url_authority_and_rest(url)?;
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    let host = if let Some(rest) = hostport.strip_prefix('[') {
        rest.split_once(']')?.0
    } else {
        hostport.split_once(':').map(|(h, _)| h).unwrap_or(hostport)
    };
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

pub(crate) fn extract_url_path(url: &str) -> &str {
    let Some((_, _, rest)) = split_url_authority_and_rest(url) else {
        return "";
    };
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    &rest[..end]
}

pub(crate) fn is_ip_literal(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
}

pub(crate) fn base_domain(host: &str) -> String {
    let h = host
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if h.is_empty() || h == "localhost" || is_ip_literal(&h) || !h.contains('.') {
        return h;
    }
    let labels: Vec<&str> = h.split('.').collect();
    if labels.len() >= 3 {
        let last2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
        if matches!(
            last2.as_str(),
            "co.uk"
                | "org.uk"
                | "gov.uk"
                | "ac.uk"
                | "net.uk"
                | "com.cn"
                | "net.cn"
                | "org.cn"
                | "gov.cn"
                | "com.au"
                | "net.au"
                | "org.au"
                | "com.br"
                | "net.br"
                | "co.jp"
                | "or.jp"
                | "ne.jp"
                | "co.in"
                | "net.in"
                | "org.in"
                | "com.tw"
                | "com.hk"
                | "com.sg"
                | "co.kr"
                | "co.nz"
        ) {
            return labels[labels.len() - 3..].join(".");
        }
    }
    if labels.len() >= 2 {
        labels[labels.len() - 2..].join(".")
    } else {
        h
    }
}

fn has_uri_scheme(reference: &str) -> bool {
    let Some(colon_idx) = reference.find(':') else {
        return false;
    };
    let before_delim = reference.find(['/', '?', '#']).unwrap_or(reference.len());
    if colon_idx >= before_delim {
        return false;
    }
    let scheme = &reference[..colon_idx];
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn normalize_url_path(raw: &str) -> String {
    let trailing_slash = raw.ends_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            seg => segments.push(seg),
        }
    }
    let mut out = format!("/{}", segments.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// Resolve a possibly relative URI reference against a base URL.
pub(crate) fn resolve_url(base: &str, reference: &str) -> String {
    let ref_trimmed = reference.trim();
    if ref_trimmed.is_empty() || has_uri_scheme(ref_trimmed) {
        return ref_trimmed.to_string();
    }

    let Some((scheme, authority, rest)) = split_url_authority_and_rest(base) else {
        return ref_trimmed.to_string();
    };

    if ref_trimmed.starts_with("//") {
        return format!("{scheme}:{ref_trimmed}");
    }
    if ref_trimmed.starts_with('/') {
        return format!("{scheme}://{authority}{ref_trimmed}");
    }

    let base_path_end = rest.find(['?', '#']).unwrap_or(rest.len());
    let base_path = &rest[..base_path_end];

    if ref_trimmed.starts_with('?') || ref_trimmed.starts_with('#') {
        let normalized_base = if base_path.is_empty() { "/" } else { base_path };
        return format!("{scheme}://{authority}{normalized_base}{ref_trimmed}");
    }

    let base_dir = match base_path.rfind('/') {
        Some(idx) => &base_path[..=idx],
        None => "/",
    };
    let suffix_idx = ref_trimmed.find(['?', '#']).unwrap_or(ref_trimmed.len());
    let rel_path = &ref_trimmed[..suffix_idx];
    let suffix = &ref_trimmed[suffix_idx..];
    let combined = format!("{base_dir}{rel_path}");
    let normalized = normalize_url_path(&combined);
    format!("{scheme}://{authority}{normalized}{suffix}")
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Target destination for automatically downloaded yt-dlp binary.
pub fn default_yt_dlp_install_path() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join(r"AppData\Local"))
            })
            .ok_or_else(|| "Could not determine LOCALAPPDATA directory".to_string())?;
        let bin_dir = local_app_data.join("nextdm").join("bin");
        std::fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
        Ok(bin_dir.join("yt-dlp.exe"))
    }
    #[cfg(unix)]
    {
        let home = home_dir().ok_or_else(|| "Could not determine HOME directory".to_string())?;
        let bin_dir = home.join(".local/share/nextdm/bin");
        std::fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
        Ok(bin_dir.join("yt-dlp"))
    }
}

/// Resolve the path of the `yt-dlp` binary, allowing an override via env.
pub fn yt_dlp_path() -> String {
    if let Ok(path) = std::env::var("NEXTDM_YTDLP") {
        if !path.trim().is_empty() {
            return path;
        }
    }

    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            let candidate = local.join(r"nextdm\bin\yt-dlp.exe");
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
        }
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            let candidate = appdata.join(r"nextdm\bin\yt-dlp.exe");
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
        }
    }

    #[cfg(unix)]
    {
        // 1. Prefer user-managed / in-app updated versions over outdated distro packages
        if let Some(home) = home_dir() {
            let candidate = home.join(".local/share/nextdm/bin/yt-dlp");
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
            let local_bin = home.join(".local/bin/yt-dlp");
            if local_bin.is_file() {
                return local_bin.to_string_lossy().to_string();
            }
        }
        let usr_local = Path::new("/usr/local/bin/yt-dlp");
        if usr_local.is_file() {
            return usr_local.to_string_lossy().to_string();
        }
    }

    // 2. Check sibling of current executable (portable bundle, skipping /usr/bin)
    if let Ok(current) = std::env::current_exe() {
        if let Some(parent) = current.parent() {
            let is_system_dir = parent == Path::new("/usr/bin") || parent == Path::new("/bin");
            if !is_system_dir {
                let names = if cfg!(windows) {
                    &["yt-dlp.exe", "yt_dlp.exe", "bin/yt-dlp.exe"][..]
                } else {
                    &["yt-dlp", "bin/yt-dlp"][..]
                };
                for name in names {
                    let candidate = parent.join(name);
                    if candidate.is_file() {
                        return candidate.to_string_lossy().to_string();
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    {
        // 3. System package manager fallback
        let usr_bin = Path::new("/usr/bin/yt-dlp");
        if usr_bin.is_file() {
            return usr_bin.to_string_lossy().to_string();
        }
    }

    if cfg!(windows) {
        "yt-dlp.exe".to_string()
    } else {
        "yt-dlp".to_string()
    }
}

/// Resolve the path of the `ffmpeg` binary.
pub fn ffmpeg_path() -> Option<String> {
    if let Ok(path) = std::env::var("NEXTDM_FFMPEG") {
        if !path.trim().is_empty() {
            return Some(path);
        }
    }

    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            let candidate = local.join(r"nextdm\bin\ffmpeg.exe");
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().to_string());
            }
        }
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            let candidate = appdata.join(r"nextdm\bin\ffmpeg.exe");
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().to_string());
            }
        }
    }

    #[cfg(unix)]
    {
        if let Some(home) = home_dir() {
            let candidate = home.join(".local/share/nextdm/bin/ffmpeg");
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().to_string());
            }
            let local_bin = home.join(".local/bin/ffmpeg");
            if local_bin.is_file() {
                return Some(local_bin.to_string_lossy().to_string());
            }
        }
        for candidate in [
            "/opt/homebrew/bin/ffmpeg",
            "/usr/local/bin/ffmpeg",
            "/snap/bin/ffmpeg",
        ] {
            let path = Path::new(candidate);
            if path.is_file() {
                return Some(path.to_string_lossy().to_string());
            }
        }
    }

    // Check sibling of current executable (portable bundle, skipping /usr/bin)
    if let Ok(current) = std::env::current_exe() {
        if let Some(parent) = current.parent() {
            let is_system_dir = parent == Path::new("/usr/bin") || parent == Path::new("/bin");
            if !is_system_dir {
                let names = if cfg!(windows) {
                    &["ffmpeg.exe", "bin/ffmpeg.exe"][..]
                } else {
                    &["ffmpeg", "bin/ffmpeg"][..]
                };
                for name in names {
                    let candidate = parent.join(name);
                    if candidate.is_file() {
                        return Some(candidate.to_string_lossy().to_string());
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    {
        let usr_bin = Path::new("/usr/bin/ffmpeg");
        if usr_bin.is_file() {
            return Some(usr_bin.to_string_lossy().to_string());
        }
    }

    find_on_path("ffmpeg")
}

/// Best-effort check that `ffmpeg` is available and runnable.
pub async fn ffmpeg_available() -> bool {
    let Some(ffmpeg) = ffmpeg_path() else {
        return false;
    };
    let mut cmd = tokio::process::Command::new(ffmpeg);
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.status()
        .await
        .map(|status| status.success())
        .unwrap_or(false)
}

fn version_sort_key(name: &str) -> (Vec<u64>, String) {
    let stripped = name.trim_start_matches(['v', 'V']);
    let mut nums = Vec::new();
    for part in stripped.split(['.', '-', '_']) {
        if let Ok(n) = part.parse::<u64>() {
            nums.push(n);
        } else {
            break;
        }
    }
    (nums, name.to_string())
}

fn latest_child_executable(parent: &Path, suffix: &[&str]) -> Option<String> {
    let entries = std::fs::read_dir(parent).ok()?;
    let mut best: Option<((Vec<u64>, String), PathBuf)> = None;
    for entry in entries.flatten() {
        let dir_path = entry.path();
        if !dir_path.is_dir() {
            continue;
        }
        let mut candidate = dir_path;
        for part in suffix {
            candidate = candidate.join(part);
        }
        if !candidate.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let key = version_sort_key(&name);
        if best
            .as_ref()
            .map(|(best_key, _)| key > *best_key)
            .unwrap_or(true)
        {
            best = Some((key, candidate));
        }
    }
    best.map(|(_, path)| path.to_string_lossy().to_string())
}

/// Resolve the path of Node.js for yt-dlp JavaScript extraction runtime.
pub fn node_path() -> Option<String> {
    let exe = executable_name("node");
    if let Some(home) = home_dir() {
        let local_bin = home.join(".local/bin").join(&exe);
        if local_bin.is_file() {
            return Some(local_bin.to_string_lossy().to_string());
        }
        if let Some(found) =
            latest_child_executable(&home.join(".nvm/versions/node"), &["bin", &exe])
        {
            return Some(found);
        }
        if let Some(found) = latest_child_executable(
            &home.join(".local/share/fnm/node-versions"),
            &["installation", "bin", &exe],
        ) {
            return Some(found);
        }
        for rel in [".volta/bin", ".asdf/shims", ".local/share/mise/shims"] {
            let candidate = home.join(rel).join(&exe);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().to_string());
            }
        }
    }
    #[cfg(unix)]
    {
        for candidate in [
            "/snap/bin/node",
            "/opt/homebrew/bin/node",
            "/usr/local/bin/node",
            "/usr/bin/node",
        ] {
            let path = Path::new(candidate);
            if path.is_file() {
                return Some(path.to_string_lossy().to_string());
            }
        }
    }
    find_on_path("node")
}

/// Resolve Deno for yt-dlp's YouTube JavaScript challenge solver.
pub fn deno_path() -> Option<String> {
    let exe = executable_name("deno");
    if let Some(install) = std::env::var_os("DENO_INSTALL") {
        let candidate = PathBuf::from(install).join("bin").join(&exe);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }

    if let Some(home) = home_dir() {
        for rel in [".deno/bin", ".asdf/shims", ".local/share/mise/shims"] {
            let candidate = home.join(rel).join(&exe);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().to_string());
            }
        }
    }

    #[cfg(unix)]
    {
        for candidate in [
            "/snap/bin/deno",
            "/opt/homebrew/bin/deno",
            "/usr/local/bin/deno",
            "/usr/bin/deno",
        ] {
            let path = Path::new(candidate);
            if path.is_file() {
                return Some(path.to_string_lossy().to_string());
            }
        }
    }

    find_on_path("deno")
}

fn executable_name(name: &str) -> String {
    if cfg!(windows) && !name.to_ascii_lowercase().ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn find_on_path(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(executable_name(name));
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

fn selected_js_runtime(deno: Option<&str>, node: Option<&str>) -> Option<String> {
    deno.filter(|path| !path.trim().is_empty())
        .map(|path| format!("deno:{path}"))
        .or_else(|| {
            node.filter(|path| !path.trim().is_empty())
                .map(|path| format!("node:{path}"))
        })
}

fn js_runtime_argument(
    helper_supports_js_runtimes: bool,
    deno: Option<&str>,
    node: Option<&str>,
) -> Option<String> {
    helper_supports_js_runtimes
        .then(|| selected_js_runtime(deno, node))
        .flatten()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BinaryCacheKey {
    path: String,
    size: u64,
    modified_secs: u64,
}

fn js_runtime_cache() -> &'static Mutex<HashMap<BinaryCacheKey, bool>> {
    static CACHE: OnceLock<Mutex<HashMap<BinaryCacheKey, bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn resolve_binary_path_for_stat(binary: &str) -> PathBuf {
    let path = Path::new(binary);
    if path.is_file() {
        return path.to_path_buf();
    }
    if !binary.contains('/') && !binary.contains('\\') {
        if let Some(found) = find_on_path(binary) {
            return PathBuf::from(found);
        }
    }
    path.to_path_buf()
}

fn build_binary_cache_key(stat_path: &Path, meta: &std::fs::Metadata) -> BinaryCacheKey {
    let modified_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    BinaryCacheKey {
        path: stat_path.to_string_lossy().to_string(),
        size: meta.len(),
        modified_secs,
    }
}

fn cache_get_positive(key: &BinaryCacheKey) -> bool {
    js_runtime_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .copied()
        .unwrap_or(false)
}

fn cache_record_positive(key: BinaryCacheKey) {
    js_runtime_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, true);
}

fn helper_supports_js_runtimes(binary: &str) -> bool {
    let stat_path = resolve_binary_path_for_stat(binary);
    let cache_key = std::fs::metadata(&stat_path)
        .ok()
        .map(|meta| build_binary_cache_key(&stat_path, &meta));
    if let Some(ref key) = cache_key {
        if cache_get_positive(key) {
            return true;
        }
    }

    let supported = StdCommand::new(binary)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map(|output| {
            let help = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            help.contains("--js-runtimes")
        })
        .unwrap_or(false);

    // Never cache `false` permanently so upgrades or transient errors recover immediately.
    if supported {
        if let Some(key) = cache_key {
            cache_record_positive(key);
        }
    }
    supported
}

pub(crate) async fn helper_supports_js_runtimes_async(binary: &str) -> bool {
    let stat_path = resolve_binary_path_for_stat(binary);
    let cache_key = tokio::fs::metadata(&stat_path)
        .await
        .ok()
        .map(|meta| build_binary_cache_key(&stat_path, &meta));
    if let Some(ref key) = cache_key {
        if cache_get_positive(key) {
            return true;
        }
    }

    let mut cmd = tokio::process::Command::new(binary);
    cmd.arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let supported = cmd
        .output()
        .await
        .map(|output| {
            let help = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            help.contains("--js-runtimes")
        })
        .unwrap_or(false);

    // Never cache `false` permanently so upgrades or transient errors recover immediately.
    if supported {
        if let Some(key) = cache_key {
            cache_record_positive(key);
        }
    }
    supported
}

fn configure_command_inner(cmd: &mut tokio::process::Command, supports_js_runtimes: bool) {
    let current_path = std::env::var("PATH").unwrap_or_default();
    let path_sep = if cfg!(windows) { ";" } else { ":" };
    let mut extra_dirs = Vec::new();

    if let Ok(current) = std::env::current_exe() {
        if let Some(parent) = current.parent() {
            extra_dirs.push(parent.to_path_buf());
            let bin = parent.join("bin");
            if bin.is_dir() {
                extra_dirs.push(bin);
            }
        }
    }

    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            extra_dirs.push(local.join(r"nextdm\bin"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            extra_dirs.push(appdata.join(r"nextdm\bin"));
        }
    }

    #[cfg(unix)]
    {
        if let Some(home) = home_dir() {
            extra_dirs.push(home.join(".local/share/nextdm/bin"));
            extra_dirs.push(home.join(".local/bin"));
        }
        extra_dirs.push(PathBuf::from("/usr/local/bin"));
    }

    let mut new_path = String::new();
    for dir in extra_dirs {
        if dir.exists() {
            new_path.push_str(&dir.to_string_lossy());
            new_path.push_str(path_sep);
        }
    }
    new_path.push_str(&current_path);
    cmd.env("PATH", new_path);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    if let Some(ffmpeg) = ffmpeg_path() {
        cmd.arg("--ffmpeg-location").arg(ffmpeg);
    }

    if let Some(runtime) = js_runtime_argument(
        supports_js_runtimes,
        deno_path().as_deref(),
        node_path().as_deref(),
    ) {
        cmd.arg("--js-runtimes").arg(runtime);
    }
}

/// Prepares a tokio Command for yt-dlp by configuring PATH, ffmpeg location, and JS runtimes.
pub fn configure_command(cmd: &mut tokio::process::Command) {
    let binary = yt_dlp_path();
    let supports_js_runtimes = helper_supports_js_runtimes(&binary);
    configure_command_inner(cmd, supports_js_runtimes);
}

/// Non-blocking async variant of [`configure_command`] that avoids blocking tokio worker threads.
pub async fn configure_command_async(cmd: &mut tokio::process::Command) {
    let binary = yt_dlp_path();
    let supports_js_runtimes = helper_supports_js_runtimes_async(&binary).await;
    configure_command_inner(cmd, supports_js_runtimes);
}

/// Best-effort check that the sidecar is available.
pub async fn yt_dlp_available() -> bool {
    let mut cmd = tokio::process::Command::new(yt_dlp_path());
    configure_command_async(&mut cmd).await;
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.status()
        .await
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Download and install the latest official yt-dlp binary from GitHub.
pub async fn install_yt_dlp() -> Result<String, String> {
    let target_path = default_yt_dlp_install_path()?;

    let download_url = if cfg!(windows) {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
    } else {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp"
    };

    let client = reqwest::Client::builder()
        .user_agent("NextDM/0.2.6 (https://github.com/mahabubaabir/nextdm)")
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {e}"))?;

    let response = client
        .get(download_url)
        .send()
        .await
        .map_err(|e| format!("Failed to download yt-dlp: {e}"))?;

    if !response.status().is_success() {
        return Err(format!(
            "Failed to download yt-dlp: HTTP status {}",
            response.status()
        ));
    }

    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("Failed to read yt-dlp binary stream: {e}"))?;

    let temp_path = target_path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
    tokio::fs::write(&temp_path, &bytes)
        .await
        .map_err(|e| format!("Failed to write yt-dlp binary: {e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temp_path, std::fs::Permissions::from_mode(0o755));
    }

    tokio::fs::rename(&temp_path, &target_path)
        .await
        .map_err(|e| format!("Failed to save yt-dlp binary to target path: {e}"))?;

    Ok(format!(
        "yt-dlp successfully installed to {}",
        target_path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_yt_dlp_path_prefers_user_bin() {
        let path = yt_dlp_path();
        println!("Resolved yt-dlp path: {}", path);
        assert!(!path.is_empty());
        #[cfg(unix)]
        {
            let home = home_dir().unwrap();
            let nextdm_bin = home.join(".local/share/nextdm/bin/yt-dlp");
            let local_bin = home.join(".local/bin/yt-dlp");
            if nextdm_bin.is_file() {
                assert_eq!(path, nextdm_bin.to_string_lossy().to_string());
            } else if local_bin.is_file() {
                assert_eq!(path, local_bin.to_string_lossy().to_string());
            }
        }
    }

    #[test]
    fn host_matches_exact_and_subdomain_only() {
        assert!(host_matches("youtube.com", "youtube.com"));
        assert!(host_matches("www.youtube.com", "youtube.com"));
        assert!(host_matches("music.youtube.com", ".youtube.com"));
        assert!(host_matches("WWW.YOUTUBE.COM.", "youtube.com"));
        assert!(!host_matches("notyoutube.com", "youtube.com"));
        assert!(!host_matches("youtube.com.evil.com", "youtube.com"));
        assert!(!host_matches("b23.tv", "bilibili.com"));
        assert!(!host_matches("", "youtube.com"));
        assert!(!host_matches("www.youtube.com", ""));
    }

    #[test]
    fn resolve_url_handles_relative_root_and_absolute_refs() {
        let base = "https://cdn.example.com/hls/v1/master.m3u8?sig=1";
        assert_eq!(
            resolve_url(base, "seg_001.ts?tok=2"),
            "https://cdn.example.com/hls/v1/seg_001.ts?tok=2"
        );
        assert_eq!(
            resolve_url(base, "/keys/enc.key"),
            "https://cdn.example.com/keys/enc.key"
        );
        assert_eq!(
            resolve_url(base, "//other.cdn.com/seg.ts"),
            "https://other.cdn.com/seg.ts"
        );
        assert_eq!(
            resolve_url(base, "../common/init.mp4"),
            "https://cdn.example.com/hls/common/init.mp4"
        );
        assert_eq!(
            resolve_url(base, "./sub/seg.ts"),
            "https://cdn.example.com/hls/v1/sub/seg.ts"
        );
        assert_eq!(
            resolve_url(base, "https://abs.cdn.com/seg.ts"),
            "https://abs.cdn.com/seg.ts"
        );
        assert_eq!(
            resolve_url("https://cdn.example.com", "chunk.ts"),
            "https://cdn.example.com/chunk.ts"
        );
    }

    #[test]
    fn base_domain_handles_multi_part_tlds_and_ips() {
        assert_eq!(base_domain("www.bilibili.com"), "bilibili.com");
        assert_eq!(base_domain("sub.a.example.co.uk"), "example.co.uk");
        assert_eq!(base_domain("127.0.0.1"), "127.0.0.1");
        assert_eq!(base_domain("localhost"), "localhost");
    }

    #[test]
    fn js_runtime_selection_prefers_deno_and_falls_back_to_node() {
        assert_eq!(
            selected_js_runtime(Some("/opt/deno"), Some("/opt/node")),
            Some("deno:/opt/deno".to_string())
        );
        assert_eq!(
            selected_js_runtime(None, Some("/opt/node")),
            Some("node:/opt/node".to_string())
        );
        assert_eq!(selected_js_runtime(None, None), None);
    }

    #[test]
    fn js_runtime_flag_is_omitted_for_older_helpers() {
        assert_eq!(js_runtime_argument(false, None, Some("/opt/node")), None);
        assert_eq!(
            js_runtime_argument(true, None, Some("/opt/node")),
            Some("node:/opt/node".to_string())
        );
    }

    #[test]
    fn node_path_falls_back_to_path_lookup() {
        if let Some(path) = find_on_path("node") {
            assert!(Path::new(&path).is_file());
        }
    }

    #[test]
    fn version_sort_key_orders_semver_numerically() {
        assert!(version_sort_key("v22.12.0") > version_sort_key("v9.11.1"));
        assert!(version_sort_key("v20.11.0") > version_sort_key("v20.2.0"));
    }

    #[tokio::test]
    async fn test_yt_dlp_probe_youtube() {
        let res = ytdlp::probe("https://www.youtube.com/watch?v=dQw4w9WgXcQ", None).await;
        match res {
            Ok(info) => {
                println!("Probed title: {}", info.title);
                assert!(!info.title.is_empty());
                assert!(!info.formats.is_empty());
            }
            Err(e) => {
                panic!("Probe failed: {:?}", e);
            }
        }
    }

    #[tokio::test]
    async fn test_yt_dlp_probe_youtube_shorts() {
        let res = ytdlp::probe(
            "https://www.youtube.com/shorts/cnpeI6vKwyc",
            Some("test=123"),
        )
        .await;
        match res {
            Ok(info) => {
                println!("Probed shorts title: {}", info.title);
                assert!(!info.title.is_empty());
                assert!(!info.formats.is_empty());
            }
            Err(e) => {
                panic!("Shorts probe failed: {:?}", e);
            }
        }
    }

    struct TempDirGuard(std::path::PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn test_yt_dlp_download_youtube_shorts_merges_cleanly() {
        let temp = TempDirGuard(
            std::env::temp_dir().join(format!("nextdm-media-test-{}", uuid::Uuid::new_v4())),
        );
        let path = ytdlp::download_with_progress(
            "https://www.youtube.com/shorts/cnpeI6vKwyc",
            None,
            &temp.0,
            Some("test/short:sample"),
            None,
            |_, _, _, _| {},
        )
        .await
        .expect("merged YouTube Shorts download should succeed");

        assert!(path.is_file(), "expected output file at {}", path.display());
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("mp4"));
        let size = std::fs::metadata(&path).expect("output metadata").len();
        assert!(size > 0, "downloaded MP4 should not be empty");
    }
}
