/* NextDM isolated-world HLS playlist body relay (Chromium). */
(function () {
  "use strict";

  if (window.__nextdm_hls_relay_loaded__) return;
  window.__nextdm_hls_relay_loaded__ = true;

  const MAX_DETAIL_CHARS = 512 * 1024;
  const MAX_BYTES = 256 * 1024;
  const EXTM3U_RE = /^\uFEFF?\s*#EXTM3U/;
  const EVENT_NAME = "nextdm-hls-body";

  window.addEventListener(EVENT_NAME, (event) => {
    try {
      const raw = event && event.detail;
      if (typeof raw !== "string" || raw.length === 0 || raw.length > MAX_DETAIL_CHARS) return;

      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed.url !== "string" || typeof parsed.body !== "string") return;
      if (!/^https?:/i.test(parsed.url)) return;
      if (!EXTM3U_RE.test(parsed.body)) return;
      if (new TextEncoder().encode(parsed.body).byteLength > MAX_BYTES) return;

      chrome.runtime.sendMessage(
        {
          type: "nextdm_hls_body",
          url: parsed.url,
          body: parsed.body,
        },
        () => {
          void chrome.runtime.lastError;
        },
      );
    } catch (_) {
      /* ignore invalid payloads or invalidated extension context */
    }
  });
})();
