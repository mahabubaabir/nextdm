import type { DownloadInfo, DownloadStatus, Settings } from "./types";

export const CATEGORIES = [
  { id: "documents", label: "Documents" },
  { id: "music", label: "Music" },
  { id: "video", label: "Video" },
  { id: "programs", label: "Programs" },
  { id: "compressed", label: "Compressed" },
  { id: "images", label: "Images" },
  { id: "other", label: "Other" },
] as const;

export const DEFAULT_SETTINGS: Settings = {
  theme: "classic",
  defaultDir: "",
  categoryRouting: true,
  maxConnections: 8,
  speedLimit: 0,
  clipboardMonitor: false,
  notifications: true,
  confirmRemove: true,
  autoResume: true,
  closeToTray: true,
  videoBadgeStyle: "compact",
  compactView: false,
  autostart: true,
};

export function readSettings(raw: Record<string, unknown>, defaultDir: string): Settings {
  const theme =
    raw.theme === "dark" || raw.theme === "glass" || raw.theme === "material3" || raw.theme === "system"
      ? (raw.theme as Settings["theme"])
      : "classic";
  return {
    theme,
    defaultDir: typeof raw.default_dir === "string" ? raw.default_dir : defaultDir,
    categoryRouting: raw.category_routing === undefined ? true : Boolean(raw.category_routing),
    maxConnections: Number(raw.max_connections) || DEFAULT_SETTINGS.maxConnections,
    speedLimit: Number(raw.speed_limit) || 0,
    clipboardMonitor: Boolean(raw.clipboard_monitor),
    notifications: raw.notifications === undefined ? true : Boolean(raw.notifications),
    confirmRemove: raw.confirm_remove === undefined ? true : Boolean(raw.confirm_remove),
    autoResume: raw.auto_resume === undefined ? true : Boolean(raw.auto_resume),
    closeToTray: raw.close_to_tray === undefined ? true : Boolean(raw.close_to_tray),
    videoBadgeStyle: raw.video_badge_style === "full" ? "full" : "compact",
    compactView: Boolean(raw.compact_view),
    autostart: true,
  };
}

export function categorySubfolder(category: string): string {
  switch (category?.toLowerCase()) {
    case "video":
      return "Video";
    case "compressed":
      return "Compressed";
    case "documents":
      return "Documents";
    case "music":
      return "Music";
    case "programs":
      return "Programs";
    case "images":
      return "Images";
    default:
      return "";
  }
}

export function joinCategoryPath(
  baseDir: string,
  category: string,
  options?: { categoryRouting?: boolean; replaceCategory?: string; knownBaseDir?: string },
): string {
  if (!baseDir) return "";
  const sep = baseDir.includes("\\") ? "\\" : "/";
  const cleanBase = baseDir.replace(/[\\/]+$/, "");
  if (options?.categoryRouting === false) return cleanBase;

  const sub = categorySubfolder(category);
  const parts = cleanBase.split(/[\\/]/);
  const lastPart = parts[parts.length - 1] ?? "";
  const cleanKnownBase = options?.knownBaseDir?.replace(/[\\/]+$/, "") ?? "";
  const isKnownBase = Boolean(cleanKnownBase && cleanBase === cleanKnownBase);

  let stem = cleanBase;
  if (!isKnownBase && options?.replaceCategory) {
    const prevSub = categorySubfolder(options.replaceCategory);
    if (prevSub && lastPart.toLowerCase() === prevSub.toLowerCase()) {
      parts.pop();
      stem = parts.join(sep);
    }
  }

  if (!sub) return stem || cleanBase;
  const stemParts = stem.split(/[\\/]/);
  const stemLast = stemParts[stemParts.length - 1] ?? "";
  if (stemLast.toLowerCase() === sub.toLowerCase()) {
    return stem;
  }
  return stem ? `${stem}${sep}${sub}` : `${sep}${sub}`;
}

const STATUS_LABELS: Record<DownloadStatus, string> = {
  queued: "Queued",
  connecting: "Connecting",
  downloading: "Downloading",
  paused: "Paused",
  completed: "Complete",
  error: "Error",
  cancelled: "Cancelled",
  scheduled: "Scheduled",
};

export function statusLabel(status: DownloadStatus): string {
  return STATUS_LABELS[status] ?? status;
}

