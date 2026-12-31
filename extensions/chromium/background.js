/* NextDM browser integration — Chromium and Firefox.
 *
 * Intercepts direct downloads, sniffs HLS/DASH/progressive/split-track media
 * streams per tab, captures one-shot signed HLS playlist bodies, and hands
 * downloads to the NextDM native messaging host with cookies, headers, and
 * referrer context.
 */

const HOST_NAME = "com.nextdm.host";
const OWN_EXTENSION_ID =
  (chrome.runtime && chrome.runtime.id) || "ciljeaclhfhipchfaocjmoanpbacibli";

const SESSION_MEDIA_KEY = "nextdm_tab_media";
const SYNC_ALARM_NAME = "nextdm-sync-settings";
const MAX_PLAYLIST_BYTES = 256 * 1024;
const MAX_PLAYLIST_CACHE = 64;
const MAX_NATIVE_BYTES = 950 * 1024;
const MAX_MEDIA_PER_TAB = 50;
const MAX_TABS_STORED = 100;
const HEADER_TTL_MS = 60 * 1000;
const TINY_CHUNK_BYTES = 100 * 1024;

const MEDIA_HOSTS = [
  "youtube.com",
  "youtube-nocookie.com",
  "youtu.be",
  "facebook.com",
  "fb.watch",
  "instagram.com",
  "tiktok.com",
  "twitter.com",
  "x.com",
  "reddit.com",
  "v.redd.it",
  "redd.it",
  "vimeo.com",
  "dailymotion.com",
  "dai.ly",
  "twitch.tv",
  "kick.com",
  "bilibili.com",
  "b23.tv",
  "bilibili.tv",
  "bilivideo.com",
  "bilivideo.cn",
  "acgvideo.com",
  "odysee.com",
  "streamable.com",
  "soundcloud.com",
  "rumble.com",
  "streamtape.com",
  "wistia.com",
  "wistia.net",
  "loom.com",
  "bitchute.com",
  "jwplatform.com",
  "kaltura.com",
  "vk.com",
  "ok.ru",
];

const PLATFORM_LABELS = [
  ["youtube.com", "YouTube"],
  ["youtube-nocookie.com", "YouTube"],
  ["youtu.be", "YouTube"],
  ["bilibili.com", "Bilibili"],
  ["b23.tv", "Bilibili"],
  ["bilibili.tv", "Bilibili"],
  ["facebook.com", "Facebook"],
  ["fb.watch", "Facebook"],
  ["instagram.com", "Instagram"],
  ["tiktok.com", "TikTok"],
  ["twitter.com", "X"],
  ["x.com", "X"],
  ["reddit.com", "Reddit"],
  ["v.redd.it", "Reddit"],
  ["redd.it", "Reddit"],
  ["vimeo.com", "Vimeo"],
  ["dailymotion.com", "Dailymotion"],
  ["dai.ly", "Dailymotion"],
  ["twitch.tv", "Twitch"],
  ["kick.com", "Kick"],
  ["odysee.com", "Odysee"],
  ["streamable.com", "Streamable"],
  ["soundcloud.com", "SoundCloud"],
  ["rumble.com", "Rumble"],
  ["streamtape.com", "Streamtape"],
  ["wistia.com", "Wistia"],
  ["wistia.net", "Wistia"],
  ["loom.com", "Loom"],
  ["bitchute.com", "BitChute"],
  ["jwplatform.com", "JW Platform"],
  ["kaltura.com", "Kaltura"],
  ["vk.com", "VK"],
  ["ok.ru", "OK.ru"],
];

const PROGRESSIVE_VIDEO_EXTS = new Set(["mp4", "webm", "flv", "mkv", "mov", "3gp", "m4v"]);
const PROGRESSIVE_AUDIO_EXTS = new Set(["m4a", "mp3", "aac", "ogg", "opus", "wav", "flac"]);
const IGNORED_SEGMENT_EXTS = new Set(["ts", "m4s", "cmfv", "cmfa", "vtt", "srt", "webvtt"]);
const HTML_EXTS = new Set(["html", "htm", "xhtml", "mhtml", "shtml", "php", "asp", "aspx", "jsp"]);
const EXTM3U_RE = /^\uFEFF?\s*#EXTM3U/;
const MASTER_HLS_RE = /#EXT-X-STREAM-INF\b/i;
const BILIBILI_PATH_RE = /\/upgcxcode\/\d+\/\d+\/(\d+)\/\1-\d+-(\d+)\.m4s$/i;
const META_AD_RE = /\.ad\.|-ads/i;

const reopening = new Set();
const pendingHeaders = new Map(); // requestId -> { referer, origin, userAgent, headers, tabId, ts }
const playlistBodies = new Map(); // `${tabId}:${stripHash(url)}` -> body (LRU insertion order)
const tabMediaMap = new Map(); // tabId -> { pageUrl, items: [] }

let hasAllUrlsAccess = true;
let badgeFlashUntil = 0;
let badgeFlashTimer = null;
let persistTimer = null;

const sessionStore =
  typeof chrome !== "undefined" && chrome.storage && chrome.storage.session
    ? chrome.storage.session
    : null;

const hydratePromise = hydrateTabMedia();

function hostMatches(hostname, domain) {
  if (!hostname || !domain) return false;
  const h = hostname.toLowerCase().replace(/\.+$/, "");
  const d = domain.toLowerCase().replace(/\.+$/, "");
  return h === d || h.endsWith("." + d);
}

function parseHttpUrl(raw) {
  if (!raw || typeof raw !== "string") return null;
  try {
    const parsed = new URL(raw);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
    return parsed;
  } catch (_) {
    return null;
  }
}

function stripHash(raw) {
  if (!raw || typeof raw !== "string") return "";
  const idx = raw.indexOf("#");
  return idx === -1 ? raw : raw.slice(0, idx);
}

function stripQueryParams(raw, namesToRemove) {
  const parsed = parseHttpUrl(raw);
  if (!parsed) return stripHash(raw);
  parsed.hash = "";
  for (const name of namesToRemove) {
    parsed.searchParams.delete(name);
  }
  return parsed.href;
}

function utf8ByteLength(text) {
  try {
    return new TextEncoder().encode(text).byteLength;
  } catch (_) {
    return text.length;
  }
}

function getPathExtension(pathname) {
  if (!pathname) return "";
  const last = pathname.split("/").pop() || "";
  const dot = last.lastIndexOf(".");
  if (dot <= 0 || dot === last.length - 1) return "";
  return last.slice(dot + 1).toLowerCase();
}

function getManifestKind(url, contentType) {
  const parsed = parseHttpUrl(url);
  const ct = (contentType || "").toLowerCase();
  if (ct.includes("mpegurl")) return "hls";
  if (ct.includes("dash+xml")) return "dash";
  if (!parsed) return null;

  const lowerPath = parsed.pathname.toLowerCase();
  if (lowerPath.endsWith(".m3u8")) return "hls";
  if (lowerPath.endsWith(".mpd")) return "dash";
  if (lowerPath.endsWith(".f4m")) return "f4m";
  if (lowerPath.includes(".ism/")) return "ism";

  const lowerSearch = parsed.search.toLowerCase();
  if (/(?:^|[?&=])[^&]*\.m3u8(?:$|[&/])/.test(lowerSearch)) return "hls";
  if (/(?:^|[?&=])[^&]*\.mpd(?:$|[&/])/.test(lowerSearch)) return "dash";
  return null;
}

function looksLikePlaylist(url, contentType) {
  const ct = (contentType || "").toLowerCase();
  if (ct.includes("mpegurl")) return true;
  if (
    ct.includes("text/html") ||
    ct.includes("application/json") ||
    ct.includes("javascript") ||
    ct.includes("text/css") ||
    ct.startsWith("image/") ||
    ct.startsWith("font/") ||
    ct.startsWith("video/mp4") ||
    ct.startsWith("video/webm") ||
    ct.startsWith("audio/mpeg") ||
    ct.startsWith("audio/mp4")
  ) {
    return false;
  }
  if (getManifestKind(url, contentType) === "hls") return true;
  const lowerUrl = (url || "").toLowerCase();
  if (
    (!ct || ct.includes("text/plain") || ct.includes("application/octet-stream")) &&
    /(?:m3u8|hls|playlist|manifest|master)/.test(lowerUrl)
  ) {
    return true;
  }
  return false;
}

function isMediaSite(url) {
  const parsed = parseHttpUrl(url);
  if (!parsed) return false;
  if (getManifestKind(url, "") !== null) return true;
  return MEDIA_HOSTS.some((domain) => hostMatches(parsed.hostname, domain));
}

