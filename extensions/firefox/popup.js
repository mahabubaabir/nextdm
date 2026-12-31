const enabled = document.getElementById("enabled");
const status = document.getElementById("status");
const openApp = document.getElementById("open-app");
const permBanner = document.getElementById("perm-banner");
const grantAccess = document.getElementById("grant-access");
const refreshMediaBtn = document.getElementById("refresh-media");
const downloadPageBtn = document.getElementById("download-page-btn");
const pageDownloadPlatform = document.getElementById("page-download-platform");
const mediaList = document.getElementById("media-list");
const mediaEmpty = document.getElementById("media-empty");
const mediaError = document.getElementById("media-error");

let currentTabId = -1;
let currentTabUrl = "";

chrome.storage.local.get({ enabled: true }, (value) => {
  enabled.checked = Boolean(value.enabled);
});

enabled.addEventListener("change", () => {
  chrome.storage.local.set({ enabled: enabled.checked });
  chrome.runtime.sendMessage({ type: "setEnabled", enabled: enabled.checked });
});

function setPermBannerVisible(visible) {
  if (!permBanner) return;
  permBanner.classList.toggle("hidden", !visible);
}

function showMediaError(message) {
  if (!mediaError) return;
  if (!message) {
    mediaError.textContent = "";
    mediaError.classList.add("hidden");
    return;
  }
  mediaError.textContent = message;
  mediaError.classList.remove("hidden");
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB"];
  let value = bytes / 1024;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  return `${value >= 100 ? value.toFixed(0) : value.toFixed(1)} ${units[idx]}`;
}

function getHostname(rawUrl) {
  try {
    return new URL(rawUrl).hostname;
  } catch (_) {
    return "";
  }
}

function formatPillLabel(item) {
  if (item.kind === "hls" && item.isMaster) return "HLS ★";
  if (item.kind === "split-track" && item.hasAudio) return "VIDEO+AUDIO";
  if (item.formatLabel) return item.formatLabel;
  return (item.kind || "MEDIA").toUpperCase();
}

function formatItemMeta(item) {
  const parts = [];
  if (item.platform) parts.push(item.platform);
  if (item.kind === "hls" && item.isMaster) parts.push("Master playlist");
  else if (item.kind === "hls" && item.hasPlaylistBody) parts.push("Signed playlist captured");
  else if (item.kind === "split-track" && item.hasAudio) parts.push("Paired streams");
  else if (item.kind === "dash") parts.push("DASH manifest");
  else if (item.kind === "f4m") parts.push("F4M manifest");
  else if (item.kind === "ism") parts.push("ISM manifest");
  if (item.size) parts.push(formatBytes(item.size));
  const host = getHostname(item.url);
  if (host) parts.push(host);
  return parts.join(" · ");
}

function renderMediaItem(item) {
  const row = document.createElement("div");
  row.className = "media-item";

  const info = document.createElement("div");
  info.className = "media-item-info";

  const top = document.createElement("div");
  top.className = "media-item-top";

  const pill = document.createElement("span");
  pill.className = "format-pill";
  if (item.kind === "hls" && item.isMaster) pill.classList.add("master");
  if (item.kind === "split-track" && item.hasAudio) pill.classList.add("paired");
  pill.textContent = formatPillLabel(item);

  const title = document.createElement("span");
  title.className = "media-item-title";
  const displayTitle = item.title || item.formatLabel || item.url || "Media";
  title.textContent = displayTitle;
  title.title = displayTitle;

  top.appendChild(pill);
  top.appendChild(title);

  const meta = document.createElement("div");
  meta.className = "media-item-meta";
  const metaText = formatItemMeta(item);
  meta.textContent = metaText;
  meta.title = item.url || metaText;

  info.appendChild(top);
  info.appendChild(meta);

  const dlBtn = document.createElement("button");
  dlBtn.type = "button";
  dlBtn.className = "media-dl-btn";
  dlBtn.textContent = "Download";
  dlBtn.addEventListener("click", () => {
    showMediaError("");
    dlBtn.disabled = true;
    dlBtn.textContent = "Sending…";
    dlBtn.classList.remove("sent", "failed");

    chrome.runtime.sendMessage(
      {
        type: "downloadCapturedMedia",
        tabId: currentTabId,
        id: item.id,
      },
      (response) => {
        if (chrome.runtime.lastError || !response || !response.ok) {
          dlBtn.disabled = false;
          dlBtn.textContent = "Retry";
          dlBtn.classList.add("failed");
          showMediaError(
            (response && response.error) ||
              (chrome.runtime.lastError && chrome.runtime.lastError.message) ||
              "Could not hand stream to NextDM",
          );
          return;
        }
        dlBtn.textContent = "Sent ✓";
        dlBtn.classList.add("sent");
        setTimeout(() => {
          dlBtn.disabled = false;
          dlBtn.textContent = "Download";
          dlBtn.classList.remove("sent");
        }, 2000);
      },
    );
  });

  row.appendChild(info);
  row.appendChild(dlBtn);
  return row;
}