export function categoryLabel(category: string): string {
  return CATEGORIES.find((item) => item.id === category)?.label ?? "Other";
}

export function formatBytes(bytes: number | null | undefined, precision = 1): string {
  if (bytes == null || Number.isNaN(bytes) || bytes < 0) return "—";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(value >= 100 ? 0 : precision)} ${units[unit]}`;
}

export function formatSpeed(bytesPerSecond: number | null | undefined): string {
  if (!bytesPerSecond || bytesPerSecond <= 0) return "—";
  return `${formatBytes(bytesPerSecond)}/s`;
}

export function formatEta(seconds: number | null | undefined): string {
  if (seconds == null || !Number.isFinite(seconds) || seconds <= 0) return "—";
  const total = Math.round(seconds);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  if (hours > 0) return `${hours}h ${String(minutes).padStart(2, "0")}m`;
  if (minutes > 0) return `${minutes}m ${String(secs).padStart(2, "0")}s`;
  return `${secs}s`;
}

export function formatDate(value: string | null | undefined): string {
  if (!value) return "—";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "—";
  return date.toLocaleString(undefined, {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function formatDuration(seconds: number | null | undefined): string {
  if (seconds == null || !Number.isFinite(seconds)) return "—";
  const total = Math.round(seconds);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  if (hours > 0) return `${hours}:${String(minutes).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
  return `${minutes}:${String(secs).padStart(2, "0")}`;
}

export function progressOf(download: DownloadInfo): number | null {
  if (!download.totalSize || download.totalSize <= 0) {
    return download.status === "completed" ? 1 : null;
  }
  return Math.min(1, Math.max(0, download.downloaded / download.totalSize));
}

export function isActive(download: DownloadInfo): boolean {
  return ["queued", "connecting", "downloading"].includes(download.status);
}

export function isPaused(download: DownloadInfo): boolean {
  return download.status === "paused";
}

export function isFinished(download: DownloadInfo): boolean {
  return download.status === "completed";
}

export function cx(...values: Array<string | false | null | undefined>): string {
  return values.filter(Boolean).join(" ");
}

export function fileNameFromUrl(url: string): string {
  try {
    const parsed = new URL(url);
    const segments = parsed.pathname.split("/").filter(Boolean);
    return decodeURIComponent(segments[segments.length - 1] ?? "download");
  } catch {
    return "download";
  }
}