function getPlatformLabel(url) {
  const parsed = parseHttpUrl(url);
  if (!parsed) return null;
  for (const [domain, label] of PLATFORM_LABELS) {
    if (hostMatches(parsed.hostname, domain)) return label;
  }
  return null;
}

function isMediaPlatformPageUrl(url) {
  const parsed = parseHttpUrl(url);
  if (!parsed) return false;
  const h = parsed.hostname.toLowerCase();
  const p = parsed.pathname.toLowerCase();
  const q = parsed.search.toLowerCase();

  // Exclude raw CDN hosts
  if (
    hostMatches(h, "bilivideo.com") ||
    hostMatches(h, "bilivideo.cn") ||
    hostMatches(h, "acgvideo.com")
  ) {
    return false;
  }

  if (hostMatches(h, "youtu.be") || hostMatches(h, "fb.watch") || hostMatches(h, "b23.tv") || hostMatches(h, "dai.ly") || hostMatches(h, "redd.it") || hostMatches(h, "v.redd.it")) {
    return p.length > 1;
  }
  if (hostMatches(h, "youtube.com") || hostMatches(h, "youtube-nocookie.com")) {
    return (
      p.startsWith("/watch") ||
      p.startsWith("/shorts/") ||
      p.startsWith("/live/") ||
      p.startsWith("/embed/") ||
      p.startsWith("/playlist") ||
      q.includes("v=")
    );
  }
  if (hostMatches(h, "bilibili.com") || hostMatches(h, "bilibili.tv")) {
    return (
      hostMatches(h, "live.bilibili.com") ||
      hostMatches(h, "player.bilibili.com") ||
      p.includes("/video/") ||
      p.includes("/bangumi/play/") ||
      p.includes("/cheese/") ||
      p.startsWith("/live") ||
      p.includes("/play/")
    );
  }
  if (hostMatches(h, "facebook.com")) {
    return (
      p.includes("/watch") ||
      p.includes("/reel/") ||
      p.includes("/videos/") ||
      p.includes("/share/v/") ||
      p.includes("/share/r/") ||
      q.includes("v=")
    );
  }
  if (hostMatches(h, "instagram.com")) {
    return p.includes("/p/") || p.includes("/reel/") || p.includes("/tv/") || p.includes("/stories/");
  }
  if (hostMatches(h, "twitter.com") || hostMatches(h, "x.com")) {
    return p.includes("/status/") || p.includes("/i/spaces/") || p.includes("/i/broadcasts/");
  }
  if (hostMatches(h, "reddit.com")) {
    return p.includes("/comments/") || /^\/r\/[^/]+\/s\/[^/]+/.test(p);
  }
  if (hostMatches(h, "tiktok.com")) {
    return p.includes("/video/") || p.includes("/photo/") || p.includes("/@");
  }
  if (hostMatches(h, "vimeo.com")) {
    return /\/\d+/.test(p) || hostMatches(h, "player.vimeo.com");
  }
  if (hostMatches(h, "twitch.tv")) {
    return hostMatches(h, "clips.twitch.tv") || p.startsWith("/videos/") || (p.length > 1 && !p.startsWith("/directory"));
  }
  if (hostMatches(h, "dailymotion.com")) {
    return p.includes("/video/") || p.includes("/embed/");
  }
  if (hostMatches(h, "rumble.com")) {
    return p.length > 1 && /^\/(?:v|embed)/.test(p);
  }
  if (hostMatches(h, "streamtape.com")) {
    return p.startsWith("/v/") || p.startsWith("/e/");
  }
  if (hostMatches(h, "loom.com")) {
    return p.startsWith("/share/") || p.startsWith("/embed/");
  }
  if (hostMatches(h, "bitchute.com")) {
    return p.startsWith("/video/") || p.startsWith("/embed/");
  }
  if (hostMatches(h, "wistia.com") || hostMatches(h, "wistia.net")) {
    return p.includes("/embed/") || p.includes("/medias/");
  }
  if (hostMatches(h, "vk.com")) {
    return p.includes("/video") || p.includes("/clip");
  }
  if (hostMatches(h, "ok.ru")) {
    return p.includes("/video");
  }
  if (
    hostMatches(h, "kick.com") ||
    hostMatches(h, "odysee.com") ||
    hostMatches(h, "streamable.com") ||
    hostMatches(h, "soundcloud.com") ||
    hostMatches(h, "jwplatform.com") ||
    hostMatches(h, "kaltura.com")
  ) {
    return p.length > 1;
  }
  return false;
}

function hydrateTabMedia() {
  if (!sessionStore) return Promise.resolve();
  return new Promise((resolve) => {
    try {
      sessionStore.get({ [SESSION_MEDIA_KEY]: {} }, (result) => {
        if (!chrome.runtime.lastError && result && result[SESSION_MEDIA_KEY]) {
          const data = result[SESSION_MEDIA_KEY];
          for (const [key, value] of Object.entries(data)) {
            const tabId = Number(key);
            if (!Number.isFinite(tabId) || tabId < 0 || !value || !Array.isArray(value.items)) {
              continue;
            }
            if (!tabMediaMap.has(tabId)) {
              tabMediaMap.set(tabId, {
                pageUrl: typeof value.pageUrl === "string" ? value.pageUrl : "",
                items: value.items,
              });
            }
          }
        }
        resolve();
      });
    } catch (_) {
      resolve();
    }
  });
}

function schedulePersistTabMedia() {
  if (!sessionStore || persistTimer !== null) return;
  persistTimer = setTimeout(() => {
    persistTimer = null;
    try {
      while (tabMediaMap.size > MAX_TABS_STORED) {
        const oldestKey = tabMediaMap.keys().next().value;
        tabMediaMap.delete(oldestKey);
      }
      const serialized = {};
      for (const [tabId, entry] of tabMediaMap.entries()) {
        serialized[String(tabId)] = entry;
      }
      sessionStore.set({ [SESSION_MEDIA_KEY]: serialized }, () => {
        void chrome.runtime.lastError;
      });
    } catch (_) {
      /* session storage is best effort */
    }
  }, 150);
}

function getTabMediaEntry(tabId) {
  let entry = tabMediaMap.get(tabId);
  if (!entry) {
    entry = { pageUrl: "", items: [] };
    tabMediaMap.set(tabId, entry);
  }
  return entry;
}

function playlistKey(tabId, url) {
  return `${tabId}:${stripHash(url)}`;
}

function setPlaylistBody(tabId, url, body) {
  if (tabId === undefined || tabId === null || tabId < 0) return false;
  if (typeof url !== "string" || typeof body !== "string") return false;
  if (!/^https?:/i.test(url) || !EXTM3U_RE.test(body)) return false;
  if (utf8ByteLength(body) > MAX_PLAYLIST_BYTES) return false;

  const key = playlistKey(tabId, url);
  if (playlistBodies.has(key)) playlistBodies.delete(key);
  playlistBodies.set(key, body);
  while (playlistBodies.size > MAX_PLAYLIST_CACHE) {
    const oldest = playlistBodies.keys().next().value;
    playlistBodies.delete(oldest);
  }
  return true;
}

function getPlaylistBody(tabId, url) {
  if (tabId === undefined || tabId === null || tabId < 0 || !url) return null;
  const key = playlistKey(tabId, url);
  if (!playlistBodies.has(key)) return null;
  const body = playlistBodies.get(key);
  // Refresh LRU order
  playlistBodies.delete(key);
  playlistBodies.set(key, body);
  return body;
}

function clearPlaylistsForTab(tabId) {
  const prefix = `${tabId}:`;
  for (const key of playlistBodies.keys()) {
    if (key.startsWith(prefix)) playlistBodies.delete(key);
  }
}

function clearTabState(tabId, newPageUrl) {
  tabMediaMap.delete(tabId);
  if (newPageUrl) {
    tabMediaMap.set(tabId, { pageUrl: stripHash(newPageUrl), items: [] });
  }
  clearPlaylistsForTab(tabId);
  for (const [reqId, meta] of pendingHeaders.entries()) {
    if (meta.tabId === tabId) pendingHeaders.delete(reqId);
  }
  schedulePersistTabMedia();
  updateTabBadge(tabId);
}

function itemRank(item) {
  if (item.kind === "hls" && item.isMaster) return 7;
  if (item.kind === "split-track" && item.videoUrl && item.audioUrl) return 6;
  if (item.kind === "dash" || item.kind === "f4m" || item.kind === "ism") return 5;
  if (item.kind === "split-track") return 4;
  if (item.kind === "hls") return 3;
  if (item.kind === "video") return 2;
  return 1;
}

