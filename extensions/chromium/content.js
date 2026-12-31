/**
 * NextDM In-Browser Floating Video & Media Grabber
 * Detects playing video / media elements (including Shadow DOM & Bilibili
 * <bwp-video> players and embedded iframes) and renders a floating download
 * button over the player.
 */

(function () {
  if (window.__nextdm_grabber_loaded__) return;
  window.__nextdm_grabber_loaded__ = true;

  const BADGE_CLASS = "nextdm-video-badge";
  const SVG_NS = "http://www.w3.org/2000/svg";
  const KNOWN_MEDIA_HOSTS = [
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

  const attachedVideos = new WeakSet();
  const observedRoots = new WeakSet();
  const allBadges = new Set();

  let currentBadgeStyle = "compact"; // "compact" / "icon" or "full"
  let resetTimers = new WeakMap();

  chrome.storage.local.get({ badgeStyle: "compact" }, (res) => {
    if (!chrome.runtime.lastError && res && res.badgeStyle) {
      currentBadgeStyle = res.badgeStyle;
    }
    updateAllBadges();
  });

  chrome.storage.onChanged.addListener((changes, areaName) => {
    if (areaName && areaName !== "local") return;
    if (changes.badgeStyle) {
      currentBadgeStyle = changes.badgeStyle.newValue || "compact";
      updateAllBadges();
    }
  });

  function hostMatches(hostname, domain) {
    if (!hostname || !domain) return false;
    const h = hostname.toLowerCase().replace(/\.+$/, "");
    const d = domain.toLowerCase().replace(/\.+$/, "");
    return h === d || h.endsWith("." + d);
  }

  function isCompactStyle() {
    return currentBadgeStyle === "icon" || currentBadgeStyle === "compact";
  }

  function updateBadgeStyle(badge) {
    if (isCompactStyle()) {
      badge.classList.add("nextdm-badge-icon-only");
      badge.classList.remove("nextdm-badge-full");
      badge.title = "Download Video with NextDM (Click to download, Right-click to switch style)";
    } else {
      badge.classList.add("nextdm-badge-full");
      badge.classList.remove("nextdm-badge-icon-only");
      badge.title = "Download with NextDM (Right-click to switch to icon-only)";
    }
  }

  function updateAllBadges() {
    for (const badge of allBadges) {
      if (!badge.isConnected) {
        allBadges.delete(badge);
        continue;
      }
      updateBadgeStyle(badge);
    }
  }

  function toggleBadgeStyle() {
    const nextStyle = isCompactStyle() ? "full" : "compact";
    currentBadgeStyle = nextStyle;
    updateAllBadges();
    try {
      chrome.storage.local.set({
        badgeStyle: nextStyle,
        badgeStyleUserOverride: true,
      });
    } catch (_) {
      /* ignore invalidated context */
    }
  }

  function createSvgIcon(viewBox, pathD, opts) {
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("viewBox", viewBox);
    if (opts && opts.width) svg.setAttribute("width", String(opts.width));
    if (opts && opts.height) svg.setAttribute("height", String(opts.height));
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", pathD);
    if (opts && opts.fill) path.setAttribute("fill", opts.fill);
    if (opts && opts.stroke) path.setAttribute("stroke", opts.stroke);
    if (opts && opts.strokeWidth) path.setAttribute("stroke-width", String(opts.strokeWidth));
    if (opts && opts.strokeLinecap) path.setAttribute("stroke-linecap", opts.strokeLinecap);
    svg.appendChild(path);
    return svg;
  }

  function setBadgeFeedback(badge, textSpan, text, stateClass, delayMs) {
    const prev = resetTimers.get(badge);
    if (prev) clearTimeout(prev);
    badge.classList.remove("nextdm-video-badge-active", "nextdm-video-badge-error");
    if (stateClass) badge.classList.add(stateClass);
    if (textSpan) textSpan.textContent = text;
    if (delayMs > 0) {
      const timer = setTimeout(() => {
        badge.classList.remove("nextdm-video-badge-active", "nextdm-video-badge-error");
        if (textSpan) textSpan.textContent = "Download Video";
        resetTimers.delete(badge);
      }, delayMs);
      resetTimers.set(badge, timer);
    }
  }

  function createBadge(targetVideo) {
    const badge = document.createElement("div");
    badge.className = BADGE_CLASS;
    updateBadgeStyle(badge);
    allBadges.add(badge);

    const iconWrap = document.createElement("div");
    iconWrap.className = "nextdm-badge-icon";
    iconWrap.appendChild(createSvgIcon("0 0 24 24", "M12 3v13m-4-4 4 4 4-4M4 20h16"));

    const textSpan = document.createElement("span");
    textSpan.className = "nextdm-badge-text";
    textSpan.textContent = "Download Video";

    const toggleBtn = document.createElement("button");
    toggleBtn.type = "button";
    toggleBtn.className = "nextdm-badge-toggle";
    toggleBtn.title = "Switch between Full panel and Icon-only mini grabber";
    toggleBtn.appendChild(
      createSvgIcon("0 0 16 16", "M4 6l4 4 4-4", {
        width: 10,
        height: 10,
        fill: "none",
        stroke: "currentColor",
        strokeWidth: 2,
        strokeLinecap: "round",
      }),
    );

    badge.appendChild(iconWrap);
    badge.appendChild(textSpan);
    badge.appendChild(toggleBtn);

    badge.addEventListener("contextmenu", (e) => {
      e.stopPropagation();
      e.preventDefault();
      toggleBadgeStyle();
    });

    toggleBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      e.preventDefault();
      toggleBadgeStyle();
    });

    // Make badge draggable so user can move it anywhere on the player
    let isDragging = false;
    let dragStartX = 0;
    let dragStartY = 0;
    let initialBadgeLeft = 0;
    let initialBadgeTop = 0;
    let hasMoved = false;

    badge.addEventListener("mousedown", (e) => {
      if (e.button !== 0 || e.target === toggleBtn || toggleBtn.contains(e.target)) return;
      isDragging = true;
      hasMoved = false;
      dragStartX = e.clientX;
      dragStartY = e.clientY;

      const rect = badge.getBoundingClientRect();
      const parentRect = (badge.offsetParent || document.body).getBoundingClientRect();
      initialBadgeLeft = rect.left - parentRect.left;
      initialBadgeTop = rect.top - parentRect.top;

      const onMouseMove = (moveEvent) => {
        if (!isDragging) return;
        const dx = moveEvent.clientX - dragStartX;
        const dy = moveEvent.clientY - dragStartY;
        if (Math.abs(dx) > 4 || Math.abs(dy) > 4) {
          hasMoved = true;
          badge.style.right = "auto";
          badge.style.left = `${Math.max(4, initialBadgeLeft + dx)}px`;
          badge.style.top = `${Math.max(4, initialBadgeTop + dy)}px`;
        }
      };

      const onMouseUp = () => {
        isDragging = false;
        window.removeEventListener("mousemove", onMouseMove);
        window.removeEventListener("mouseup", onMouseUp);
      };

      window.addEventListener("mousemove", onMouseMove);
      window.addEventListener("mouseup", onMouseUp);
    });

    badge.addEventListener("click", (e) => {
      if (hasMoved) {
        hasMoved = false;
        return;
      }
      e.stopPropagation();
      e.preventDefault();

      setBadgeFeedback(badge, textSpan, "Opening NextDM...", "nextdm-video-badge-active", 0);

      const pageUrl = window.location.href;
      const targetUrl = resolveVideoMediaTarget(targetVideo);
      let isTopFrame = true;
      try {
        isTopFrame = window === window.top;
      } catch (_) {
        isTopFrame = false;
      }

      try {
        chrome.runtime.sendMessage(
          {
            type: "nextdm_grab_media",
            url: targetUrl,
            pageUrl,
            frameReferrer: document.referrer || null,
            isTopFrame,
            title: document.title,
          },
          (response) => {
            if (chrome.runtime.lastError || !response || !response.ok) {
              const reason =
                (response && response.error) ||
                (chrome.runtime.lastError && chrome.runtime.lastError.message) ||
                "Failed — Retry";
              badge.title = reason;
              setBadgeFeedback(badge, textSpan, "Failed — Retry", "nextdm-video-badge-error", 3500);
              return;
            }
            updateBadgeStyle(badge);
            setBadgeFeedback(badge, textSpan, "Sent to NextDM ✓", "nextdm-video-badge-active", 2200);
          },
        );
      } catch (_) {
        setBadgeFeedback(badge, textSpan, "Failed — Retry", "nextdm-video-badge-error", 3500);
      }
    });

    return badge;
  }

  function closestAcrossShadows(el, selector) {
    let curr = el;
    while (curr) {
      if (curr.closest) {
        const hit = curr.closest(selector);
        if (hit) return hit;
      }
      const root = curr.getRootNode ? curr.getRootNode() : null;
      curr = root && root.host ? root.host : null;
    }
    return null;
  }

  function findFacebookVideoTarget(video) {
    const p = location.pathname.toLowerCase();
    if (
      p.includes("/watch") ||
      p.includes("/reel/") ||
      p.includes("/videos/") ||
      p.includes("/share/v/") ||
      p.includes("/share/r/") ||
      location.search.includes("v=")
    ) {
      return window.location.href;
    }
    const container =
      closestAcrossShadows(video, '[role="article"]') ||
      closestAcrossShadows(video, '[data-pagelet*="FeedUnit"]') ||
      closestAcrossShadows(video, ".userContentWrapper") ||
      closestAcrossShadows(video, "div[data-visualcompletion]") ||
      video.parentElement;

    if (container && container.querySelectorAll) {
      const links = Array.from(container.querySelectorAll("a[href]"));
      for (const a of links) {
        const href = a.getAttribute("href") || "";
        if (
          href.includes("/watch/?v=") ||
          href.includes("/watch?v=") ||
          href.includes("/reel/") ||
          href.includes("/videos/") ||
          href.includes("/share/v/") ||
          href.includes("/share/r/") ||
          href.includes("fb.watch/")
        ) {
          try {
            return new URL(href, window.location.origin).href;
          } catch (_) {
            return href;
          }
        }
      }
    }
    const parentA = closestAcrossShadows(video, "a[href]");
    if (parentA && parentA.href) return parentA.href;
    return null;
  }

  function findTwitterVideoTarget(video) {
    const p = location.pathname.toLowerCase();
    if (p.includes("/status/") || p.includes("/i/spaces/") || p.includes("/i/broadcasts/")) {
      return window.location.href;
    }
    const article = closestAcrossShadows(video, "article");
    if (article) {
      const link = article.querySelector(
        'a[href*="/status/"], a[href*="/i/spaces/"], a[href*="/i/broadcasts/"]',
      );
      if (link) {
        try {
          return new URL(link.getAttribute("href"), window.location.origin).href;
        } catch (_) {
          return link.href;
        }
      }
    }
    return null;
  }

  function findInstagramVideoTarget(video) {
    const p = location.pathname.toLowerCase();
    if (
      p.includes("/p/") ||
      p.includes("/reel/") ||
      p.includes("/tv/") ||
      p.includes("/stories/")
    ) {
      return window.location.href;
    }
    const article = closestAcrossShadows(video, "article");
    if (article) {
      const link = article.querySelector(
        'a[href*="/p/"], a[href*="/reel/"], a[href*="/tv/"], a[href*="/stories/"]',
      );
      if (link) {
        try {
          return new URL(link.getAttribute("href"), window.location.origin).href;
        } catch (_) {
          return link.href;
        }
      }
    }
    return null;
  }

  function findRedditVideoTarget(video) {
    const p = location.pathname.toLowerCase();
    if (p.includes("/comments/") || /^\/r\/[^/]+\/s\/[^/]+/.test(p)) {
      return window.location.href;
    }
    const post = closestAcrossShadows(
      video,
      "shreddit-post, [data-testid='post-container'], div[id^='t3_']",
    );
    if (post) {
      const link = post.querySelector('a[href*="/comments/"], a[href*="/s/"]');
      if (link) {
        try {
          return new URL(link.getAttribute("href"), window.location.origin).href;
        } catch (_) {
          return link.href;
        }
      }
    }
    return null;
  }

  function findBilibiliVideoTarget() {
    const h = location.hostname;
    const p = location.pathname.toLowerCase();
    if (hostMatches(h, "player.bilibili.com")) {
      const params = new URLSearchParams(location.search);
      const bvid = params.get("bvid");
      if (bvid && /^BV[a-zA-Z0-9]+$/.test(bvid)) {
        return `https://www.bilibili.com/video/${bvid}`;
      }
      const aid = params.get("aid");
      if (aid && /^\d+$/.test(aid)) {
        return `https://www.bilibili.com/video/av${aid}`;
      }
      return window.location.href;
    }
    if (
      hostMatches(h, "bilibili.com") ||
      hostMatches(h, "b23.tv") ||
      hostMatches(h, "bilibili.tv")
    ) {
      if (
        hostMatches(h, "live.bilibili.com") ||
        p.includes("/video/") ||
        p.includes("/bangumi/play/") ||
        p.includes("/cheese/") ||
        p.startsWith("/live")
      ) {
        return window.location.href;
      }
      return window.location.href;
    }
    return null;
  }

  function resolveVideoMediaTarget(video) {
    const h = location.hostname;
    const pageUrl = window.location.href;
    const directSrc = video.currentSrc || video.src || "";
    const isBlobOrData = directSrc.startsWith("blob:") || directSrc.startsWith("data:");
    const isChunk =
      directSrc.includes(".ts") ||
      directSrc.includes(".m4s") ||
      directSrc.includes("/segment") ||
      directSrc.includes("range=") ||
      directSrc.includes("bytestart=") ||
      directSrc.includes("googlevideo.com/videoplayback");

    // 1. Known media platforms where yt-dlp extracts full formats & audio from page/permalink URL
    if (
      hostMatches(h, "bilibili.com") ||
      hostMatches(h, "b23.tv") ||
      hostMatches(h, "bilibili.tv")
    ) {
      const biliTarget = findBilibiliVideoTarget();
      if (biliTarget) return biliTarget;
    }

    if (hostMatches(h, "facebook.com") || hostMatches(h, "fb.watch")) {
      const fbTarget = findFacebookVideoTarget(video);
      if (fbTarget) return fbTarget;
    }

    if (hostMatches(h, "twitter.com") || hostMatches(h, "x.com")) {
      const twTarget = findTwitterVideoTarget(video);
      if (twTarget) return twTarget;
    }

    if (hostMatches(h, "instagram.com")) {
      const igTarget = findInstagramVideoTarget(video);
      if (igTarget) return igTarget;
    }

    if (hostMatches(h, "reddit.com")) {
      const rdTarget = findRedditVideoTarget(video);
      if (rdTarget) return rdTarget;
    }

    if (hostMatches(h, "youtube.com") || hostMatches(h, "youtube-nocookie.com")) {
      const embedMatch = location.pathname.match(/^\/embed\/([a-zA-Z0-9_-]{11})/);
      if (embedMatch && embedMatch[1]) {
        return `https://www.youtube.com/watch?v=${embedMatch[1]}`;
      }
      return pageUrl;
    }

    if (KNOWN_MEDIA_HOSTS.some((domain) => hostMatches(h, domain))) {
      return pageUrl;
    }

    // 2. Direct clean video URL on video element
    if (directSrc && !isBlobOrData && !isChunk) {
      return directSrc;
    }

    // 3. Check <source> tags inside <video>
    if (video.querySelectorAll) {
      const sources = Array.from(video.querySelectorAll("source"));
      for (const s of sources) {
        const sSrc = s.src || s.getAttribute("data-src") || "";
        if (
          sSrc &&
          !sSrc.startsWith("blob:") &&
          !sSrc.startsWith("data:") &&
          !sSrc.includes(".ts") &&
          !sSrc.includes(".m4s")
        ) {
          return sSrc;
        }
      }
    }

    // 4. Wistia Video Embed Detection
    try {
      const wistiaElem =
        closestAcrossShadows(video, ".wistia_embed, [class*='wistia_async_'], [id^='wistia_']") ||
        document.querySelector(".wistia_embed, [class*='wistia_async_'], [id^='wistia_']");
      if (wistiaElem) {
        const classMatch =
          wistiaElem.className &&
          String(wistiaElem.className).match(/wistia_async_([a-zA-Z0-9]+)/);
        if (classMatch && classMatch[1]) {
          return `https://fast.wistia.net/embed/iframe/${classMatch[1]}`;
        }
        const idMatch = wistiaElem.id && wistiaElem.id.match(/^wistia_([a-zA-Z0-9]+)$/);
        if (idMatch && idMatch[1]) {
          return `https://fast.wistia.net/embed/iframe/${idMatch[1]}`;
        }
      }
      const htmlMatch =
        document.documentElement.innerHTML.match(/wistia_async_([a-zA-Z0-9]+)/) ||
        document.documentElement.innerHTML.match(
          /fast\.wistia\.(?:net|com)\/embed\/(?:iframe|medias)\/([a-zA-Z0-9]+)/,
        );
      if (htmlMatch && htmlMatch[1]) {
        return `https://fast.wistia.net/embed/iframe/${htmlMatch[1]}`;
      }
    } catch (_) {}

    // 5. Vimeo Embed Detection
    try {
      const vimeoIframe =
        closestAcrossShadows(video, "iframe[src*='vimeo.com']") ||
        document.querySelector("iframe[src*='player.vimeo.com/video/'], iframe[src*='vimeo.com']");
      if (vimeoIframe && vimeoIframe.src) return vimeoIframe.src;
      const vimeoElem =
        closestAcrossShadows(video, "[data-vimeo-id]") || document.querySelector("[data-vimeo-id]");
      if (vimeoElem && vimeoElem.dataset && vimeoElem.dataset.vimeoId) {
        return `https://player.vimeo.com/video/${vimeoElem.dataset.vimeoId}`;
      }
    } catch (_) {}

    // 6. YouTube Embed Detection
    try {
      const ytIframe =
        closestAcrossShadows(
          video,
          "iframe[src*='youtube.com'], iframe[src*='youtube-nocookie.com']",
        ) ||
        document.querySelector(
          "iframe[src*='youtube.com/embed/'], iframe[src*='youtube-nocookie.com/embed/']",
        );
      if (ytIframe && ytIframe.src) {
        const match = ytIframe.src.match(/\/embed\/([a-zA-Z0-9_-]{11})/);
        if (match && match[1]) return `https://www.youtube.com/watch?v=${match[1]}`;
        return ytIframe.src;
      }
    } catch (_) {}

    // 7. Generic Video Iframes
    try {
      const iframes = Array.from(document.querySelectorAll("iframe"));
      for (const f of iframes) {
        const s = f.src || "";
        if (
          s.includes("dailymotion.com/embed") ||
          s.includes("loom.com/embed") ||
          s.includes("rumble.com/embed") ||
          s.includes("streamtape.com/e/") ||
          s.includes("player.bilibili.com") ||
          s.includes("/embed/") ||
          s.includes("/player/")
        ) {
          return s;
        }
      }
    } catch (_) {}

    // 8. Browser Performance Resource Timing for active .m3u8 / .mpd manifests
    try {
      const resources = window.performance.getEntriesByType("resource");
      for (let i = resources.length - 1; i >= 0; i--) {
        const name = resources[i].name || "";
        if (/\.m3u8(?:$|[?#&/])|\.mpd(?:$|[?#&/])/i.test(name)) {
          return name;
        }
      }
    } catch (_) {}

    return pageUrl;
  }

  // Walk out of any open ShadowRoot so our injected content.css always styles the badge.
  function findBadgeParent(video) {
    let curr = video;
    while (curr) {
      if (curr.parentElement && !(curr.parentNode instanceof ShadowRoot)) {
        return curr.parentElement;
      }
      const root = curr.getRootNode ? curr.getRootNode() : null;
      if (root instanceof ShadowRoot && root.host) {
        curr = root.host;
      } else {
        return curr.parentElement || null;
      }
    }
    return null;
  }

  function attachToVideo(video) {
    if (attachedVideos.has(video)) return;
    attachedVideos.add(video);

    const parent = findBadgeParent(video);
    if (!parent) return;

    try {
      const style = window.getComputedStyle(parent);
      if (style.position === "static" && parent !== document.body && parent !== document.documentElement) {
        parent.style.position = "relative";
      }
    } catch (_) {}

    const badge = createBadge(video);
    parent.appendChild(badge);

    function checkSize() {
      const rect = video.getBoundingClientRect();
      const parentRect = parent.getBoundingClientRect();
      const w = Math.max(rect.width, video.tagName === "BWP-VIDEO" ? parentRect.width : 0);
      const h = Math.max(rect.height, video.tagName === "BWP-VIDEO" ? parentRect.height : 0);
      if (w < 180 || h < 120) {
        badge.style.display = "none";
      } else {
        badge.style.display = "flex";
      }
    }

    checkSize();
    video.addEventListener("loadedmetadata", checkSize);
    video.addEventListener("play", checkSize);

    if (typeof ResizeObserver === "function") {
      try {
        const ro = new ResizeObserver(() => checkSize());
        ro.observe(video);
        if (parent !== video) ro.observe(parent);
      } catch (_) {}
    } else {
      window.addEventListener("resize", checkSize);
    }
  }

  function collectMediaElements(root, out) {
    if (!root || !root.querySelectorAll) return;
    const elems = root.querySelectorAll("*");
    for (let i = 0; i < elems.length; i++) {
      const el = elems[i];
      if (el.tagName === "VIDEO" || el.tagName === "BWP-VIDEO") {
        out.push(el);
      }
      if (el.shadowRoot) {
        observeRoot(el.shadowRoot);
        collectMediaElements(el.shadowRoot, out);
      }
    }
  }

  function scanRoot(root) {
    const videos = [];
    collectMediaElements(root || document, videos);
    for (const v of videos) {
      if (
        v.offsetWidth > 0 ||
        v.offsetHeight > 0 ||
        v.src ||
        v.currentSrc ||
        v.tagName === "BWP-VIDEO"
      ) {
        attachToVideo(v);
      }
    }
  }

  let scanQueued = false;
  function scheduleScan() {
    if (scanQueued) return;
    scanQueued = true;
    setTimeout(() => {
      scanQueued = false;
      scanRoot(document);
    }, 120);
  }

  function observeRoot(root) {
    if (!root || observedRoots.has(root)) return;
    observedRoots.add(root);
    try {
      const observer = new MutationObserver(() => scheduleScan());
      observer.observe(root, { childList: true, subtree: true });
    } catch (_) {}
  }

  scanRoot(document);
  observeRoot(document.body || document.documentElement);
})();
