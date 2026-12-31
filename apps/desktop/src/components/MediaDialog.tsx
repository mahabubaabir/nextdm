import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal } from "./Modal";
import { Icon } from "./Icons";
import { formatBytes, formatDuration, joinCategoryPath, sameSiteOrigin } from "../lib";
import type { CookieEntry, MediaFormat, MediaGrabPayload, MediaInfo } from "../types";

export interface MediaDownloadRequest {
  url: string;
  formatId: string | null;
  fileStem: string;
  expectedSize?: number | null;
  cookies?: string | null;
  cookieEntries?: CookieEntry[] | null;
  referrer?: string | null;
  userAgent?: string | null;
  headers?: Record<string, string> | null;
  formatKind?: string | null;
  extension?: string | null;
  formatHasAudio?: boolean | null;
  mediaAudioUrl?: string | null;
  playlistBody?: string | null;
}

interface ScopedMediaContext {
  cookies: string | null;
  cookieEntries: CookieEntry[] | null;
  referrer: string | null;
  userAgent: string | null;
  headers: Record<string, string> | null;
  mediaAudioUrl: string | null;
  playlistBody: string | null;
}

function emptyContext(): ScopedMediaContext {
  return {
    cookies: null,
    cookieEntries: null,
    referrer: null,
    userAgent: null,
    headers: null,
    mediaAudioUrl: null,
    playlistBody: null,
  };
}

function scopeContextForUrl(targetUrl: string, grabContext?: MediaGrabPayload | null): ScopedMediaContext {
  if (!grabContext || !targetUrl) return emptyContext();
  const refOrigin = grabContext.pageUrl || grabContext.referrer || grabContext.sourceUrl || grabContext.url;
  const sameAsGrab = Boolean(grabContext.url && sameSiteOrigin(targetUrl, grabContext.url));
  const sameAsRef = Boolean(refOrigin && sameSiteOrigin(targetUrl, refOrigin));
  if (!sameAsGrab && !sameAsRef) return emptyContext();

  const exactGrabUrl = targetUrl === grabContext.url;
  return {
    cookies: grabContext.cookies || null,
    cookieEntries: grabContext.cookieEntries?.length ? grabContext.cookieEntries : null,
    referrer: grabContext.referrer || grabContext.pageUrl || null,
    userAgent: grabContext.userAgent || null,
    headers: grabContext.headers && Object.keys(grabContext.headers).length > 0 ? grabContext.headers : null,
    mediaAudioUrl: exactGrabUrl ? grabContext.mediaAudioUrl || null : null,
    playlistBody: exactGrabUrl ? grabContext.playlistBody || null : null,
  };
}

function formatKey(format: MediaFormat, index: number): string {
  return `${format.formatId}::${format.extension}::${format.kind}::${index}`;
}