function sortMediaItems(items) {
  items.sort((a, b) => {
    const rankDiff = itemRank(b) - itemRank(a);
    if (rankDiff !== 0) return rankDiff;
    const sizeDiff = (b.size || 0) - (a.size || 0);
    if (sizeDiff !== 0) return sizeDiff;
    return (b.updatedAt || 0) - (a.updatedAt || 0);
  });
}

function trimTabItems(items) {
  if (items.length <= MAX_MEDIA_PER_TAB) return;
  sortMediaItems(items);
  items.length = MAX_MEDIA_PER_TAB;
}

function upsertTabMediaItem(tabId, item) {
  if (tabId === undefined || tabId === null || tabId < 0) return;
  const entry = getTabMediaEntry(tabId);
  const idx = entry.items.findIndex((existing) => existing.id === item.id);
  if (idx >= 0) {
    entry.items[idx] = { ...entry.items[idx], ...item };
  } else {
    entry.items.push(item);
  }
  sortMediaItems(entry.items);
  trimTabItems(entry.items);
  schedulePersistTabMedia();
  updateTabBadge(tabId);
}

function sanitizeFilenameBase(raw) {
  if (!raw || typeof raw !== "string") return "";
  return raw
    .replace(/[\u0000-\u001f\u007f]/g, "")
    .replace(/[\\/:*?"<>|]/g, "_")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 150);
}

function filenameFromDisposition(headerVal) {
  if (!headerVal) return null;
  const star = headerVal.match(/filename\*\s*=\s*(?:UTF-8''|utf-8'')([^;]+)/i);
  if (star && star[1]) {
    try {
      const decoded = decodeURIComponent(star[1].trim().replace(/^"|"$/g, ""));
      const clean = sanitizeFilenameBase(decoded);
      if (clean) return clean;
    } catch (_) {
      /* ignore malformed percent-encoding */
    }
  }
  const plain = headerVal.match(/filename\s*=\s*"?([^";]+)"?/i);
  if (plain && plain[1]) {
    const clean = sanitizeFilenameBase(plain[1]);
    if (clean) return clean;
  }
  return null;
}

function filenameFromUrl(rawUrl) {
  const parsed = parseHttpUrl(rawUrl);
  if (!parsed) return null;
  const last = parsed.pathname.split("/").pop() || "";
  if (!last) return null;
  try {
    return sanitizeFilenameBase(decodeURIComponent(last)) || null;
  } catch (_) {
    return sanitizeFilenameBase(last) || null;
  }
}

function headerValue(headers, name) {
  if (!Array.isArray(headers)) return null;
  const target = name.toLowerCase();
  for (const h of headers) {
    if (h && typeof h.name === "string" && h.name.toLowerCase() === target) {
      return typeof h.value === "string" ? h.value : null;
    }
  }
  return null;
}

function parseTotalSizeFromHeaders(responseHeaders) {
  const contentRange = headerValue(responseHeaders, "content-range");
  if (contentRange) {
    const match = contentRange.match(/bytes\s+\d+-\d+\/(\d+)/i);
    if (match && match[1]) {
      const total = parseInt(match[1], 10);
      if (Number.isFinite(total) && total > 0) return { size: total, isPartial: true };
    }
  }
  const contentLength = headerValue(responseHeaders, "content-length");
  if (contentLength) {
    const parsed = parseInt(contentLength, 10);
    if (Number.isFinite(parsed) && parsed > 0) return { size: parsed, isPartial: false };
  }
  return { size: null, isPartial: Boolean(contentRange) };
}

function shouldStripHeader(lowerName) {
  if (!lowerName || lowerName.startsWith(":")) return true;
  if (
    lowerName === "host" ||
    lowerName === "cookie" ||
    lowerName === "range" ||
    lowerName === "accept-encoding" ||
    lowerName === "connection" ||
    lowerName === "expect" ||
    lowerName === "te" ||
    lowerName === "upgrade"
  ) {
    return true;
  }
  if (
    lowerName.startsWith("if-") ||
    lowerName.startsWith("proxy-") ||
    lowerName.startsWith("content-")
  ) {
    return true;
  }
  return false;
}

function sanitizeHeadersObject(rawHeaders) {
  const clean = {};
  if (!rawHeaders || typeof rawHeaders !== "object") return clean;
  for (const [k, v] of Object.entries(rawHeaders)) {
    if (typeof v !== "string" || !v) continue;
    const lower = k.toLowerCase();
    if (shouldStripHeader(lower)) continue;
    clean[k] = v;
  }
  return clean;
}

function prunePendingHeaders() {
  const now = Date.now();
  for (const [reqId, meta] of pendingHeaders.entries()) {
    if (now - meta.ts > HEADER_TTL_MS) {
      pendingHeaders.delete(reqId);
    }
  }
  while (pendingHeaders.size > 500) {
    const oldest = pendingHeaders.keys().next().value;
    pendingHeaders.delete(oldest);
  }
}

function matchBilibiliSplitTrack(rawUrl) {
  const parsed = parseHttpUrl(rawUrl);
  if (!parsed) return null;
  if (
    !hostMatches(parsed.hostname, "bilivideo.com") &&
    !hostMatches(parsed.hostname, "bilivideo.cn") &&
    !hostMatches(parsed.hostname, "acgvideo.com")
  ) {
    return null;
  }
  const match = parsed.pathname.match(BILIBILI_PATH_RE);
  if (!match) return null;
  const cid = match[1];
  const trackId = parseInt(match[2], 10);
  const isAudio = trackId >= 30200 && trackId <= 30299;
  const cleanUrl = stripQueryParams(rawUrl, ["bytestart", "byteend"]);
  return {
    assetKey: `bili:${cid}`,
    platform: "Bilibili",
    isAudio,
    trackScore: trackId,
    cleanUrl,
  };
}

function decodeBase64Json(input) {
  try {
    let b64 = input.replace(/-/g, "+").replace(/_/g, "/");
    while (b64.length % 4 !== 0) b64 += "=";
    return JSON.parse(atob(b64));
  } catch (_) {
    return null;
  }
}

function matchMetaSplitTrack(rawUrl) {
  const parsed = parseHttpUrl(rawUrl);
  if (!parsed) return null;
  if (
    !hostMatches(parsed.hostname, "fbcdn.net") &&
    !hostMatches(parsed.hostname, "cdninstagram.com")
  ) {
    return null;
  }
  if (META_AD_RE.test(parsed.hostname) || META_AD_RE.test(parsed.pathname)) {
    return null;
  }
  if (!parsed.searchParams.has("bytestart") && !parsed.searchParams.has("byteend")) {
    return null;
  }
  const efg = parsed.searchParams.get("efg");
  if (!efg) return null;
  const meta = decodeBase64Json(efg);
  if (!meta || typeof meta !== "object") return null;
  const tag = typeof meta.vencode_tag === "string" ? meta.vencode_tag : "";
  if (!/dash/i.test(tag)) return null;
  const assetId = meta.xpv_asset_id ?? meta.video_id;
  if (assetId === undefined || assetId === null || String(assetId) === "") return null;

  const isAudio = /audio$/i.test(tag);
  const resMatch = tag.match(/(\d{3,4})p/i);
  const resScore = resMatch ? parseInt(resMatch[1], 10) : 0;
  const bitrateScore = Number.isFinite(Number(meta.bitrate)) ? Number(meta.bitrate) : 0;
  const cleanUrl = stripQueryParams(rawUrl, ["bytestart", "byteend"]);

  return {
    assetKey: `meta:${assetId}`,
    platform: hostMatches(parsed.hostname, "cdninstagram.com") ? "Instagram" : "Facebook",
    isAudio,
    trackScore: bitrateScore > 0 ? bitrateScore : resScore * 1000,
    resolution: resMatch ? `${resMatch[1]}p` : null,
    cleanUrl,
  };
}

function buildSplitTrackFormatLabel(item) {
  const hasBoth = Boolean(item.videoUrl && item.audioUrl);
  if (hasBoth) {
    if (item.resolution) return `${item.resolution} · Video+Audio`;
    if (item.videoSize && item.videoSize >= 2 * 1024 * 1024) return "HD · Video+Audio";
    return "Video+Audio";
  }
  if (item.videoUrl) return item.resolution ? `${item.resolution} · Video` : "Video";
  return "Audio";
}

function recordSplitTrack(tabId, match, sizeInfo, reqMeta, pageUrl, tabTitle) {
  const entry = getTabMediaEntry(tabId);
  const existing = entry.items.find((i) => i.id === match.assetKey);
  const now = Date.now();
  const base = existing
    ? { ...existing }
    : {
        id: match.assetKey,
        assetKey: match.assetKey,
        kind: "split-track",
        platform: match.platform,
        title: tabTitle || `${match.platform} Media`,
        url: match.cleanUrl,
        videoUrl: null,
        audioUrl: null,
        mediaAudioUrl: null,
        videoScore: 0,
        audioScore: 0,
        videoSize: null,
        audioSize: null,
        size: null,
        resolution: null,
        isMaster: false,
        hasPlaylistBody: false,
        formatLabel: "Media",
        pageUrl: pageUrl || entry.pageUrl || null,
        referrer: (reqMeta && reqMeta.referer) || pageUrl || entry.pageUrl || null,
        userAgent: (reqMeta && reqMeta.userAgent) || null,
        headers: (reqMeta && reqMeta.headers) || {},
        updatedAt: now,
      };

  const trackSize = sizeInfo.size || 0;
  // Prefer total byte size when known, otherwise track/bitrate score.
  // Replace on tie (>=) so newer signed CDN URLs/headers win.
  const incomingScore = trackSize > 0 ? trackSize : match.trackScore;

  if (match.isAudio) {
    const prevScore = base.audioSize > 0 ? base.audioSize : base.audioScore;
    if (!base.audioUrl || incomingScore >= prevScore) {
      base.audioUrl = match.cleanUrl;
      base.audioScore = Math.max(match.trackScore || 0, 0);
      if (trackSize > 0) base.audioSize = trackSize;
      if (reqMeta) {
        if (reqMeta.headers && Object.keys(reqMeta.headers).length > 0) base.headers = reqMeta.headers;
        if (reqMeta.referer) base.referrer = reqMeta.referer;
        if (reqMeta.userAgent) base.userAgent = reqMeta.userAgent;
      }
    }
  } else {
    const prevScore = base.videoSize > 0 ? base.videoSize : base.videoScore;
    if (!base.videoUrl || incomingScore >= prevScore) {
      base.videoUrl = match.cleanUrl;
      base.videoScore = Math.max(match.trackScore || 0, 0);
      if (trackSize > 0) base.videoSize = trackSize;
      if (match.resolution) base.resolution = match.resolution;
      if (reqMeta) {
        if (reqMeta.headers && Object.keys(reqMeta.headers).length > 0) base.headers = reqMeta.headers;
        if (reqMeta.referer) base.referrer = reqMeta.referer;
        if (reqMeta.userAgent) base.userAgent = reqMeta.userAgent;
      }
    }
  }

  base.url = base.videoUrl || base.audioUrl;
  base.mediaAudioUrl = base.videoUrl && base.audioUrl ? base.audioUrl : null;
  base.size = (base.videoSize || 0) + (base.audioSize || 0) || null;
  base.formatLabel = buildSplitTrackFormatLabel(base);
  if (tabTitle) base.title = tabTitle;
  if (pageUrl) base.pageUrl = pageUrl;
  base.updatedAt = now;

  upsertTabMediaItem(tabId, base);
}

function recordPlaylistBodyAndItem(tabId, url, body, fallbackPageUrl) {
  if (!setPlaylistBody(tabId, url, body)) return;
  const isMaster = MASTER_HLS_RE.test(body);
  const canonical = stripHash(url);
  const entry = getTabMediaEntry(tabId);
  const existing = entry.items.find((i) => i.id === canonical);

  if (existing) {
    existing.isMaster = existing.isMaster || isMaster;
    existing.hasPlaylistBody = true;
    existing.kind = "hls";
    existing.formatLabel = existing.isMaster ? "HLS · Master" : "HLS";
    existing.updatedAt = Date.now();
    sortMediaItems(entry.items);
    schedulePersistTabMedia();
    updateTabBadge(tabId);
  } else {
    upsertTabMediaItem(tabId, {
      id: canonical,
      assetKey: null,
      kind: "hls",
      platform: null,
      title: filenameFromUrl(canonical) || "HLS Stream",
      url: canonical,
      mediaAudioUrl: null,
      size: null,
      isMaster,
      hasPlaylistBody: true,
      formatLabel: isMaster ? "HLS · Master" : "HLS",
      pageUrl: fallbackPageUrl || entry.pageUrl || null,
      referrer: fallbackPageUrl || entry.pageUrl || null,
      userAgent: null,
      headers: {},
      updatedAt: Date.now(),
    });
  }
}

function lookupTabInfo(tabId) {
  return new Promise((resolve) => {
    if (typeof tabId !== "number" || tabId < 0 || !chrome.tabs || !chrome.tabs.get) {
      resolve(null);
      return;
    }
    chrome.tabs.get(tabId, (tab) => {
      if (chrome.runtime.lastError || !tab) {
        resolve(null);
        return;
      }
      resolve(tab);
    });
  });
}

function activeTab() {
  return new Promise((resolve) => {
    chrome.tabs.query({ active: true, lastFocusedWindow: true }, (tabs) => {
      if (chrome.runtime.lastError || !tabs || !tabs[0]) {
        resolve(null);
        return;
      }
      resolve(tabs[0]);
    });
  });
}

function hasHostAccess() {
  return new Promise((resolve) => {
    if (!chrome.permissions || !chrome.permissions.contains) {
      resolve(true);
      return;
    }
    chrome.permissions.contains({ origins: ["<all_urls>"] }, (granted) => {
      if (chrome.runtime.lastError) {
        resolve(true);
        return;
      }
      resolve(Boolean(granted));
    });
  });
}

function updateTabBadge(tabId) {
  if (!hasAllUrlsAccess) return;
  if (Date.now() < badgeFlashUntil) return;
  if (typeof tabId !== "number" || tabId < 0) return;
  const entry = tabMediaMap.get(tabId);
  const count = entry && Array.isArray(entry.items) ? entry.items.length : 0;
  try {
    chrome.action.setBadgeBackgroundColor({ tabId, color: "#1468d4" }, () => {
      void chrome.runtime.lastError;
    });
    chrome.action.setBadgeText(
      { tabId, text: count > 0 ? String(Math.min(count, 99)) : "" },
      () => {
        void chrome.runtime.lastError;
      },
    );
  } catch (_) {
    /* badge is best effort */
  }
}

async function refreshPermissionBadge() {
  const granted = await hasHostAccess();
  hasAllUrlsAccess = granted;
  try {
    if (!granted) {
      await chrome.action.setBadgeBackgroundColor({ color: "#d93025" });
      await chrome.action.setBadgeText({ text: "!" });
    } else {
      chrome.action.getBadgeText({}, (text) => {
        if (!chrome.runtime.lastError && text === "!") {
          chrome.action.setBadgeText({ text: "" }, () => void chrome.runtime.lastError);
        }
      });
      const tab = await activeTab();
      if (tab && typeof tab.id === "number") updateTabBadge(tab.id);
    }
  } catch (_) {
    /* badge is best effort */
  }
  return granted;
}

function flashBadge(text, tabId) {
  badgeFlashUntil = Date.now() + 2500;
  if (badgeFlashTimer !== null) clearTimeout(badgeFlashTimer);
  const color = text === "!" ? "#d93025" : "#1f6fdd";
  const target = typeof tabId === "number" && tabId >= 0 ? { tabId } : {};
  try {
    chrome.action.setBadgeBackgroundColor({ ...target, color }, () => {
      void chrome.runtime.lastError;
    });
    chrome.action.setBadgeText({ ...target, text }, () => void chrome.runtime.lastError);
    badgeFlashTimer = setTimeout(() => {
      badgeFlashTimer = null;
      badgeFlashUntil = 0;
      if (typeof tabId === "number" && tabId >= 0 && hasAllUrlsAccess) {
        updateTabBadge(tabId);
      } else {
        chrome.action.setBadgeText({ ...target, text: "" }, () => {
          void chrome.runtime.lastError;
          void refreshPermissionBadge();
        });
      }
    }, 2500);
  } catch (_) {
    /* badge is best effort */
  }
}

function loadSettings() {
  return new Promise((resolve) => {
    chrome.storage.local.get(
      {
        enabled: true,
        badgeStyle: "compact",
        badgeStyleUserOverride: false,
        lastHostBadgeStyle: null,
      },
      (value) => resolve(value),
    );
  });
}

function nativeMessage(message) {
  return new Promise((resolve, reject) => {
    chrome.runtime.sendNativeMessage(HOST_NAME, message, (response) => {
      const error = chrome.runtime.lastError;
      if (error) {
        reject(new Error(error.message));
        return;
      }
      if (!response) {
        reject(new Error("NextDM did not respond"));
        return;
      }
      if (!response.ok) {
        reject(new Error(response.error || "NextDM rejected the request"));
        return;
      }
      resolve(response);
    });
  });
}

function syncHostSettings() {
  nativeMessage({ type: "ping" })
    .then(async (res) => {
      const hostStyle = res && res.data && res.data.badgeStyle;
      if (!hostStyle || typeof hostStyle !== "string") return;
      const stored = await loadSettings();
      if (!stored.badgeStyleUserOverride) {
        chrome.storage.local.set({
          badgeStyle: hostStyle,
          lastHostBadgeStyle: hostStyle,
        });
      } else if (stored.lastHostBadgeStyle && stored.lastHostBadgeStyle !== hostStyle) {
        // Explicit change made in desktop app overrides previous local browser toggle.
        chrome.storage.local.set({
          badgeStyle: hostStyle,
          lastHostBadgeStyle: hostStyle,
          badgeStyleUserOverride: false,
        });
      } else if (!stored.lastHostBadgeStyle) {
        chrome.storage.local.set({ lastHostBadgeStyle: hostStyle });
      }
    })
    .catch(() => undefined);
}

function ensureSyncAlarm() {
  if (!chrome.alarms || !chrome.alarms.create) return;
  try {
    chrome.alarms.create(SYNC_ALARM_NAME, { periodInMinutes: 1 });
  } catch (_) {
    /* alarms fallback */
  }
}

function getRegistrableDomainCandidates(rawUrl) {
  const parsed = parseHttpUrl(rawUrl);
  if (!parsed) return [null];
  const host = parsed.hostname.toLowerCase();
  const parts = host.split(".").filter(Boolean);
  const candidates = [];
  if (parts.length >= 2) candidates.push(parts.slice(-2).join("."));
  if (parts.length >= 3) candidates.push(parts.slice(-3).join("."));
  if (!candidates.includes(host)) candidates.push(host);
  candidates.push(null);
  return candidates;
}

function getCookiesSingleUrl(url, storeId, firstPartyPageUrl) {
  return new Promise((resolve) => {
    const baseQuery = { url };
    if (storeId) baseQuery.storeId = storeId;

    chrome.cookies.getAll(baseQuery, (cookies) => {
      if (!chrome.runtime.lastError && Array.isArray(cookies)) {
        resolve(cookies);
        return;
      }
      const errMsg = (chrome.runtime.lastError && chrome.runtime.lastError.message) || "";
      if (!/firstpartydomain/i.test(errMsg)) {
        resolve([]);
        return;
      }
      const candidates = getRegistrableDomainCandidates(firstPartyPageUrl || url);
      let idx = 0;
      const tryNext = () => {
        if (idx >= candidates.length) {
          resolve([]);
          return;
        }
        const fpd = candidates[idx++];
        const retryQuery = { ...baseQuery, firstPartyDomain: fpd };
        chrome.cookies.getAll(retryQuery, (retryCookies) => {
          if (!chrome.runtime.lastError && Array.isArray(retryCookies)) {
            resolve(retryCookies);
            return;
          }
          tryNext();
        });
      };
      tryNext();
    });
  });
}

function cookieAppliesToUrl(cookie, parsedUrl) {
  if (!cookie || !parsedUrl) return false;
  if (cookie.secure && parsedUrl.protocol !== "https:") return false;
  const host = parsedUrl.hostname.toLowerCase();
  const domain = (cookie.domain || "").toLowerCase().replace(/^\./, "");
  if (!domain) return false;
  const domainOk = cookie.hostOnly
    ? host === domain
    : host === domain || host.endsWith("." + domain);
  if (!domainOk) return false;
  const cPath = cookie.path || "/";
  const uPath = parsedUrl.pathname || "/";
  return uPath === cPath || (cPath.endsWith("/") ? uPath.startsWith(cPath) : uPath.startsWith(cPath + "/"));
}

async function collectCookies(targetUrl, pageUrl, storeId) {
  const urls = [];
  if (parseHttpUrl(targetUrl)) urls.push(stripHash(targetUrl));
  if (pageUrl && parseHttpUrl(pageUrl)) {
    const cleanPage = stripHash(pageUrl);
    if (!urls.includes(cleanPage)) urls.push(cleanPage);
  }
  if (urls.length === 0) return { cookies: null, cookieEntries: [] };

  const dedup = new Map();
  for (const u of urls) {
    const list = await getCookiesSingleUrl(u, storeId, pageUrl || targetUrl);
    for (const c of list) {
      if (!c || !c.name) continue;
      const key = `${c.domain || ""}|${c.path || "/"}|${c.name}`;
      if (!dedup.has(key)) {
        dedup.set(key, {
          domain: c.domain || "",
          path: c.path || "/",
          secure: Boolean(c.secure),
          httpOnly: Boolean(c.httpOnly),
          expirationDate: typeof c.expirationDate === "number" ? c.expirationDate : null,
          name: c.name,
          value: c.value ?? "",
        });
      }
    }
  }

  const cookieEntries = Array.from(dedup.values());
  const parsedTarget = parseHttpUrl(targetUrl);
  const headerPairs = [];
  for (const c of cookieEntries) {
    if (cookieAppliesToUrl(c, parsedTarget)) {
      headerPairs.push(`${c.name}=${c.value}`);
    }
  }
  return {
    cookies: headerPairs.length > 0 ? headerPairs.join("; ") : null,
    cookieEntries,
  };
}

function fitNativePayload(payload, targetUrl) {
  let encodedLen = utf8ByteLength(JSON.stringify(payload));
  if (encodedLen <= MAX_NATIVE_BYTES) return payload;

  const trimmed = { ...payload };
  if (trimmed.playlistBody) {
    delete trimmed.playlistBody;
    encodedLen = utf8ByteLength(JSON.stringify(trimmed));
    if (encodedLen <= MAX_NATIVE_BYTES) return trimmed;
  }

  const parsedTarget = parseHttpUrl(targetUrl);
  if (Array.isArray(trimmed.cookieEntries) && parsedTarget) {
    trimmed.cookieEntries = trimmed.cookieEntries.filter((c) => cookieAppliesToUrl(c, parsedTarget));
    encodedLen = utf8ByteLength(JSON.stringify(trimmed));
    if (encodedLen <= MAX_NATIVE_BYTES) return trimmed;
  }

  trimmed.cookieEntries = [];
  return trimmed;
}

async function handoff({
  url,
  filename,
  referrer,
  pageUrl,
  sourceUrl,
  userAgent,
  headers,
  isMedia,
  tabId,
  storeId,
  playlistBody,
  mediaAudioUrl,
}) {
  const settings = await loadSettings();
  if (!settings.enabled) return { accepted: false, reason: "NextDM capture is disabled" };
  if (!parseHttpUrl(url)) return { accepted: false, reason: "Unsupported or invalid URL" };

  let resolvedTab = null;
  if (typeof tabId === "number" && tabId >= 0) {
    resolvedTab = await lookupTabInfo(tabId);
  } else if (!pageUrl && !referrer) {
    resolvedTab = await activeTab();
  }

  const resolvedPageUrl = pageUrl || referrer || (resolvedTab && resolvedTab.url) || null;
  const resolvedReferrer = referrer || resolvedPageUrl || null;
  const resolvedStoreId = storeId || (resolvedTab && resolvedTab.cookieStoreId) || undefined;
  const resolvedTabId =
    typeof tabId === "number" && tabId >= 0
      ? tabId
      : resolvedTab && typeof resolvedTab.id === "number"
        ? resolvedTab.id
        : -1;

  const cookieBundle = await collectCookies(url, resolvedPageUrl, resolvedStoreId);
  const cleanHeaders = sanitizeHeadersObject(headers);
  const body = playlistBody || (resolvedTabId >= 0 ? getPlaylistBody(resolvedTabId, url) : null);
  const isMediaDownload = Boolean(isMedia) || isMediaSite(url) || Boolean(mediaAudioUrl) || Boolean(body);

  const payload = {
    type: "addDownload",
    url,
    filename: filename || null,
    referrer: resolvedReferrer,
    pageUrl: resolvedPageUrl,
    sourceUrl: sourceUrl || url,
    cookies: cookieBundle.cookies,
    cookieEntries: cookieBundle.cookieEntries,
    userAgent: userAgent || (typeof navigator !== "undefined" ? navigator.userAgent : null),
    headers: cleanHeaders,
    isMedia: isMediaDownload,
  };
  if (body) payload.playlistBody = body;
  if (mediaAudioUrl) payload.mediaAudioUrl = mediaAudioUrl;

  await nativeMessage(fitNativePayload(payload, url));
  return { accepted: true };
}

function buildGrabFilename(title, url) {
  const safeTitle = sanitizeFilenameBase(title);
  if (!safeTitle) return null;
  if (isMediaSite(url) || getManifestKind(url, "") !== null) return null;
  const parsed = parseHttpUrl(url);
  if (!parsed) return null;
  const ext = getPathExtension(parsed.pathname);
  if (!PROGRESSIVE_VIDEO_EXTS.has(ext) && !PROGRESSIVE_AUDIO_EXTS.has(ext)) return null;
  if (safeTitle.toLowerCase().endsWith("." + ext)) return safeTitle;
  return `${safeTitle}.${ext}`;
}

function pauseDownload(id) {
  return new Promise((resolve) => {
    chrome.downloads.pause(id, () => {
      void chrome.runtime.lastError;
      resolve();
    });
  });
}

function isHtmlPageDownload(item, filename) {
  const mime = (item.mime || "").toLowerCase().split(";")[0].trim();
  if (mime !== "text/html" && mime !== "application/xhtml+xml") return false;
  if (!filename) return true;
  const ext = getPathExtension(filename);
  return !ext || HTML_EXTS.has(ext);
}

function handleHeadersReceived(details, canFilter) {
  if (!details || !details.url || details.tabId === undefined || details.tabId < 0) return;
  if (details.method && details.method.toUpperCase() !== "GET") return;
  if (details.statusCode < 200 || details.statusCode >= 300) return;
  if (!parseHttpUrl(details.url)) return;

  const reqMeta = pendingHeaders.get(details.requestId) || null;
  pendingHeaders.delete(details.requestId);

  const responseHeaders = details.responseHeaders || [];
  const rawContentType = headerValue(responseHeaders, "content-type") || "";
  const contentType = rawContentType.toLowerCase().split(";")[0].trim();
  const contentDisposition = headerValue(responseHeaders, "content-disposition") || "";
  const sizeInfo = parseTotalSizeFromHeaders(responseHeaders);
  const url = details.url;
  const tabId = details.tabId;

  // Firefox-only one-shot signed HLS playlist body capture via filterResponseData.
  if (canFilter && looksLikePlaylist(url, contentType)) {
    const declaredLength = headerValue(responseHeaders, "content-length");
    const declaredNum = declaredLength ? parseInt(declaredLength, 10) : 0;
    if (!Number.isFinite(declaredNum) || declaredNum <= MAX_PLAYLIST_BYTES) {
      try {
        const filter = browser.webRequest.filterResponseData(details.requestId);
        const chunks = [];
        let totalBytes = 0;
        let collecting = true;
        let prefixChecked = false;
        let prefixText = "";
        const decoder = new TextDecoder("utf-8");

        filter.ondata = (event) => {
          filter.write(event.data);
          if (!collecting || !event.data || event.data.byteLength === 0) return;
          totalBytes += event.data.byteLength;
          if (totalBytes > MAX_PLAYLIST_BYTES) {
            collecting = false;
            chunks.length = 0;
            prefixText = "";
            return;
          }
          const copy = new Uint8Array(event.data.slice(0));
          chunks.push(copy);
          if (!prefixChecked) {
            prefixText += decoder.decode(copy, { stream: true });
            const head = prefixText.replace(/^\uFEFF?\s+/, "");
            if (head.length >= 7) {
              if (!head.startsWith("#EXTM3U")) {
                collecting = false;
                chunks.length = 0;
                prefixText = "";
                return;
              }
              prefixChecked = true;
              prefixText = "";
            }
          }
        };

        filter.onstop = () => {
          try {
            if (collecting && chunks.length > 0) {
              const merged = new Uint8Array(totalBytes);
              let offset = 0;
              for (const chunk of chunks) {
                merged.set(chunk, offset);
                offset += chunk.byteLength;
              }
              const text = new TextDecoder("utf-8").decode(merged);
              if (EXTM3U_RE.test(text)) {
                void hydratePromise.then(() => {
                  recordPlaylistBodyAndItem(tabId, url, text, reqMeta && reqMeta.referer);
                });
              }
            }
          } catch (_) {
            /* ignore decode errors */
          } finally {
            chunks.length = 0;
            filter.close();
          }
        };

        filter.onerror = () => {
          chunks.length = 0;
        };
      } catch (_) {
        /* graceful degrade if filterResponseData throws for a given request */
      }
    }
  }

  void hydratePromise.then(async () => {
    const tab = await lookupTabInfo(tabId);
    const pageUrl = (tab && tab.url) || (reqMeta && reqMeta.referer) || null;
    const tabTitle = (tab && tab.title) || null;

    // 1. Split-track CDN rules (run before .m4s / chunk filtering)
    const biliMatch = matchBilibiliSplitTrack(url);
    if (biliMatch) {
      recordSplitTrack(tabId, biliMatch, sizeInfo, reqMeta, pageUrl, tabTitle);
      return;
    }

    const metaMatch = matchMetaSplitTrack(url);
    if (metaMatch) {
      recordSplitTrack(tabId, metaMatch, sizeInfo, reqMeta, pageUrl, tabTitle);
      return;
    }

    // 2. Skip non-media responses and raw segment chunks
    const parsed = parseHttpUrl(url);
    if (!parsed) return;
    if (
      hostMatches(parsed.hostname, "googlevideo.com") ||
      parsed.pathname.toLowerCase().includes("/videoplayback")
    ) {
      return;
    }

    const manifestKind = getManifestKind(url, contentType);
    if (manifestKind) {
      const canonical = stripHash(url);
      const cachedBody = getPlaylistBody(tabId, canonical);
      const isMaster = manifestKind === "hls" && cachedBody ? MASTER_HLS_RE.test(cachedBody) : false;
      const labelMap = {
        hls: isMaster ? "HLS · Master" : "HLS",
        dash: "DASH",
        f4m: "F4M",
        ism: "ISM",
      };
      upsertTabMediaItem(tabId, {
        id: canonical,
        assetKey: null,
        kind: manifestKind,
        platform: getPlatformLabel(pageUrl || canonical),
        title: tabTitle || filenameFromUrl(canonical) || labelMap[manifestKind],
        url: canonical,
        mediaAudioUrl: null,
        size: sizeInfo.size,
        isMaster,
        hasPlaylistBody: Boolean(cachedBody),
        formatLabel: labelMap[manifestKind],
        pageUrl,
        referrer: (reqMeta && reqMeta.referer) || pageUrl,
        userAgent: (reqMeta && reqMeta.userAgent) || null,
        headers: (reqMeta && reqMeta.headers) || {},
        updatedAt: Date.now(),
      });
      return;
    }

    const ext = getPathExtension(parsed.pathname);
    if (IGNORED_SEGMENT_EXTS.has(ext) || contentType === "video/mp2t" || contentType === "text/vtt") {
      return;
    }
    if (
      contentType.startsWith("image/") ||
      contentType.startsWith("text/") ||
      contentType.startsWith("font/") ||
      contentType === "application/json" ||
      contentType === "application/javascript" ||
      contentType === "application/x-javascript"
    ) {
      return;
    }

    const isVideoMime = contentType.startsWith("video/");
    const isAudioMime = contentType.startsWith("audio/");
    const isVideoExt = PROGRESSIVE_VIDEO_EXTS.has(ext);
    const isAudioExt = PROGRESSIVE_AUDIO_EXTS.has(ext);
    if (!isVideoMime && !isAudioMime && !isVideoExt && !isAudioExt) return;

    // Ignore tiny progressive chunks (< 100 KB) to filter init segments / previews / UI SFX
    if (sizeInfo.size !== null && sizeInfo.size < TINY_CHUNK_BYTES) {
      if (!isVideoExt && !isAudioExt) return;
      if (sizeInfo.isPartial || parsed.searchParams.has("range") || parsed.searchParams.has("bytestart")) {
        return;
      }
      if (sizeInfo.size < 32 * 1024) return;
    }

    const isAudio = isAudioMime || (!isVideoMime && isAudioExt);
    const canonical = stripHash(url);
    const dispName = filenameFromDisposition(contentDisposition);
    const urlName = filenameFromUrl(canonical);
    const labelExt = (ext && (isVideoExt || isAudioExt) ? ext : isAudio ? "audio" : "video").toUpperCase();

    upsertTabMediaItem(tabId, {
      id: canonical,
      assetKey: null,
      kind: isAudio ? "audio" : "video",
      platform: getPlatformLabel(pageUrl || canonical),
      title: dispName || urlName || tabTitle || labelExt,
      url: canonical,
      mediaAudioUrl: null,
      size: sizeInfo.size,
      isMaster: false,
      hasPlaylistBody: false,
      formatLabel: labelExt,
      pageUrl,
      referrer: (reqMeta && reqMeta.referer) || pageUrl,
      userAgent: (reqMeta && reqMeta.userAgent) || null,
      headers: (reqMeta && reqMeta.headers) || {},
      updatedAt: Date.now(),
    });
  });
}

function registerWebRequestListeners() {
  if (!chrome.webRequest) return;

  if (chrome.webRequest.onSendHeaders) {
    const onSend = (details) => {
      if (!details || !details.requestId || details.tabId === undefined || details.tabId < 0) return;
      if (details.method && details.method.toUpperCase() !== "GET") return;
      if (!parseHttpUrl(details.url)) return;

      prunePendingHeaders();
      const rawHeaders = details.requestHeaders || [];
      const referer = headerValue(rawHeaders, "referer");
      const origin = headerValue(rawHeaders, "origin");
      const userAgent = headerValue(rawHeaders, "user-agent");
      const clean = {};
      for (const h of rawHeaders) {
        if (!h || typeof h.name !== "string" || typeof h.value !== "string" || !h.value) continue;
        if (shouldStripHeader(h.name.toLowerCase())) continue;
        clean[h.name] = h.value;
      }
      if (origin && !clean.Origin && !clean.origin) clean.Origin = origin;

      pendingHeaders.set(details.requestId, {
        referer,
        origin,
        userAgent,
        headers: clean,
        tabId: details.tabId,
        ts: Date.now(),
      });
    };

    try {
      chrome.webRequest.onSendHeaders.addListener(
        onSend,
        { urls: ["<all_urls>"] },
        ["requestHeaders", "extraHeaders"],
      );
    } catch (_) {
      try {
        chrome.webRequest.onSendHeaders.addListener(
          onSend,
          { urls: ["<all_urls>"] },
          ["requestHeaders"],
        );
      } catch (__) {
        /* ignore */
      }
    }
  }

  const canFilterResponseData =
    typeof browser !== "undefined" &&
    browser.webRequest &&
    typeof browser.webRequest.filterResponseData === "function" &&
    browser.webRequest.onHeadersReceived;

  if (canFilterResponseData) {
    try {
      browser.webRequest.onHeadersReceived.addListener(
        (details) => {
          handleHeadersReceived(details, true);
          return {};
        },
        { urls: ["<all_urls>"] },
        ["blocking", "responseHeaders"],
      );
      return;
    } catch (_) {
      /* fall through to non-blocking listener */
    }
  }

  if (chrome.webRequest.onHeadersReceived) {
    try {
      chrome.webRequest.onHeadersReceived.addListener(
        (details) => handleHeadersReceived(details, false),
        { urls: ["<all_urls>"] },
        ["responseHeaders"],
      );
    } catch (_) {
      /* ignore */
    }
  }
}

// Register all listeners synchronously at top level for MV3 service worker safety.
if (chrome.permissions && chrome.permissions.onAdded) {
  chrome.permissions.onAdded.addListener(() => void refreshPermissionBadge());
}
if (chrome.permissions && chrome.permissions.onRemoved) {
  chrome.permissions.onRemoved.addListener(() => void refreshPermissionBadge());
}

if (chrome.alarms && chrome.alarms.onAlarm) {
  chrome.alarms.onAlarm.addListener((alarm) => {
    if (alarm && alarm.name === SYNC_ALARM_NAME) {
      syncHostSettings();
    }
  });
}

if (chrome.tabs && chrome.tabs.onRemoved) {
  chrome.tabs.onRemoved.addListener((tabId) => {
    void hydratePromise.then(() => clearTabState(tabId, null));
  });
}

if (chrome.tabs && chrome.tabs.onUpdated) {
  chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
    if (!changeInfo || typeof changeInfo.url !== "string") return;
    const nextUrl = stripHash(changeInfo.url);
    if (!nextUrl) return;
    void hydratePromise.then(() => {
      const existing = tabMediaMap.get(tabId);
      const prevUrl = existing ? stripHash(existing.pageUrl) : "";
      if (!existing) {
        tabMediaMap.set(tabId, { pageUrl: nextUrl, items: [] });
        schedulePersistTabMedia();
      } else if (!prevUrl) {
        existing.pageUrl = nextUrl;
        schedulePersistTabMedia();
      } else if (nextUrl !== prevUrl) {
        clearTabState(tabId, nextUrl);
      }
    });
  });
}

