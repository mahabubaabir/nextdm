/* NextDM MAIN-world HLS playlist body hook (Chromium).
 *
 * Passively clones GET responses that look like HLS playlists (.m3u8 /
 * mpegurl) up to 256 KB and dispatches their text to the isolated-world relay
 * so one-shot signed CDN playlist URLs can be forwarded verbatim to NextDM.
 */
(function () {
  "use strict";

  if (window.__nextdm_hls_hook_installed__) return;
  window.__nextdm_hls_hook_installed__ = true;

  const MAX_BYTES = 256 * 1024;
  const EXTM3U_RE = /^\uFEFF?\s*#EXTM3U/;
  const EVENT_NAME = "nextdm-hls-body";

  function resolveHttpUrl(raw) {
    if (!raw || typeof raw !== "string") return null;
    try {
      const parsed = new URL(raw, window.location.href);
      if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
      return parsed.href;
    } catch (_) {
      return null;
    }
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
    const lowerUrl = (url || "").toLowerCase();
    if (/\.m3u8(?:$|[?#&/])/.test(lowerUrl)) return true;
    if (
      (!ct || ct.includes("text/plain") || ct.includes("application/octet-stream")) &&
      /(?:m3u8|hls|playlist|manifest|master)/.test(lowerUrl)
    ) {
      return true;
    }
    return false;
  }

  function emitPlaylist(url, body) {
    if (!url || typeof body !== "string" || !EXTM3U_RE.test(body)) return;
    try {
      window.dispatchEvent(
        new CustomEvent(EVENT_NAME, {
          detail: JSON.stringify({ url, body }),
        }),
      );
    } catch (_) {
      /* ignore dispatch failures */
    }
  }

  function utf8ByteLength(text) {
    try {
      return new TextEncoder().encode(text).byteLength;
    } catch (_) {
      return text.length;
    }
  }

  async function inspectFetchResponse(response, fallbackUrl) {
    if (!response || !response.ok || response.bodyUsed) return;
    const url = resolveHttpUrl(response.url || fallbackUrl);
    if (!url) return;

    const headers = response.headers;
    const contentType = headers ? headers.get("content-type") || "" : "";
    if (!looksLikePlaylist(url, contentType)) return;

    const lengthHeader = headers ? headers.get("content-length") : null;
    if (lengthHeader) {
      const declared = parseInt(lengthHeader, 10);
      if (Number.isFinite(declared) && declared > MAX_BYTES) return;
    }

    let cloned;
    try {
      cloned = response.clone();
    } catch (_) {
      return;
    }

    if (cloned.body && typeof cloned.body.getReader === "function") {
      const reader = cloned.body.getReader();
      const decoder = new TextDecoder("utf-8");
      let total = 0;
      let text = "";
      let checkedPrefix = false;
      try {
        for (;;) {
          const chunk = await reader.read();
          if (chunk.done) break;
          const value = chunk.value;
          if (!value || value.byteLength === 0) continue;
          total += value.byteLength;
          if (total > MAX_BYTES) {
            reader.cancel().catch(() => {});
            return;
          }
          text += decoder.decode(value, { stream: true });
          if (!checkedPrefix) {
            const stripped = text.replace(/^\uFEFF?\s+/, "");
            if (stripped.length >= 7) {
              if (!stripped.startsWith("#EXTM3U")) {
                reader.cancel().catch(() => {});
                return;
              }
              checkedPrefix = true;
            }
          }
        }
        text += decoder.decode();
        emitPlaylist(url, text);
      } catch (_) {
        reader.cancel().catch(() => {});
      }
      return;
    }

    try {
      const text = await cloned.text();
      if (utf8ByteLength(text) <= MAX_BYTES) {
        emitPlaylist(url, text);
      }
    } catch (_) {
      /* ignore */
    }
  }

  if (typeof window.fetch === "function") {
    const origFetch = window.fetch;
    window.fetch = function (input, init) {
      let method = "GET";
      let reqUrl = null;
      try {
        if (typeof input === "string") {
          reqUrl = input;
        } else if (input && typeof input === "object") {
          if (typeof input.url === "string") reqUrl = input.url;
          else if (typeof input.href === "string") reqUrl = input.href;
          if (typeof input.method === "string") method = input.method;
        }
        if (init && typeof init.method === "string") method = init.method;
      } catch (_) {
        /* ignore metadata inspection errors */
      }

      const promise = origFetch.apply(this, arguments);
      if (method.toUpperCase() === "GET" && promise && typeof promise.then === "function") {
        promise.then(
          (res) => {
            try {
              void inspectFetchResponse(res, reqUrl);
            } catch (_) {
              /* never disrupt page promise */
            }
          },
          () => {
            /* leave rejections to caller */
          },
        );
      }
      return promise;
    };
  }

  if (typeof window.XMLHttpRequest === "function" && window.XMLHttpRequest.prototype) {
    const xhrMeta = new WeakMap();
    const origOpen = window.XMLHttpRequest.prototype.open;
    const origSend = window.XMLHttpRequest.prototype.send;

    window.XMLHttpRequest.prototype.open = function (method, url) {
      try {
        xhrMeta.set(this, {
          method: typeof method === "string" ? method.toUpperCase() : "GET",
          url: url != null ? String(url) : "",
        });
      } catch (_) {
        /* ignore */
      }
      return origOpen.apply(this, arguments);
    };

    window.XMLHttpRequest.prototype.send = function () {
      try {
        const meta = xhrMeta.get(this);
        if (meta && meta.method === "GET") {
          const xhr = this;
          const onLoad = function () {
            try {
              if (xhr.status < 200 || xhr.status >= 300) return;
              const url = resolveHttpUrl(xhr.responseURL || meta.url);
              if (!url) return;
              const contentType = xhr.getResponseHeader("content-type") || "";
              if (!looksLikePlaylist(url, contentType)) return;

              const lengthHeader = xhr.getResponseHeader("content-length");
              if (lengthHeader) {
                const declared = parseInt(lengthHeader, 10);
                if (Number.isFinite(declared) && declared > MAX_BYTES) return;
              }

              let text = null;
              if (xhr.responseType === "" || xhr.responseType === "text") {
                if (typeof xhr.responseText === "string" && utf8ByteLength(xhr.responseText) <= MAX_BYTES) {
                  text = xhr.responseText;
                }
              } else if (xhr.responseType === "arraybuffer" && xhr.response instanceof ArrayBuffer) {
                if (xhr.response.byteLength <= MAX_BYTES) {
                  text = new TextDecoder("utf-8").decode(xhr.response);
                }
              }
              if (text) emitPlaylist(url, text);
            } catch (_) {
              /* ignore */
            }
          };
          xhr.addEventListener("load", onLoad, { once: true });
        }
      } catch (_) {
        /* ignore */
      }
      return origSend.apply(this, arguments);
    };
  }
})();