export function isProbablyUrl(value: string): boolean {
  try {
    const parsed = new URL(value);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

export const DOWNLOADABLE_EXTENSIONS = [
  ".zip", ".rar", ".7z", ".tar", ".gz", ".bz2", ".xz", ".zst", ".tgz",
  ".tar.gz", ".tar.bz2", ".tar.xz", ".iso",
  ".deb", ".rpm", ".appimage", ".exe", ".msi", ".dmg", ".pkg", ".apk",
  ".mp4", ".mkv", ".avi", ".mov", ".webm", ".flv", ".3gp", ".m4v",
  ".mp3", ".m4a", ".flac", ".wav", ".ogg", ".opus", ".aac",
  ".m3u8", ".mpd", ".m4s",
  ".pdf", ".docx", ".xlsx", ".pptx", ".epub",
];

const NON_MEDIA_DOWNLOAD_EXTENSIONS = [
  ".zip", ".rar", ".7z", ".tar", ".gz", ".bz2", ".xz", ".zst", ".tgz",
  ".tar.gz", ".tar.bz2", ".tar.xz", ".iso",
  ".deb", ".rpm", ".appimage", ".exe", ".msi", ".dmg", ".pkg", ".apk",
  ".pdf", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".epub", ".txt", ".csv", ".json",
];

const MEDIA_HOSTS = [
  "bilibili.com", "b23.tv", "bilibili.tv", "bilivideo.com", "bilivideo.cn",
  "youtube.com", "music.youtube.com", "youtube-nocookie.com", "youtu.be",
  "facebook.com", "fb.watch", "instagram.com", "tiktok.com",
  "twitter.com", "x.com", "reddit.com", "v.redd.it", "redd.it",
  "vimeo.com", "dailymotion.com", "dai.ly", "twitch.tv", "clips.twitch.tv",
  "kick.com", "odysee.com", "streamable.com", "soundcloud.com", "rumble.com",
  "streamtape.com", "wistia.com", "wistia.net", "loom.com", "bitchute.com",
  "jwplatform.com", "kaltura.com", "vk.com", "ok.ru",
];

const TWO_LABEL_PUBLIC_SUFFIXES = new Set([
  "co.uk", "org.uk", "ac.uk", "gov.uk",
  "co.jp", "ne.jp", "or.jp",
  "com.au", "net.au", "org.au",
  "com.br", "com.mx", "com.cn", "com.tw", "com.hk",
  "co.in", "co.kr", "co.nz", "co.za",
]);

export function hostMatches(hostname: string, domain: string): boolean {
  const h = hostname.toLowerCase().replace(/\.+$/, "");
  const d = domain.toLowerCase().replace(/^\.+|\.+$/g, "");
  if (!h || !d) return false;
  return h === d || h.endsWith(`.${d}`);
}

function registrableDomain(hostname: string): string {
  const h = hostname.toLowerCase().replace(/\.+$/, "");
  if (!h) return "";
  if (h.includes(":") || /^\d{1,3}(\.\d{1,3}){3}$/.test(h)) return h;
  const parts = h.split(".").filter(Boolean);
  if (parts.length <= 2) return parts.join(".");
  const lastTwo = parts.slice(-2).join(".");
  if (TWO_LABEL_PUBLIC_SUFFIXES.has(lastTwo) && parts.length >= 3) {
    return parts.slice(-3).join(".");
  }
  return lastTwo;
}

export function sameSiteOrigin(a: string, b: string): boolean {
  if (!a || !b) return false;
  try {
    const hostA = new URL(a).hostname;
    const hostB = new URL(b).hostname;
    if (!hostA || !hostB) return false;
    if (hostMatches(hostA, hostB) || hostMatches(hostB, hostA)) return true;
    const regA = registrableDomain(hostA);
    const regB = registrableDomain(hostB);
    return Boolean(regA && regB && regA === regB);
  } catch {
    return false;
  }
}

export function isDownloadableUrl(url: string): boolean {
  if (!isProbablyUrl(url)) return false;
  try {
    const parsed = new URL(url);
    const pathname = parsed.pathname.toLowerCase();
    return DOWNLOADABLE_EXTENSIONS.some((ext) => pathname.endsWith(ext));
  } catch {
    return false;
  }
}

export function isMediaSiteUrl(url: string): boolean {
  if (!isProbablyUrl(url)) return false;
  try {
    const parsed = new URL(url);
    const host = parsed.hostname.toLowerCase();
    const path = parsed.pathname.toLowerCase();
    if (NON_MEDIA_DOWNLOAD_EXTENSIONS.some((ext) => path.endsWith(ext))) {
      return false;
    }
    if (path.includes(".m3u8") || path.includes(".mpd") || path.includes(".f4m") || path.includes(".ism/")) {
      return true;
    }
    return MEDIA_HOSTS.some((domain) => hostMatches(host, domain));
  } catch {
    return false;
  }
}

export function playCompletionSound(): void {
  try {
    const AudioCtx = window.AudioContext || (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
    if (!AudioCtx) return;
    const ctx = new AudioCtx();
    const now = ctx.currentTime;

    // First tone (pleasant C5 ~523.25 Hz)
    const osc1 = ctx.createOscillator();
    const gain1 = ctx.createGain();
    osc1.type = "sine";
    osc1.frequency.setValueAtTime(523.25, now);
    gain1.gain.setValueAtTime(0.18, now);
    gain1.gain.exponentialRampToValueAtTime(0.001, now + 0.18);
    osc1.connect(gain1);
    gain1.connect(ctx.destination);
    osc1.start(now);
    osc1.stop(now + 0.18);

    // Second ascending tone (crisp G5 ~783.99 Hz)
    const osc2 = ctx.createOscillator();
    const gain2 = ctx.createGain();
    osc2.type = "sine";
    osc2.frequency.setValueAtTime(783.99, now + 0.12);
    gain2.gain.setValueAtTime(0.22, now + 0.12);
    gain2.gain.exponentialRampToValueAtTime(0.001, now + 0.38);
    osc2.connect(gain2);
    gain2.connect(ctx.destination);
    osc2.start(now + 0.12);
    osc2.stop(now + 0.38);
  } catch {
    /* AudioContext not allowed or not supported */
  }
}