registerWebRequestListeners();
ensureSyncAlarm();
void refreshPermissionBadge();
syncHostSettings();

chrome.runtime.onInstalled.addListener(() => {
  ensureSyncAlarm();
  void refreshPermissionBadge();
  syncHostSettings();
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: "nextdm-download",
      title: "Download with NextDM",
      contexts: ["link", "video", "audio", "image"],
    });
  });
});

if (chrome.runtime.onStartup) {
  chrome.runtime.onStartup.addListener(() => {
    ensureSyncAlarm();
    void refreshPermissionBadge();
    syncHostSettings();
  });
}

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== "nextdm-download") return;
  const url = info.linkUrl || info.srcUrl || (tab && tab.url);
  if (!url) return;
  const isMedia = info.mediaType === "video" || info.mediaType === "audio" || isMediaSite(url);
  try {
    const result = await handoff({
      url,
      filename: null,
      referrer: info.pageUrl || (tab && tab.url),
      pageUrl: (tab && tab.url) || info.pageUrl,
      sourceUrl: url,
      isMedia,
      tabId: tab && typeof tab.id === "number" ? tab.id : -1,
      storeId: tab && tab.cookieStoreId,
    });
    if (result.accepted) flashBadge("✓", tab && tab.id);
  } catch (error) {
    console.warn("NextDM handoff failed:", error);
    flashBadge("!", tab && tab.id);
  }
});

