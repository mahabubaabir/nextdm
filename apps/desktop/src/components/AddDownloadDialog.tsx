import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { Modal } from "./Modal";
import { Icon } from "./Icons";
import { isDownloadableUrl, isMediaSiteUrl, isProbablyUrl } from "../lib";
import type { DownloadInfo } from "../types";

function isStreamManifestUrl(url: string): boolean {
  return /\.(m3u8|mpd|f4m)(\?|$|#)|\.ism\//i.test(url);
}

export function AddDownloadDialog({
  open,
  defaultDir,
  maxConnections,
  initialUrls,
  onClose,
  onAdded,
  onOpenMediaExtractor,
}: {
  open: boolean;
  defaultDir: string;
  maxConnections: number;
  initialUrls?: string;
  onClose: () => void;
  onAdded: (count: number) => void;
  onOpenMediaExtractor?: (url: string) => void;
}) {
  const [urls, setUrls] = useState("");
  const [directory, setDirectory] = useState(defaultDir);
  const [fileName, setFileName] = useState("");
  const [referrer, setReferrer] = useState("");
  const [connections, setConnections] = useState(Math.max(1, Math.min(32, maxConnections)));
  const [startNow, setStartNow] = useState(true);
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState("");
  const [error, setError] = useState("");
  const urlRef = useRef<HTMLTextAreaElement | null>(null);

  useEffect(() => {
    if (!open) return;
    setUrls(initialUrls ?? "");
    setDirectory(defaultDir);
    setFileName("");
    setReferrer("");
    setConnections(Math.max(1, Math.min(32, maxConnections)));
    setStartNow(true);
    setBusy(false);
    setError("");
    setProgress("");
    const timer = window.setTimeout(() => urlRef.current?.focus(), 60);
    return () => window.clearTimeout(timer);
  }, [open, initialUrls, defaultDir, maxConnections]);

  if (!open) return null;

  const trimmedLines = urls
    .split(/\r?\n/)
    .map((value) => value.trim())
    .filter(Boolean);
  const singleMediaUrl =
    trimmedLines.length === 1 &&
    isMediaSiteUrl(trimmedLines[0]) &&
    (isStreamManifestUrl(trimmedLines[0]) || !isDownloadableUrl(trimmedLines[0]))
      ? trimmedLines[0]
      : null;

  const submit = async () => {
    const list = urls
      .split(/\r?\n/)
      .map((value) => value.trim())
      .filter(Boolean);

    if (list.length === 0) {
      setError("Enter at least one URL.");
      return;
    }
    const invalid = list.filter((value) => !isProbablyUrl(value));
    if (invalid.length > 0) {
      setError(`Not a valid http(s) URL: ${invalid[0]}`);
      return;
    }

    if (
      list.length === 1 &&
      onOpenMediaExtractor &&
      isMediaSiteUrl(list[0]) &&
      (isStreamManifestUrl(list[0]) || !isDownloadableUrl(list[0]))
    ) {
      onOpenMediaExtractor(list[0]);
      onClose();
      return;
    }

    setBusy(true);
    setError("");
    const failures: string[] = [];
    let added = 0;

    const normalizedDir = directory.trim().replace(/[\\/]+$/, "");
    const normalizedDefault = defaultDir.trim().replace(/[\\/]+$/, "");
    const directoryOverride = normalizedDir && normalizedDir !== normalizedDefault ? directory.trim() : null;
    const trimmedReferrer = referrer.trim() || null;

    for (const [index, url] of list.entries()) {
      setProgress(list.length > 1 ? `Adding ${index + 1} of ${list.length}…` : "Contacting server…");
      try {
        await invoke<DownloadInfo>("add_download", {
          spec: {
            url,
            directory: directoryOverride,
            fileName: list.length === 1 && fileName.trim() ? fileName.trim() : null,
            referrer: trimmedReferrer,
            headers: {},
            maxConnections: connections,
            startImmediately: startNow,
          },
        });
        added += 1;
      } catch (caught) {
        failures.push(`${url}: ${String(caught)}`);
      }
    }

    setBusy(false);
    setProgress("");

    if (added > 0) onAdded(added);
    if (failures.length > 0) {
      setError(failures.join("\n"));
      return;
    }
    onClose();
  };

  return (
    <Modal
      title="Add Download"
      subtitle="Paste one or more links, one per line."
      icon={<Icon name="add" size={18} />}
      width={620}
      onClose={busy ? () => undefined : onClose}
      closeDisabled={busy}
      footer={
        <>
          <span className="modal-hint">Ctrl+N</span>
          <div className="modal-actions">
            <button className="secondary-button" onClick={onClose} disabled={busy}>
              Cancel
            </button>
            <button className="primary-button" onClick={submit} disabled={busy}>
              {busy ? <span className="spinner" /> : <Icon name="download" size={15} />}
              {busy ? "Adding…" : "Start Download"}
            </button>
          </div>
        </>
      }
    >
      <div className="form-grid">
        <label className="field-label">Address</label>
        <textarea
          ref={urlRef}
          className="url-textarea"
          rows={urls.includes("\n") ? 5 : 3}
          value={urls}
          onChange={(event) => setUrls(event.target.value)}
          placeholder={"https://example.com/file.zip\nhttps://example.com/video.mp4"}
          spellCheck={false}
          disabled={busy}
        />

        <label className="field-label">Save to</label>
        <div className="input-row">
          <input
            className="text-input"
            value={directory}
            onChange={(event) => setDirectory(event.target.value)}
            placeholder={defaultDir}
            disabled={busy}
          />
          <button
            className="secondary-button compact"
            disabled={busy}
            onClick={async () => {
              try {
                const selected = await openDialog({ directory: true, multiple: false, defaultPath: directory });
                if (typeof selected === "string") setDirectory(selected);
              } catch {
                /* dialog cancelled */
              }
            }}
          >
            <Icon name="folder" size={14} /> Browse
          </button>
        </div>

        <label className="field-label">File name</label>
        <input
          className="text-input"
          value={fileName}
          onChange={(event) => setFileName(event.target.value)}
          placeholder="Use server file name"
          disabled={busy || urls.split(/\r?\n/).filter((value) => value.trim()).length > 1}
        />

        <label className="field-label">Referrer</label>
        <input
          className="text-input"
          value={referrer}
          onChange={(event) => setReferrer(event.target.value)}
          placeholder="Optional (for hotlink-protected links)"
          spellCheck={false}
          disabled={busy}
        />

        <label className="field-label">Connections</label>
        <div className="inline-field">
          <input
            className="number-input"
            type="number"
            min={1}
            max={32}
            value={connections}
            onChange={(event) => setConnections(Math.max(1, Math.min(32, Number(event.target.value) || 1)))}
            disabled={busy}
          />
          <span className="field-help">Parallel segments for servers that support byte ranges.</span>
        </div>

        <label className="field-label">Options</label>
        <label className="checkbox-row">
          <input type="checkbox" checked={startNow} onChange={(event) => setStartNow(event.target.checked)} disabled={busy} />
          <span>Start download immediately</span>
        </label>
      </div>

      {singleMediaUrl && onOpenMediaExtractor ? (
        <div className="inline-info" style={{ justifyContent: "space-between", gap: "10px" }}>
          <span>Media site or stream detected — use the Video Extractor for best quality.</span>
          <button
            type="button"
            className="secondary-button compact"
            onClick={() => {
              onOpenMediaExtractor(singleMediaUrl);
              onClose();
            }}
          >
            Open Extractor
          </button>
        </div>
      ) : null}

      {progress ? (
        <div className="inline-info">
          <span className="spinner dark" /> {progress}
        </div>
      ) : null}

      {error ? (
        <div className="inline-error" role="alert">
          <Icon name="warning" size={15} />
          <pre>{error}</pre>
        </div>
      ) : null}
    </Modal>
  );
}
