//! Native messaging protocol shared by the host and the extensions.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

/// Maximum message size accepted by Chromium and Firefox native messaging.
pub const MAX_MESSAGE: usize = 1024 * 1024;

fn default_cookie_path() -> String {
    "/".to_string()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieEntry {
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

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum HostRequest {
    Ping,
    AddDownload {
        url: String,
        #[serde(default)]
        filename: Option<String>,
        #[serde(default)]
        referrer: Option<String>,
        #[serde(default)]
        cookies: Option<String>,
        #[serde(default)]
        cookie_entries: Vec<CookieEntry>,
        #[serde(default)]
        page_url: Option<String>,
        #[serde(default)]
        source_url: Option<String>,
        #[serde(default)]
        playlist_body: Option<String>,
        #[serde(default)]
        media_audio_url: Option<String>,
        #[serde(default)]
        user_agent: Option<String>,
        #[serde(default)]
        headers: std::collections::BTreeMap<String, String>,
        #[serde(default)]
        is_media: bool,
    },
    ProbeMedia {
        url: String,
        #[serde(default)]
        referrer: Option<String>,
        #[serde(default)]
        cookies: Option<String>,
        #[serde(default)]
        user_agent: Option<String>,
        #[serde(default)]
        headers: std::collections::BTreeMap<String, String>,
        #[serde(default)]
        cookie_entries: Vec<CookieEntry>,
    },
    ShowWindow,
    GetVersion,
    GetConfig,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum HostRequestWire {
    Ping,
    AddDownload {
        url: String,
        #[serde(default)]
        filename: Option<String>,
        #[serde(default, rename = "fileName")]
        file_name_camel: Option<String>,
        #[serde(default)]
        referrer: Option<String>,
        #[serde(default)]
        cookies: Option<String>,
        #[serde(default)]
        cookie_entries: Vec<CookieEntry>,
        #[serde(default, rename = "cookieEntries")]
        cookie_entries_camel: Vec<CookieEntry>,
        #[serde(default)]
        page_url: Option<String>,
        #[serde(default, rename = "pageUrl")]
        page_url_camel: Option<String>,
        #[serde(default)]
        source_url: Option<String>,
        #[serde(default, rename = "sourceUrl")]
        source_url_camel: Option<String>,
        #[serde(default)]
        playlist_body: Option<String>,
        #[serde(default, rename = "playlistBody")]
        playlist_body_camel: Option<String>,
        #[serde(default)]
        media_audio_url: Option<String>,
        #[serde(default, rename = "mediaAudioUrl")]
        media_audio_url_camel: Option<String>,
        #[serde(default)]
        user_agent: Option<String>,
        #[serde(default, rename = "userAgent")]
        user_agent_camel: Option<String>,
        #[serde(default)]
        headers: std::collections::BTreeMap<String, String>,
        #[serde(default)]
        is_media: Option<bool>,
        #[serde(default, rename = "isMedia")]
        is_media_camel: Option<bool>,
    },
    ProbeMedia {
        url: String,
        #[serde(default)]
        referrer: Option<String>,
        #[serde(default)]
        cookies: Option<String>,
        #[serde(default)]
        user_agent: Option<String>,
        #[serde(default, rename = "userAgent")]
        user_agent_camel: Option<String>,
        #[serde(default)]
        headers: std::collections::BTreeMap<String, String>,
        #[serde(default)]
        cookie_entries: Vec<CookieEntry>,
        #[serde(default, rename = "cookieEntries")]
        cookie_entries_camel: Vec<CookieEntry>,
    },
    ShowWindow,
    GetVersion,
    GetConfig,
}

fn non_empty_string(primary: Option<String>, fallback: Option<String>) -> Option<String> {
    primary
        .filter(|value| !value.trim().is_empty())
        .or_else(|| fallback.filter(|value| !value.trim().is_empty()))
}

fn choose_cookie_entries(camel: Vec<CookieEntry>, snake: Vec<CookieEntry>) -> Vec<CookieEntry> {
    if !camel.is_empty() { camel } else { snake }
}

impl<'de> Deserialize<'de> for HostRequest {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = HostRequestWire::deserialize(deserializer)?;
        Ok(match wire {
            HostRequestWire::Ping => HostRequest::Ping,
            HostRequestWire::ShowWindow => HostRequest::ShowWindow,
            HostRequestWire::GetVersion => HostRequest::GetVersion,
            HostRequestWire::GetConfig => HostRequest::GetConfig,
            HostRequestWire::ProbeMedia {
                url,
                referrer,
                cookies,
                user_agent,
                user_agent_camel,
                headers,
                cookie_entries,
                cookie_entries_camel,
            } => HostRequest::ProbeMedia {
                url,
                referrer,
                cookies,
                user_agent: non_empty_string(user_agent, user_agent_camel),
                headers,
                cookie_entries: choose_cookie_entries(cookie_entries_camel, cookie_entries),
            },
            HostRequestWire::AddDownload {
                url,
                filename,
                file_name_camel,
                referrer,
                cookies,
                cookie_entries,
                cookie_entries_camel,
                page_url,
                page_url_camel,
                source_url,
                source_url_camel,
                playlist_body,
                playlist_body_camel,
                media_audio_url,
                media_audio_url_camel,
                user_agent,
                user_agent_camel,
                headers,
                is_media,
                is_media_camel,
            } => HostRequest::AddDownload {
                url,
                filename: filename
                    .filter(|value| !value.is_empty())
                    .or_else(|| file_name_camel.filter(|value| !value.is_empty())),
                referrer,
                cookies,
                cookie_entries: choose_cookie_entries(cookie_entries_camel, cookie_entries),
                page_url: non_empty_string(page_url, page_url_camel),
                source_url: non_empty_string(source_url, source_url_camel),
                playlist_body: non_empty_string(playlist_body, playlist_body_camel),
                media_audio_url: non_empty_string(media_audio_url, media_audio_url_camel),
                user_agent: non_empty_string(user_agent, user_agent_camel),
                headers,
                is_media: is_media_camel.unwrap_or(false) || is_media.unwrap_or(false),
            },
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl HostResponse {
    pub fn ok() -> Self {
        Self {
            ok: true,
            error: None,
            version: None,
            download_id: None,
            data: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(message.into()),
            version: None,
            download_id: None,
            data: None,
        }
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }

    pub fn with_download(mut self, id: impl Into<String>) -> Self {
        self.download_id = Some(id.into());
        self
    }

    pub fn with_data(mut self, data: serde_json::Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// Read one native message (u32 length prefix, native endian).
pub fn read_message<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0u8; 4];
    match reader.read_exact(&mut length) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let length = u32::from_ne_bytes(length) as usize;
    if length == 0 || length > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid native message length: {length}"),
        ));
    }
    let mut payload = vec![0u8; length];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}

/// Write one native message (u32 length prefix, native endian).
pub fn write_message<W: Write>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native message exceeds 1 MiB",
        ));
    }
    writer.write_all(&(payload.len() as u32).to_ne_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_reads_messages() {
        let mut buffer = Vec::new();
        write_message(&mut buffer, b"hello").unwrap();
        assert_eq!(&buffer[..4], &5u32.to_ne_bytes());

        let mut cursor = buffer.as_slice();
        assert_eq!(
            read_message(&mut cursor).unwrap().unwrap(),
            b"hello".to_vec()
        );
        assert!(read_message(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn rejects_zero_and_oversized_frames() {
        let mut zero = std::io::Cursor::new(0u32.to_ne_bytes());
        assert!(read_message(&mut zero).is_err());

        let oversized = (MAX_MESSAGE as u32 + 1).to_ne_bytes();
        assert!(read_message(&mut oversized.as_slice()).is_err());
    }

    #[test]
    fn parses_extension_requests() {
        let request: HostRequest = serde_json::from_str(
            r#"{"type":"addDownload","url":"https://example.com/a.zip","headers":{}}"#,
        )
        .unwrap();
        assert!(matches!(
            request,
            HostRequest::AddDownload { ref url, .. } if url == "https://example.com/a.zip"
        ));

        // Test camelCase fields from extension: isMedia, fileName, userAgent
        let request: HostRequest = serde_json::from_str(
            r#"{"type":"addDownload","url":"https://example.com/video.mp4","fileName":"test.mp4","isMedia":true}"#,
        )
        .unwrap();
        match request {
            HostRequest::AddDownload {
                is_media, filename, ..
            } => {
                assert!(is_media);
                assert_eq!(filename.as_deref(), Some("test.mp4"));
            }
            _ => panic!("expected AddDownload"),
        }

        // Legacy 0.2.0-0.2.3 extensions sent both snake_case and camelCase keys together.
        let legacy: HostRequest = serde_json::from_str(
            r#"{"type":"addDownload","url":"https://example.com/file.deb","filename":null,"fileName":"file.deb","isMedia":false,"is_media":false}"#,
        )
        .unwrap();
        match legacy {
            HostRequest::AddDownload {
                is_media, filename, ..
            } => {
                assert!(!is_media);
                assert_eq!(filename.as_deref(), Some("file.deb"));
            }
            _ => panic!("expected AddDownload"),
        }

        let request: HostRequest = serde_json::from_str(r#"{"type":"getVersion"}"#).unwrap();
        assert!(matches!(request, HostRequest::GetVersion));
    }

    #[test]
    fn parses_media_fields_in_camel_and_snake_case() {
        let camel: HostRequest = serde_json::from_str(
            r##"{
                "type":"addDownload",
                "url":"https://cdn.example.com/master.m3u8",
                "isMedia":true,
                "pageUrl":"https://www.bilibili.com/video/BV1test",
                "sourceUrl":"https://upos.bilivideo.com/chunk.m4s",
                "playlistBody":"#EXTM3U\n#EXT-X-ENDLIST",
                "mediaAudioUrl":"https://upos.bilivideo.com/audio.m4s",
                "cookieEntries":[{"domain":".bilibili.com","secure":true,"httpOnly":true,"expirationDate":1893456000.0,"name":"SESSDATA","value":"abc"}]
            }"##,
        )
        .unwrap();
        match &camel {
            HostRequest::AddDownload {
                cookie_entries,
                page_url,
                source_url,
                playlist_body,
                media_audio_url,
                is_media,
                ..
            } => {
                assert!(*is_media);
                assert_eq!(
                    page_url.as_deref(),
                    Some("https://www.bilibili.com/video/BV1test")
                );
                assert_eq!(
                    source_url.as_deref(),
                    Some("https://upos.bilivideo.com/chunk.m4s")
                );
                assert_eq!(playlist_body.as_deref(), Some("#EXTM3U\n#EXT-X-ENDLIST"));
                assert_eq!(
                    media_audio_url.as_deref(),
                    Some("https://upos.bilivideo.com/audio.m4s")
                );
                assert_eq!(cookie_entries.len(), 1);
                assert_eq!(cookie_entries[0].path, "/");
                assert!(cookie_entries[0].http_only);
                assert!(cookie_entries[0].secure);
                assert_eq!(cookie_entries[0].expiration_date, Some(1893456000.0));
            }
            _ => panic!("expected AddDownload"),
        }

        let snake: HostRequest = serde_json::from_str(
            r#"{
                "type":"probeMedia",
                "url":"https://www.bilibili.com/bangumi/play/ep1",
                "user_agent":"CustomAgent/1.0",
                "headers":{"Origin":"https://www.bilibili.com"},
                "cookie_entries":[{"domain":".bilibili.com","http_only":true,"expiration_date":null,"name":"bili_jct","value":"xyz"}]
            }"#,
        )
        .unwrap();
        match snake {
            HostRequest::ProbeMedia {
                url,
                user_agent,
                headers,
                cookie_entries,
                ..
            } => {
                assert_eq!(url, "https://www.bilibili.com/bangumi/play/ep1");
                assert_eq!(user_agent.as_deref(), Some("CustomAgent/1.0"));
                assert_eq!(
                    headers.get("Origin").map(String::as_str),
                    Some("https://www.bilibili.com")
                );
                assert_eq!(cookie_entries.len(), 1);
                assert_eq!(cookie_entries[0].path, "/");
                assert!(cookie_entries[0].http_only);
                assert_eq!(cookie_entries[0].expiration_date, None);
            }
            _ => panic!("expected ProbeMedia"),
        }

        let round_trip = serde_json::to_string(&camel).unwrap();
        let reparsed: HostRequest = serde_json::from_str(&round_trip).unwrap();
        assert!(matches!(
            reparsed,
            HostRequest::AddDownload { is_media: true, .. }
        ));
    }

    #[test]
    fn serializes_responses_with_camel_case() {
        let value = serde_json::to_value(
            HostResponse::ok()
                .with_version("0.1.0")
                .with_download("abc"),
        )
        .unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["version"], "0.1.0");
        assert_eq!(value["downloadId"], "abc");
        assert!(value.get("error").is_none());
    }
}