chrome.downloads.onCreated.addListener(async (item) => {
  if (!item || !item.url) return;
  const url = item.finalUrl || item.url;
  if (!/^https?:/i.test(url)) return;
  if (item.byExtensionId === OWN_EXTENSION_ID) return;

  if (reopening.has(item.url) || (item.finalUrl && reopening.has(item.finalUrl))) {
    reopening.delete(item.url);
    if (item.finalUrl) reopening.delete(item.finalUrl);
    return;
  }

  const rawName = item.filename ? item.filename.split(/[\\/]/).pop() : null;
  const filename = rawName && !/^\s*$/.test(rawName) ? rawName : null;
  if (isHtmlPageDownload(item, filename)) return;

  const settings = await loadSettings();
  if (!settings.enabled) return;

  await pauseDownload(item.id);

  const itemTab =
    typeof item.tabId === "number" && item.tabId >= 0 ? await lookupTabInfo(item.tabId) : null;
  const fallbackTab = itemTab || (await activeTab());
  const tabUrl = fallbackTab && fallbackTab.url ? fallbackTab.url : null;
  const pageUrl = item.referrer || tabUrl || null;

  try {
    const result = await handoff({
      url,
      filename,
      referrer: pageUrl,
      pageUrl: tabUrl || pageUrl,
      sourceUrl: item.url,
      tabId: itemTab && typeof itemTab.id === "number" ? itemTab.id : -1,
      storeId: fallbackTab && fallbackTab.cookieStoreId,
    });
    if (!result.accepted) {
      chrome.downloads.resume(item.id, () => void chrome.runtime.lastError);
      return;
    }
    chrome.downloads.cancel(item.id, () => {
      chrome.downloads.erase({ id: item.id }, () => void chrome.runtime.lastError);
    });
    flashBadge("✓", itemTab && itemTab.id);
  } catch (error) {
    console.warn("NextDM handoff failed, resuming in the browser:", error);
    flashBadge("!", itemTab && itemTab.id);
    chrome.downloads.resume(item.id, () => {
      if (!chrome.runtime.lastError) return;
      chrome.downloads.search({ id: item.id }, (items) => {
        const existing = items && items[0];
        if (existing && existing.state === "complete") return;
        reopening.add(item.url);
        reopening.add(url);
        chrome.downloads.download(
          { url, ...(filename ? { filename } : {}), conflictAction: "uniquify" },
          () => void chrome.runtime.lastError,
        );
      });
    });
  }
});

chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  if (!message) return undefined;

  if (message.type === "nextdm_hls_body") {
    const tabId = sender && sender.tab && typeof sender.tab.id === "number" ? sender.tab.id : -1;
    if (tabId >= 0 && typeof message.url === "string" && typeof message.body === "string") {
      const senderPageUrl =
        (sender.tab && sender.tab.url) || (typeof sender.url === "string" ? sender.url : null);
      void hydratePromise.then(() => {
        recordPlaylistBodyAndItem(tabId, message.url, message.body, senderPageUrl);
        sendResponse({ ok: true });
      });
      return true;
    }
    sendResponse({ ok: false });
    return false;
  }

  if (message.type === "getStatus") {
    Promise.all([
      nativeMessage({ type: "getVersion" }).catch((error) => ({ __error: error.message })),
      hasHostAccess(),
    ]).then(([res, hasHostPermissions]) => {
      if (res && !res.__error) {
        sendResponse({ ok: true, version: res.version, hasHostPermissions });
      } else {
        sendResponse({
          ok: false,
          error: (res && res.__error) || "NextDM is not running",
          hasHostPermissions,
        });
      }
    });
    return true;
  }

  if (message.type === "getTabMedia") {
    void hydratePromise.then(async () => {
      let tab = null;
      if (typeof message.tabId === "number" && message.tabId >= 0) {
        tab = await lookupTabInfo(message.tabId);
      } else {
        tab = await activeTab();
      }
      const tabId = tab && typeof tab.id === "number" ? tab.id : -1;
      const tabUrl = (typeof message.url === "string" && message.url) || (tab && tab.url) || "";
      const entry = tabId >= 0 ? tabMediaMap.get(tabId) : null;
      const items = entry && Array.isArray(entry.items) ? [...entry.items] : [];
      sortMediaItems(items);

      sendResponse({
        ok: true,
        tabId,
        tabUrl,
        tabTitle: (tab && tab.title) || "",
        pageIsMediaPlatform: isMediaPlatformPageUrl(tabUrl),
        platformLabel: getPlatformLabel(tabUrl),
        items: items.map((item) => ({
          id: item.id,
          kind: item.kind,
          platform: item.platform,
          title: item.title,
          url: item.url,
          formatLabel: item.formatLabel,
          size: item.size,
          isMaster: Boolean(item.isMaster),
          hasAudio: Boolean(item.mediaAudioUrl),
          hasPlaylistBody: Boolean(
            item.hasPlaylistBody || (tabId >= 0 && getPlaylistBody(tabId, item.url)),
          ),
        })),
      });
    });
    return true;
  }

  if (message.type === "downloadPage") {
    const url = message.url;
    if (!parseHttpUrl(url)) {
      sendResponse({ ok: false, error: "Unsupported or invalid page URL" });
      return false;
    }
    handoff({
      url,
      filename: null,
      referrer: url,
      pageUrl: url,
      sourceUrl: url,
      isMedia: true,
      tabId: typeof message.tabId === "number" ? message.tabId : -1,
    })
      .then((res) => {
        if (!res.accepted) {
          sendResponse({ ok: false, error: res.reason });
          return;
        }
        flashBadge("✓", message.tabId);
        sendResponse({ ok: true });
      })
      .catch((error) => {
        flashBadge("!", message.tabId);
        sendResponse({ ok: false, error: error.message });
      });
    return true;
  }

  if (message.type === "downloadCapturedMedia") {
    void hydratePromise.then(async () => {
      const tabId = typeof message.tabId === "number" ? message.tabId : -1;
      const entry = tabId >= 0 ? tabMediaMap.get(tabId) : null;
      const item = entry ? entry.items.find((i) => i.id === message.id) : null;
      if (!item) {
        sendResponse({ ok: false, error: "Stream is no longer available" });
        return;
      }
      const tab = tabId >= 0 ? await lookupTabInfo(tabId) : null;
      const playlistBody = tabId >= 0 ? getPlaylistBody(tabId, item.url) : null;
      const filename = buildGrabFilename(item.title, item.url);
      try {
        const res = await handoff({
          url: item.url,
          filename,
          referrer: item.referrer || item.pageUrl || (tab && tab.url),
          pageUrl: item.pageUrl || (tab && tab.url) || item.referrer,
          sourceUrl: item.url,
          userAgent: item.userAgent,
          headers: item.headers,
          isMedia: true,
          tabId,
          storeId: tab && tab.cookieStoreId,
          playlistBody,
          mediaAudioUrl: item.mediaAudioUrl || null,
        });
        if (!res.accepted) {
          sendResponse({ ok: false, error: res.reason });
          return;
        }
        flashBadge("✓", tabId);
        sendResponse({ ok: true });
      } catch (error) {
        flashBadge("!", tabId);
        sendResponse({ ok: false, error: error.message });
      }
    });
    return true;
  }

  if (message.type === "openApp") {
    nativeMessage({ type: "showWindow" })
      .then(() => sendResponse({ ok: true }))
      .catch((error) => sendResponse({ ok: false, error: error.message }));
    return true;
  }

  if (message.type === "refreshPermissions") {
    refreshPermissionBadge()
      .then((hasHostPermissions) => sendResponse({ ok: true, hasHostPermissions }))
      .catch(() => sendResponse({ ok: false, hasHostPermissions: true }));
    return true;
  }

  if (message.type === "setEnabled") {
    chrome.storage.local.set({ enabled: Boolean(message.enabled) }, () =>
      sendResponse({ ok: true }),
    );
    return true;
  }

  if (message.type === "handoff") {
    handoff(message)
      .then((res) => {
        if (!res.accepted) {
          sendResponse({ ok: false, error: res.reason });
          return;
        }
        sendResponse({ ok: true });
      })
      .catch((error) => sendResponse({ ok: false, error: error.message }));
    return true;
  }

  if (message.type === "nextdm_grab_media") {
    void hydratePromise.then(async () => {
      const tabId = sender && sender.tab && typeof sender.tab.id === "number" ? sender.tab.id : -1;
      const tabUrl = (sender && sender.tab && sender.tab.url) || null;
      const storeId = sender && sender.tab && sender.tab.cookieStoreId;
      let finalUrl = typeof message.url === "string" ? message.url : "";
      let capturedItem = null;

      // Prefer parent tab URL when inside a Bilibili player iframe on a Bilibili page.
      const parsedTarget = parseHttpUrl(finalUrl);
      const parsedTab = parseHttpUrl(tabUrl);
      if (
        parsedTarget &&
        hostMatches(parsedTarget.hostname, "player.bilibili.com") &&
        parsedTab &&
        (hostMatches(parsedTab.hostname, "bilibili.com") ||
          hostMatches(parsedTab.hostname, "b23.tv") ||
          hostMatches(parsedTab.hostname, "bilibili.tv"))
      ) {
        finalUrl = tabUrl;
      }

      if (
        !message.isTopFrame &&
        finalUrl === message.pageUrl &&
        !isMediaSite(finalUrl) &&
        tabUrl &&
        isMediaSite(tabUrl)
      ) {
        finalUrl = tabUrl;
      }

      if (
        (finalUrl === message.pageUrl || finalUrl === tabUrl) &&
        !isMediaSite(finalUrl) &&
        tabId >= 0
      ) {
        const entry = tabMediaMap.get(tabId);
        if (entry && entry.items.length > 0) {
          sortMediaItems(entry.items);
          capturedItem = entry.items[0];
          finalUrl = capturedItem.url;
        }
      }

      if (!parseHttpUrl(finalUrl)) {
        sendResponse({ ok: false, error: "Invalid or unsupported media URL" });
        return;
      }

      const referrer =
        (capturedItem && capturedItem.referrer) ||
        tabUrl ||
        message.pageUrl ||
        message.frameReferrer ||
        null;
      const pageUrl = tabUrl || message.pageUrl || referrer;
      const playlistBody = tabId >= 0 ? getPlaylistBody(tabId, finalUrl) : null;
      const filename = buildGrabFilename(message.title, finalUrl);

      try {
        const res = await handoff({
          url: finalUrl,
          filename,
          referrer,
          pageUrl,
          sourceUrl: finalUrl,
          userAgent: capturedItem && capturedItem.userAgent,
          headers: capturedItem && capturedItem.headers,
          isMedia: true,
          tabId,
          storeId,
          playlistBody,
          mediaAudioUrl: capturedItem && capturedItem.mediaAudioUrl,
        });
        if (!res.accepted) {
          sendResponse({ ok: false, error: res.reason });
          return;
        }
        flashBadge("✓", tabId);
        sendResponse({ ok: true });
      } catch (error) {
        flashBadge("!", tabId);
        sendResponse({ ok: false, error: error.message });
      }
    });
    return true;
  }

  return undefined;
});