export function MediaDialog({
  open,
  initialUrl,
  grabContext,
  defaultDir,
  categoryRouting = true,
  onClose,
  onDownload,
}: {
  open: boolean;
  initialUrl?: string;
  grabContext?: MediaGrabPayload | null;
  defaultDir: string;
  categoryRouting?: boolean;
  onClose: () => void;
  onDownload: (request: MediaDownloadRequest) => void;
}) {
  const [url, setUrl] = useState("");
  const [info, setInfo] = useState<MediaInfo | null>(null);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [available, setAvailable] = useState<boolean | null>(null);
  const [ffmpegAvailable, setFfmpegAvailable] = useState<boolean | null>(null);
  const [installingYtDlp, setInstallingYtDlp] = useState(false);
  const [installError, setInstallError] = useState("");
  const inputRef = useRef<HTMLInputElement | null>(null);
  const grabContextRef = useRef<MediaGrabPayload | null | undefined>(grabContext);
  grabContextRef.current = grabContext;

  const analyze = async (targetUrl = url, contextOverride?: MediaGrabPayload | null) => {
    const trimmed = targetUrl.trim();
    if (!trimmed) return;
    const ctx = scopeContextForUrl(trimmed, contextOverride !== undefined ? contextOverride : grabContextRef.current);
    setLoading(true);
    setError("");
    setInfo(null);
    setSelectedKey(null);
    try {
      const result = await invoke<MediaInfo>("media_probe", {
        url: trimmed,
        cookies: ctx.cookies,
        cookieEntries: ctx.cookieEntries,
        referrer: ctx.referrer,
        userAgent: ctx.userAgent,
        headers: ctx.headers,
        mediaAudioUrl: ctx.mediaAudioUrl,
        playlistBody: ctx.playlistBody,
      });
      setInfo(result);
      setSelectedKey(null);
    } catch (caught) {
      setError(String(caught));
    } finally {
      setLoading(false);
    }
  };

  const handleInstallYtDlp = async () => {
    setInstallingYtDlp(true);
    setInstallError("");
    try {
      await invoke<string>("install_yt_dlp_cmd");
      const ok = await invoke<boolean>("yt_dlp_available").catch(() => false);
      setAvailable(ok);
      if (ok && url.trim()) {
        await analyze(url.trim());
      }
    } catch (err) {
      setInstallError(String(err));
    } finally {
      setInstallingYtDlp(false);
    }
  };

  useEffect(() => {
    if (!open) return;
    setInfo(null);
    setSelectedKey(null);
    setLoading(false);
    setError("");
    setInstallError("");
    let cancelled = false;

    invoke<boolean>("yt_dlp_available")
      .then((value) => {
        if (!cancelled) setAvailable(value);
      })
      .catch(() => {
        if (!cancelled) setAvailable(false);
      });

    invoke<boolean>("ffmpeg_available")
      .then((value) => {
        if (!cancelled) setFfmpegAvailable(value);
      })
      .catch(() => {
        if (!cancelled) setFfmpegAvailable(null);
      });

    const activeContext = grabContextRef.current ?? null;
    const targetUrl = (initialUrl ?? activeContext?.url ?? "").trim();
    setUrl(targetUrl);

    if (targetUrl) {
      const ctx = scopeContextForUrl(targetUrl, activeContext);
      setLoading(true);
      invoke<MediaInfo>("media_probe", {
        url: targetUrl,
        cookies: ctx.cookies,
        cookieEntries: ctx.cookieEntries,
        referrer: ctx.referrer,
        userAgent: ctx.userAgent,
        headers: ctx.headers,
        mediaAudioUrl: ctx.mediaAudioUrl,
        playlistBody: ctx.playlistBody,
      })
        .then((result) => {
          if (cancelled) return;
          setInfo(result);
          setSelectedKey(null);
        })
        .catch((err) => {
          if (cancelled) return;
          setError(String(err));
        })
        .finally(() => {
          if (!cancelled) setLoading(false);
        });
    } else {
      const timer = window.setTimeout(() => inputRef.current?.focus(), 60);
      return () => {
        cancelled = true;
        window.clearTimeout(timer);
      };
    }

    return () => {
      cancelled = true;
    };
  }, [open, initialUrl, grabContext?.grabId]);

  if (!open) return null;

  const keyedFormats = info
    ? info.formats.map((format, index) => ({ format, key: formatKey(format, index) }))
    : [];
  const chosenEntry = selectedKey ? keyedFormats.find((entry) => entry.key === selectedKey) ?? null : null;
  const chosenFormat = chosenEntry?.format ?? null;
  const mediaCategory = chosenFormat?.kind === "audio" ? "music" : "video";
  const displayDir = defaultDir
    ? categoryRouting
      ? joinCategoryPath(defaultDir, mediaCategory, { categoryRouting, knownBaseDir: defaultDir })
      : defaultDir
    : "";

  const downloadTargetUrl = (info?.webpageUrl || url).trim();

  const startDownload = () => {
    if (!info || !downloadTargetUrl) return;
    const ctx = scopeContextForUrl(downloadTargetUrl, grabContext);
    onDownload({
      url: downloadTargetUrl,
      formatId: chosenFormat ? chosenFormat.formatId : null,
      fileStem: info.title,
      expectedSize: chosenFormat ? chosenFormat.filesize : null,
      cookies: ctx.cookies,
      cookieEntries: ctx.cookieEntries,
      referrer: ctx.referrer,
      userAgent: ctx.userAgent,
      headers: ctx.headers,
      formatKind: chosenFormat ? chosenFormat.kind : null,
      extension: chosenFormat ? chosenFormat.extension : null,
      formatHasAudio: chosenFormat ? chosenFormat.hasAudio : null,
      mediaAudioUrl: ctx.mediaAudioUrl,
      playlistBody: ctx.playlistBody,
    });
    onClose();
  };

  const grouped = info
    ? [
        { kind: "video", label: "Video", entries: keyedFormats.filter((entry) => entry.format.kind === "video") },
        { kind: "audio", label: "Audio only", entries: keyedFormats.filter((entry) => entry.format.kind === "audio") },
      ].filter((group) => group.entries.length > 0)
    : [];

  return (
    <Modal
      title="Download Video"
      subtitle="YouTube, Bilibili, Facebook, Instagram, X, TikTok, Vimeo, Reddit, HLS/DASH & more."
      icon={<Icon name="media" size={18} />}
      width={700}
      onClose={onClose}
      footer={
        <>
          <span className="modal-hint">
            {available === false
              ? "yt-dlp not detected"
              : displayDir
                ? `Saved to ${displayDir}`
                : "Files are saved to your download folder"}
          </span>
          <div className="modal-actions">
            <button className="secondary-button" onClick={onClose}>
              Cancel
            </button>
            <button className="primary-button" onClick={startDownload} disabled={!info || !downloadTargetUrl}>
              <Icon name="download" size={15} /> Download
            </button>
          </div>
        </>
      }
    >
      {available === false ? (
        <div className="inline-warning">
          <Icon name="warning" size={16} />
          <div style={{ flex: 1 }}>
            <strong>yt-dlp is required for site media.</strong>
            <p>
              Install it with 1 click below, or run <code>sudo apt install yt-dlp</code> /{" "}
              <code>python3 -m pip install -U yt-dlp</code>.
            </p>
            <div style={{ marginTop: "8px", display: "flex", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
              <button
                type="button"
                className="primary-button compact"
                onClick={handleInstallYtDlp}
                disabled={installingYtDlp}
              >
                {installingYtDlp ? <span className="spinner" /> : <Icon name="download" size={13} />}
                {installingYtDlp ? "Installing yt-dlp…" : "Install yt-dlp"}
              </button>
              {installError ? <span style={{ fontSize: "12px", color: "#ef4444" }}>{installError}</span> : null}
            </div>
          </div>
        </div>
      ) : null}

      {ffmpegAvailable === false ? (
        <div className="inline-warning">
          <Icon name="warning" size={16} />
          <div>
            <strong>ffmpeg not detected.</strong>
            <p>
              Merging high-resolution 1080p/4K or DASH streams (such as Bilibili and YouTube) requires{" "}
              <code>ffmpeg</code>. Install it with <code>sudo apt install ffmpeg</code>.
            </p>
          </div>
        </div>
      ) : null}

      <div className="media-url-row">
        <input
          ref={inputRef}
          className="text-input"
          value={url}
          onChange={(event) => setUrl(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") analyze();
          }}
          placeholder="Paste a video or stream link"
          spellCheck={false}
        />
        <button className="primary-button" onClick={() => analyze()} disabled={loading || !url.trim()}>
          {loading ? <span className="spinner" /> : <Icon name="search" size={15} />}
          {loading ? "Analyzing…" : "Analyze"}
        </button>
      </div>

      {error ? (
        <div className="inline-error" role="alert">
          <Icon name="warning" size={15} />
          <pre>{error}</pre>
        </div>
      ) : null}

      {info ? (
        <div className="media-result">
          <div className="media-summary">
            {info.thumbnail ? (
              <img
                src={info.thumbnail}
                alt=""
                className="media-thumb"
                onError={(event) => {
                  (event.currentTarget as HTMLImageElement).style.display = "none";
                }}
              />
            ) : (
              <div className="media-thumb placeholder">
                <Icon name="video" size={26} />
              </div>
            )}
            <div className="media-meta">
              <h3 title={info.title}>{info.title}</h3>
              <p>
                {info.uploader ? `${info.uploader} · ` : ""}
                {formatDuration(info.duration)} · {info.extractor}
              </p>
              <p className="muted">
                {info.formats.length > 0
                  ? `${info.formats.length} formats available`
                  : "Best default quality available"}
              </p>
            </div>
          </div>

          <div className="format-list">
            <label className={`format-row ${selectedKey === null ? "selected" : ""}`}>
              <input type="radio" checked={selectedKey === null} onChange={() => setSelectedKey(null)} />
              <span className="format-label">Best available quality (Universal MP4)</span>
              <span className="format-detail">H.264 video + AAC audio, plays anywhere on Linux &amp; Windows</span>
            </label>
            {grouped.map((group) => (
              <div key={group.kind}>
                <div className="format-group-label">{group.label}</div>
                {group.entries.map(({ format, key }) => (
                  <FormatRow
                    key={key}
                    format={format}
                    selected={selectedKey === key}
                    onSelect={() => setSelectedKey(key)}
                  />
                ))}
              </div>
            ))}
          </div>
        </div>
      ) : (
        !loading && (
          <div className="media-placeholder">
            <Icon name="globe" size={30} />
            <p>Paste a link and press Analyze to list available qualities.</p>
            <small>Downloading media may be subject to the site's terms of service.</small>
          </div>
        )
      )}
    </Modal>
  );
}

function FormatRow({
  format,
  selected,
  onSelect,
}: {
  format: MediaFormat;
  selected: boolean;
  onSelect: () => void;
}) {
  const resolution = format.height ? `${format.width ?? "?"}×${format.height}` : format.kind === "audio" ? "Audio" : "—";
  const details = [
    resolution,
    format.fps ? `${Math.round(format.fps)} fps` : null,
    format.filesize ? formatBytes(format.filesize) : null,
    format.bitrate ? `${Math.round(format.bitrate / 1000)} kbps` : null,
    format.hasAudio ? "with audio" : "no audio",
  ]
    .filter(Boolean)
    .join(" · ");

  return (
    <label className={`format-row ${selected ? "selected" : ""}`}>
      <input type="radio" checked={selected} onChange={onSelect} />
      <span className="format-label">{format.label}</span>
      <span className="format-detail">{details}</span>
    </label>
  );
}