function clearElement(el) {
  while (el.firstChild) el.removeChild(el.firstChild);
}

function refreshMedia() {
  chrome.tabs.query({ active: true, lastFocusedWindow: true }, (tabs) => {
    const tab = !chrome.runtime.lastError && tabs && tabs[0] ? tabs[0] : null;
    if (!tab || typeof tab.id !== "number") {
      downloadPageBtn.classList.add("hidden");
      clearElement(mediaList);
      mediaEmpty.classList.remove("hidden");
      return;
    }

    currentTabId = tab.id;
    currentTabUrl = tab.url || "";

    chrome.runtime.sendMessage(
      { type: "getTabMedia", tabId: currentTabId, url: currentTabUrl },
      (response) => {
        if (chrome.runtime.lastError || !response || !response.ok) {
          downloadPageBtn.classList.add("hidden");
          clearElement(mediaList);
          mediaEmpty.classList.remove("hidden");
          return;
        }

        if (response.pageIsMediaPlatform) {
          downloadPageBtn.classList.remove("hidden");
          pageDownloadPlatform.textContent = response.platformLabel
            ? `${response.platformLabel} · Best quality with audio`
            : "Best quality with audio";
        } else {
          downloadPageBtn.classList.add("hidden");
        }

        clearElement(mediaList);
        const items = Array.isArray(response.items) ? response.items : [];
        for (const item of items) {
          mediaList.appendChild(renderMediaItem(item));
        }

        if (items.length === 0 && !response.pageIsMediaPlatform) {
          mediaEmpty.classList.remove("hidden");
        } else {
          mediaEmpty.classList.add("hidden");
        }
      },
    );
  });
}

function refreshStatus() {
  chrome.runtime.sendMessage({ type: "getStatus" }, (response) => {
    if (chrome.runtime.lastError || !response) {
      status.textContent = "NextDM is not running";
      status.className = "bad";
      return;
    }
    if (response.ok) {
      status.textContent = `Connected · NextDM ${response.version ?? ""}`.trim();
      status.className = "ok";
    } else {
      status.textContent = response.error || "NextDM is not running";
      status.className = "bad";
    }
    if (typeof response.hasHostPermissions === "boolean") {
      setPermBannerVisible(!response.hasHostPermissions);
    }
  });
}

if (chrome.permissions && chrome.permissions.contains) {
  chrome.permissions.contains({ origins: ["<all_urls>"] }, (granted) => {
    if (!chrome.runtime.lastError) {
      setPermBannerVisible(!granted);
    }
  });
}

if (downloadPageBtn) {
  downloadPageBtn.addEventListener("click", () => {
    if (!currentTabUrl) return;
    showMediaError("");
    downloadPageBtn.disabled = true;
    const titleEl = downloadPageBtn.querySelector(".page-download-title");
    if (titleEl) titleEl.textContent = "Sending to NextDM…";

    chrome.runtime.sendMessage(
      {
        type: "downloadPage",
        tabId: currentTabId,
        url: currentTabUrl,
      },
      (response) => {
        if (chrome.runtime.lastError || !response || !response.ok) {
          downloadPageBtn.disabled = false;
          if (titleEl) titleEl.textContent = "Download Video from Page";
          showMediaError(
            (response && response.error) ||
              (chrome.runtime.lastError && chrome.runtime.lastError.message) ||
              "Could not hand page to NextDM",
          );
          return;
        }
        if (titleEl) titleEl.textContent = "Sent to NextDM ✓";
        setTimeout(() => {
          downloadPageBtn.disabled = false;
          if (titleEl) titleEl.textContent = "Download Video from Page";
        }, 2000);
      },
    );
  });
}

if (refreshMediaBtn) {
  refreshMediaBtn.addEventListener("click", () => {
    showMediaError("");
    refreshMedia();
  });
}

if (chrome.storage && chrome.storage.onChanged) {
  chrome.storage.onChanged.addListener((changes, areaName) => {
    if (areaName === "session" && changes.nextdm_tab_media) {
      refreshMedia();
    }
  });
}

refreshStatus();
refreshMedia();

if (grantAccess) {
  grantAccess.addEventListener("click", () => {
    if (!chrome.permissions || !chrome.permissions.request) return;
    chrome.permissions.request({ origins: ["<all_urls>"] }, (granted) => {
      if (chrome.runtime.lastError) return;
      setPermBannerVisible(!granted);
      chrome.runtime.sendMessage({ type: "refreshPermissions" });
    });
  });
}

openApp.addEventListener("click", () => {
  openApp.disabled = true;
  chrome.runtime.sendMessage({ type: "openApp" }, (response) => {
    openApp.disabled = false;
    if (chrome.runtime.lastError || !response || !response.ok) {
      status.textContent =
        (response && response.error) || "Could not launch NextDM automatically";
      status.className = "bad";
      return;
    }
    setTimeout(refreshStatus, 400);
  });
});
