(function () {
  "use strict";

  const UA = navigator.userAgent || "";
  const IS_IN_APP_WEBVIEW = /MicroMessenger|QQ\/|DingTalk|Feishu|Lark|wv\)/i.test(UA);
  const IS_MOBILE =
    /iPhone|iPad|iPod|Android/i.test(UA) ||
    (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1) ||
    IS_IN_APP_WEBVIEW;

  function isTailscaleHost(hostname) {
    const h = String(hostname || "").toLowerCase();
    if (h.endsWith(".ts.net")) return true;
    const m = h.match(/^100\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/);
    if (!m) return false;
    const second = Number(m[1]);
    return second >= 64 && second <= 127;
  }

  function isLocalOrPrivateLanHost(hostname) {
    const h = String(hostname || "").toLowerCase();
    if (!h || h === "localhost" || h === "127.0.0.1" || h === "::1" || h === "[::1]" || h.endsWith(".local")) {
      return true;
    }
    if (/^10\./.test(h) || /^192\.168\./.test(h)) return true;
    const m172 = h.match(/^172\.(\d{1,3})\./);
    if (m172) {
      const second = Number(m172[1]);
      if (second >= 16 && second <= 31) return true;
    }
    return false;
  }

  function isPublicTunnelHost(hostname) {
    return !isLocalOrPrivateLanHost(hostname) && !isTailscaleHost(hostname);
  }

  // Phase-aware upload timeouts so reverse-proxy buffering, HTTP/1.1 connection queuing,
  // or NTFS disk flush never self-aborts an active chunk prematurely.
  const CHUNK_CONNECT_TIMEOUT_MS = 45000;
  const CHUNK_PROGRESS_STALL_TIMEOUT_MS = 35000;
  const CHUNK_SERVER_COMMIT_TIMEOUT_MS = 90000;

  function pickChunkSize(size) {
    const MB = 1024 * 1024;
    const viaTunnel = isPublicTunnelHost(window.location.hostname);
    if (viaTunnel) {
      if (size > 4096 * MB) return 4 * MB;
      if (size > 32 * MB) return 2 * MB;
      return 1 * MB;
    }
    if (IS_MOBILE || isTailscaleHost(window.location.hostname)) {
      if (size > 4096 * MB) return 4 * MB;
      if (size > 256 * MB) return 2 * MB;
      return 1 * MB;
    }
    // Direct LAN desktop: 4 MB–8 MB (16 MB only for >32 GB) avoids 96 MB in-flight buffer bloat
    // and keeps HTTP/1.1 sockets + NTFS writes responsive.
    if (size > 32768 * MB) return 16 * MB;
    if (size > 256 * MB) return 8 * MB;
    return 4 * MB;
  }

  function pickChunkConcurrency() {
    if (isPublicTunnelHost(window.location.hostname)) return 1;
    if (IS_MOBILE) return 1;
    return 2;
  }

  const state = {
    info: null,
    activeUrl: "",
    clips: [],
    files: [],
    pendingUploads: [],
    filter: "all",
    search: "",
    expandedClipIds: new Set(),
    selectedFileIds: new Set(),
    pendingImageFile: null,
    activeTasks: new Map(), // taskKey -> UploadTask
    activeMobileTab: "clipboard",
  };

  // ==================== DOM Refs ====================
  const el = {
    liveStatus: document.getElementById("liveStatus"),
    liveStatusText: document.getElementById("liveStatusText"),
    lanUrlText: document.getElementById("lanUrlText"),
    copyUrlBtn: document.getElementById("copyUrlBtn"),
    openQrBtn: document.getElementById("openQrBtn"),
    lockSessionBtn: document.getElementById("lockSessionBtn"),
    alertBar: document.getElementById("alertBar"),
    alertText: document.getElementById("alertText"),
    alertDismissBtn: document.getElementById("alertDismissBtn"),

    tabClipboard: document.getElementById("tabClipboard"),
    tabFiles: document.getElementById("tabFiles"),
    tabRemote: document.getElementById("tabRemote"),
    mobileClipCount: document.getElementById("mobileClipCount"),
    mobileFileCount: document.getElementById("mobileFileCount"),
    clipboardPane: document.getElementById("clipboardPane"),
    filesPane: document.getElementById("filesPane"),

    clipCountBadge: document.getElementById("clipCountBadge"),
    clearClipsBtn: document.getElementById("clearClipsBtn"),
    composerInput: document.getElementById("composerInput"),
    composerImagePreview: document.getElementById("composerImagePreview"),
    composerPreviewImg: document.getElementById("composerPreviewImg"),
    composerPreviewMeta: document.getElementById("composerPreviewMeta"),
    clearPreviewBtn: document.getElementById("clearPreviewBtn"),
    pasteImageFileInput: document.getElementById("pasteImageFileInput"),
    pickClipImageBtn: document.getElementById("pickClipImageBtn"),
    sendClipBtn: document.getElementById("sendClipBtn"),
    clipSearchInput: document.getElementById("clipSearchInput"),
    clipList: document.getElementById("clipList"),

    fileCountBadge: document.getElementById("fileCountBadge"),
    fileDropzone: document.getElementById("fileDropzone"),
    fileInput: document.getElementById("fileInput"),
    selectFileBtn: document.getElementById("selectFileBtn"),
    activeUploadsSection: document.getElementById("activeUploadsSection"),
    activeUploadCount: document.getElementById("activeUploadCount"),
    activeUploadsList: document.getElementById("activeUploadsList"),
    pendingUploadsSection: document.getElementById("pendingUploadsSection"),
    pendingUploadsList: document.getElementById("pendingUploadsList"),
    batchBar: document.getElementById("batchBar"),
    batchCountText: document.getElementById("batchCountText"),
    batchClearBtn: document.getElementById("batchClearBtn"),
    batchZipBtn: document.getElementById("batchZipBtn"),
    fileList: document.getElementById("fileList"),

    qrModal: document.getElementById("qrModal"),
    closeQrModalBtn: document.getElementById("closeQrModalBtn"),
    qrBox: document.getElementById("qrBox"),
    urlOptionsList: document.getElementById("urlOptionsList"),
    tailscaleModalBox: document.getElementById("tailscaleModalBox"),

    lightboxModal: document.getElementById("lightboxModal"),
    lightboxTitle: document.getElementById("lightboxTitle"),
    lightboxDownload: document.getElementById("lightboxDownload"),
    lightboxStage: document.getElementById("lightboxStage"),
    lightboxImg: document.getElementById("lightboxImg"),
    zoomInBtn: document.getElementById("zoomInBtn"),
    zoomOutBtn: document.getElementById("zoomOutBtn"),
    zoomResetBtn: document.getElementById("zoomResetBtn"),
    zoomActualBtn: document.getElementById("zoomActualBtn"),
    zoomFitBtn: document.getElementById("zoomFitBtn"),
    closeLightboxBtn: document.getElementById("closeLightboxBtn"),

    toastStack: document.getElementById("toastStack"),
  };

  // ==================== Utilities ====================
  function showAlert(message) {
    el.alertText.textContent = message;
    el.alertBar.hidden = false;
  }

  function clearAlert() {
    el.alertBar.hidden = true;
    el.alertText.textContent = "";
  }

  function toast(message) {
    const node = document.createElement("div");
    node.className = "toast";
    node.textContent = message;
    el.toastStack.appendChild(node);
    setTimeout(() => {
      node.style.opacity = "0";
      node.style.transition = "opacity 180ms ease";
      setTimeout(() => node.remove(), 200);
    }, 2800);
  }
  window.LanBridgeToast = toast;

  // Plain-HTTP LAN-safe clipboard copy helper (works on http://192.168.x.x without HTTPS!)
  async function copyToBrowserClipboard(text) {
    if (navigator.clipboard && window.isSecureContext) {
      try {
        await navigator.clipboard.writeText(text);
        return true;
      } catch (_) {}
    }
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.left = "-9999px";
    ta.style.top = "0";
    document.body.appendChild(ta);
    ta.focus();
    ta.select();
    let ok = false;
    try {
      ok = document.execCommand("copy");
    } catch (_) {
      ok = false;
    }
    ta.remove();
    return ok;
  }

  function formatBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
    const units = ["B", "KB", "MB", "GB", "TB"];
    const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
    const val = bytes / Math.pow(1024, i);
    return `${val >= 100 || i === 0 ? val.toFixed(0) : val.toFixed(val >= 10 ? 1 : 2)} ${units[i]}`;
  }

  function formatDuration(sec) {
    if (!Number.isFinite(sec) || sec < 0 || sec > 86400) return "--";
    if (sec < 60) return `${Math.ceil(sec)} 秒`;
    const m = Math.floor(sec / 60);
    const s = Math.ceil(sec % 60);
    return `${m} 分 ${s} 秒`;
  }

  function formatRelativeTime(ts) {
    const diff = Math.max(0, Math.floor(Date.now() / 1000 - ts));
    if (diff < 10) return "刚刚";
    if (diff < 60) return `${diff} 秒前`;
    if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`;
    if (diff < 86400) return `${Math.floor(diff / 3600)} 小时前`;
    const d = new Date(ts * 1000);
    const pad = (n) => String(n).padStart(2, "0");
    return `${d.getMonth() + 1}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }

  function escapeHtml(str) {
    return String(str)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function looksLikeCode(text) {
    if (!text) return false;
    const lines = text.split("\n");
    if (lines.length >= 3 && /[{};=>]|^\s{2,}/m.test(text)) return true;
    return false;
  }

  function linkifySafe(text) {
    const escaped = escapeHtml(text);
    return escaped.replace(
      /(https?:\/\/[^\s<>"']+)/g,
      '<a class="clip-link" href="$1" target="_blank" rel="noopener noreferrer">$1</a>'
    );
  }

  function classifyFile(name) {
    const ext = (name.split(".").pop() || "").toLowerCase();
    if (["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "tgz"].includes(ext)) {
      return { cls: "archive", label: ext.toUpperCase().slice(0, 4) };
    }
    if (["png", "jpg", "jpeg", "gif", "webp", "svg", "heic", "bmp"].includes(ext)) {
      return { cls: "image", label: ext.toUpperCase().slice(0, 4) };
    }
    if (["mp4", "mov", "mkv", "avi", "mp3", "wav", "flac", "m4a"].includes(ext)) {
      return { cls: "media", label: ext.toUpperCase().slice(0, 4) };
    }
    if (["js", "ts", "py", "go", "rs", "json", "html", "css", "md", "sh", "bat", "sql", "yaml", "yml"].includes(ext)) {
      return { cls: "code", label: ext.toUpperCase().slice(0, 4) };
    }
    return { cls: "", label: (ext || "FILE").toUpperCase().slice(0, 4) };
  }

  // Fast pure-JS deterministic fingerprint (works on plain HTTP LAN without crypto.subtle).
  // Reads only the first 64 KB with a 2.5s timeout fallback so mobile ContentProviders,
  // WeChat WebView streams, and iCloud/SMB files never hang seeking to EOF.
  async function computeFileFingerprint(file) {
    const sampleSize = 65536;
    let headBuf = new Uint8Array(0);
    if (file.size > 0) {
      try {
        const raw = await Promise.race([
          readBlobAsArrayBuffer(file.slice(0, Math.min(sampleSize, file.size))),
          new Promise((_, reject) => setTimeout(() => reject(new Error("head-timeout")), 2500)),
        ]);
        if (raw) headBuf = new Uint8Array(raw);
      } catch (_) {
        headBuf = new Uint8Array(0);
      }
    }

    let h1 = 0x811c9dc5;
    let h2 = 0x01000193;
    const mix = (byte) => {
      h1 ^= byte;
      h1 = Math.imul(h1, 0x01000193) >>> 0;
      h2 ^= byte ^ 0x5a;
      h2 = Math.imul(h2, 0x85ebca6b) >>> 0;
    };

    const meta = new TextEncoder().encode(`${file.name}|${file.size}|${file.lastModified || 0}`);
    for (let i = 0; i < meta.length; i++) mix(meta[i]);
    for (let i = 0; i < headBuf.length; i++) mix(headBuf[i]);

    return `fp_${file.size}_${h1.toString(16).padStart(8, "0")}${h2.toString(16).padStart(8, "0")}`;
  }

  // ==================== API Layer ====================
  async function apiJson(url, options = {}) {
    const res = await fetch(url, options);
    const data = await res.json().catch(() => ({}));
    if (res.status === 401 && data && data.auth_required) {
      window.location.reload();
      throw new Error("登录会话已过期，正在跳转验证页面...");
    }
    if (!res.ok) {
      throw new Error(data.error || `请求失败 (${res.status})`);
    }
    return data;
  }

  function hostShortName() {
    const p = (state.info && state.info.platform) || "win32";
    if (p === "darwin") return "Mac";
    if (p.startsWith("linux")) return "Linux";
    return "Win";
  }

  function activeSyncLabel() {
    if (isTailscaleHost(window.location.hostname)) return "P2P 外网直连中";
    if (isPublicTunnelHost(window.location.hostname)) return "外网穿透连接中";
    return "实时同步中";
  }

  async function loadInfo() {
    try {
      const info = await apiJson("/api/info");
      state.info = info;
      if (el.lockSessionBtn) {
        el.lockSessionBtn.hidden = !info.web_password_enabled;
      }
      const viaExternal = isTailscaleHost(window.location.hostname) || isPublicTunnelHost(window.location.hostname);
      const displayUrl = viaExternal ? window.location.origin : info.primary_url;
      state.activeUrl = displayUrl;
      el.lanUrlText.textContent = displayUrl;
      if (!el.liveStatus.classList.contains("disconnected")) {
        el.liveStatusText.textContent = activeSyncLabel();
      }
      const hostFilterBtn = document.querySelector('.filter-pill[data-filter="windows"]');
      if (hostFilterBtn) {
        hostFilterBtn.textContent = info.platform === "darwin" ? "Mac 本机" : info.platform && info.platform.startsWith("linux") ? "Linux 本机" : "Windows";
      }
    } catch (err) {
      showAlert(`无法获取服务信息：${err.message}`);
    }
  }

  async function loadClips() {
    try {
      const data = await apiJson("/api/clipboard");
      state.clips = data.items || [];
      renderClips();
    } catch (err) {
      showAlert(`加载剪贴板列表失败：${err.message}`);
    }
  }

  async function loadFiles() {
    try {
      const data = await apiJson("/api/files");
      state.files = data.files || [];
      state.pendingUploads = data.pending || [];
      renderFiles();
      renderPendingUploads();
    } catch (err) {
      showAlert(`加载文件列表失败：${err.message}`);
    }
  }

  // ==================== Clipboard Rendering & Actions ====================
  function getFilteredClips() {
    const q = state.search.trim().toLowerCase();
    return state.clips.filter((item) => {
      if (state.filter === "windows" && item.source !== "windows") return false;
      if (state.filter === "web" && item.source !== "web") return false;
      if (state.filter === "pinned" && !item.pinned) return false;
      if (q && !(item.content || "").toLowerCase().includes(q) && !(item.source_label || "").toLowerCase().includes(q)) {
        return false;
      }
      return true;
    });
  }

  function renderClips(highlightId = null) {
    el.clipCountBadge.textContent = `${state.clips.length} / 100`;
    el.mobileClipCount.textContent = String(state.clips.length);

    const list = getFilteredClips();
    if (list.length === 0) {
      el.clipList.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon" aria-hidden="true">
            <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
              <path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2"/>
              <rect x="8" y="2" width="8" height="4" rx="1"/>
            </svg>
          </div>
          <p class="empty-title">${state.clips.length === 0 ? "还没有剪贴板记录" : "没有匹配的记录"}</p>
          <p class="empty-desc">${
            state.clips.length === 0
              ? "在 Windows 上按 Ctrl+C 会自动出现在这里，也可以在上方粘贴内容发送到 Windows"
              : "尝试更换搜索关键词或切换筛选条件"
          }</p>
        </div>
      `;
      return;
    }

    const html = list
      .map((item) => {
        const isWeb = item.source === "web";
        const isExpanded = state.expandedClipIds.has(item.id);
        const isLong = item.content_type === "text" && (item.content.length > 260 || item.content.split("\n").length > 5);
        const isCode = item.content_type === "text" && looksLikeCode(item.content);
        const classes = [
          "clip-item",
          isWeb ? "source-web" : "source-win",
          item.pinned ? "is-pinned" : "",
          highlightId === item.id ? "clip-item-new" : "",
        ]
          .filter(Boolean)
          .join(" ");

        let bodyHtml = "";
        if (item.content_type === "image" && item.image_url) {
          bodyHtml = `
            <div class="clip-img-wrap" data-action="preview-img" data-url="${escapeHtml(item.image_url)}" data-title="${escapeHtml(item.content)}">
              <img src="${escapeHtml(item.image_url)}" alt="${escapeHtml(item.content)}" loading="lazy">
              <div class="clip-img-caption">${escapeHtml(item.content)}</div>
            </div>
          `;
        } else {
          const bodyCls = `clip-body${isCode ? " is-code" : ""}${isLong && !isExpanded ? " clamped" : ""}`;
          bodyHtml = `<div class="${bodyCls}">${isCode ? escapeHtml(item.content) : linkifySafe(item.content)}</div>`;
          if (isLong) {
            bodyHtml += `<button type="button" class="expand-btn" data-action="toggle-expand" data-id="${item.id}">${
              isExpanded ? "收起" : "展开全文"
            }</button>`;
          }
        }

        const copyBtnHtml =
          item.content_type === "image"
            ? `<a href="${escapeHtml(item.image_url)}" download class="action-btn copy-primary" title="下载图片">下载</a>`
            : `<button type="button" class="action-btn copy-primary" data-action="copy" data-id="${item.id}" title="复制到当前设备剪贴板">
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>
                <span>复制</span>
              </button>`;

        return `
          <article class="${classes}" data-clip-id="${item.id}">
            <div class="clip-meta">
              <div class="clip-meta-left">
                <span class="source-tag ${isWeb ? "web" : ""}">${escapeHtml(item.source_label)}</span>
                ${item.pinned ? '<span class="pin-badge">置顶</span>' : ""}
                <span class="meta-time" title="${new Date(item.updated_at * 1000).toLocaleString()}">${formatRelativeTime(item.updated_at)}</span>
              </div>
              <div class="clip-actions">
                ${copyBtnHtml}
                <button type="button" class="action-btn" data-action="sync-win" data-id="${item.id}" title="将此条直接写入服务端系统剪贴板">
                  <span>写回 ${hostShortName()}</span>
                </button>
                <button type="button" class="action-btn ${item.pinned ? "pinned" : ""}" data-action="pin" data-id="${item.id}" aria-label="${item.pinned ? "取消置顶" : "置顶"}" title="${item.pinned ? "取消置顶" : "置顶"}">
                  <svg width="14" height="14" viewBox="0 0 24 24" fill="${item.pinned ? "currentColor" : "none"}" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M12 17v5"/>
                    <path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"/>
                  </svg>
                </button>
                <button type="button" class="action-btn danger" data-action="delete" data-id="${item.id}" aria-label="删除" title="删除">
                  <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <polyline points="3 6 5 6 21 6"/>
                    <path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/>
                  </svg>
                </button>
              </div>
            </div>
            ${bodyHtml}
          </article>
        `;
      })
      .join("");

    el.clipList.innerHTML = html;
  }

  function upsertClip(item, highlight = true) {
    const idx = state.clips.findIndex((c) => c.id === item.id);
    if (idx !== -1) state.clips.splice(idx, 1);
    state.clips.unshift(item);
    // Keep pinned sorted on top, then updated_at desc
    state.clips.sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.updated_at - a.updated_at);
    // Trim local state to match server retention
    const pinned = state.clips.filter((c) => c.pinned);
    const unpinned = state.clips.filter((c) => !c.pinned).slice(0, 100);
    state.clips = [...pinned, ...unpinned];
    renderClips(highlight ? item.id : null);
  }

  async function sendComposer() {
    el.sendClipBtn.disabled = true;
    try {
      if (state.pendingImageFile) {
        const fd = new FormData();
        fd.append("image", state.pendingImageFile);
        const res = await apiJson("/api/clipboard", { method: "POST", body: fd });
        clearPendingImage();
        upsertClip(res.item, true);
        toast(res.synced_to_windows ? "图片已发送并同步到 Windows 剪贴板" : "图片已发送到剪贴板列表");
        return;
      }

      const content = el.composerInput.value;
      if (!content) {
        toast("请先输入或粘贴内容");
        return;
      }
      const res = await apiJson("/api/clipboard", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ content }),
      });
      el.composerInput.value = "";
      upsertClip(res.item, true);
      toast(res.synced_to_windows ? "已发送，Windows 可直接按 Ctrl+V 粘贴" : "已发送到剪贴板列表");
    } catch (err) {
      showAlert(`发送剪贴板失败：${err.message}`);
    } finally {
      el.sendClipBtn.disabled = false;
    }
  }

  function setPendingImage(file) {
    state.pendingImageFile = file;
    const url = URL.createObjectURL(file);
    el.composerPreviewImg.src = url;
    el.composerPreviewMeta.textContent = `${file.name || "剪贴板截图"} · ${formatBytes(file.size)}`;
    el.composerImagePreview.hidden = false;
  }

  function clearPendingImage() {
    if (el.composerPreviewImg.src && el.composerPreviewImg.src.startsWith("blob:")) {
      URL.revokeObjectURL(el.composerPreviewImg.src);
    }
    state.pendingImageFile = null;
    el.composerPreviewImg.src = "";
    el.composerImagePreview.hidden = true;
    el.pasteImageFileInput.value = "";
  }

  // ==================== Resumable Chunked Upload Engine ====================
  function readBlobAsArrayBuffer(blob) {
    if (typeof blob.arrayBuffer === "function") {
      return blob.arrayBuffer().catch(() => readBlobViaFileReader(blob));
    }
    return readBlobViaFileReader(blob);
  }

  function readBlobViaFileReader(blob) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(reader.result);
      reader.onerror = () => reject(new Error("读取本地文件分片失败，请重新选择文件"));
      reader.readAsArrayBuffer(blob);
    });
  }

  class UploadTask {
    constructor(file, sourceInput = null) {
      this.key = `${file.name}_${file.size}_${file.lastModified}_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`;
      this.file = file;
      // Keep the originating <input type="file"> alive on iOS Safari so WebKit never revokes the sandbox file handle mid-upload
      this.sourceInput = sourceInput;
      this.uploadId = null;
      this.fingerprint = "";
      this.chunkSize = pickChunkSize(file.size);
      this.totalChunks = Math.max(1, Math.ceil(file.size / this.chunkSize));
      this.uploadedSet = new Set();
      this.inFlightBytes = new Map(); // chunkIdx -> loaded bytes
      this.status = "queued"; // queued | preparing | uploading | paused | merging | done | error | cancelled
      this.resumed = false;
      this.resumedBytes = 0;
      this.errorMsg = "";
      this.stageText = "";
      this.controllers = new Set();
      this.speedSamples = []; // { t, bytes }
      this.lastRenderedBytes = 0;
    }

    _releaseSourceInput() {
      if (this.sourceInput) {
        try {
          this.sourceInput.remove();
        } catch (_) {}
        this.sourceInput = null;
      }
    }

    get completedBytes() {
      let sum = 0;
      for (const idx of this.uploadedSet) {
        const start = idx * this.chunkSize;
        sum += Math.min(this.chunkSize, Math.max(0, this.file.size - start));
      }
      for (const loaded of this.inFlightBytes.values()) {
        sum += loaded;
      }
      return Math.min(sum, this.file.size);
    }

    get percent() {
      if (this.file.size === 0) return this.status === "done" ? 100 : 0;
      return Math.min(100, (this.completedBytes / this.file.size) * 100);
    }

    get speedBytesPerSec() {
      const now = Date.now();
      this.speedSamples = this.speedSamples.filter((s) => now - s.t <= 3000);
      if (this.speedSamples.length < 2) return 0;
      const first = this.speedSamples[0];
      const last = this.speedSamples[this.speedSamples.length - 1];
      const dt = (last.t - first.t) / 1000;
      if (dt <= 0.1) return 0;
      return Math.max(0, (last.bytes - first.bytes) / dt);
    }

    recordSample() {
      this.speedSamples.push({ t: Date.now(), bytes: this.completedBytes });
    }

    async start() {
      try {
        this.status = "preparing";
        this.errorMsg = "";
        renderActiveUploads();

        if (!this.fingerprint) {
          this.fingerprint = await computeFileFingerprint(this.file);
        }

        const init = await apiJson("/api/uploads/init", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            fingerprint: this.fingerprint,
            filename: this.file.name,
            total_size: this.file.size,
            chunk_size: this.chunkSize,
            mime_type: this.file.type || "",
          }),
        });

        this.uploadId = init.upload_id;
        this.chunkSize = init.chunk_size;
        this.totalChunks = init.total_chunks;
        this.uploadedSet = new Set(init.uploaded_chunks || []);
        this.resumed = Boolean(init.resumed);
        this.resumedBytes = this.completedBytes;
        this.status = "uploading";
        this.speedSamples = [{ t: Date.now(), bytes: this.completedBytes }];
        renderActiveUploads();

        await this._uploadRemainingChunks();

        if (this.status !== "uploading") return;

        this.status = "merging";
        renderActiveUploads();

        let completed = null;
        for (let attempt = 0; attempt < 3; attempt++) {
          try {
            completed = await apiJson(`/api/uploads/${this.uploadId}/complete`, {
              method: "POST",
            });
            break;
          } catch (err) {
            if (attempt === 2) throw err;
            await new Promise((r) => setTimeout(r, 600 * (attempt + 1)));
          }
        }

        this.status = "done";
        this._releaseSourceInput();
        upsertFile(completed.file);
        state.pendingUploads = state.pendingUploads.filter((p) => p.upload_id !== this.uploadId);
        renderPendingUploads();
        renderActiveUploads();
        toast(`已自动保存到电脑接收目录：${completed.file.original_name || this.file.name}`);

        setTimeout(() => {
          state.activeTasks.delete(this.key);
          renderActiveUploads();
        }, 1600);
      } catch (err) {
        if (this.status === "paused" || this.status === "cancelled") return;
        this.status = "error";
        this.errorMsg = err.message || "网络中断，点击继续即可断点续传";
        renderActiveUploads();
        showAlert(`文件「${this.file.name}」传输中断：${this.errorMsg}`);
        loadFiles(); // Refresh pending resumable list
      } finally {
        pumpUploadQueue();
      }
    }

    async _uploadRemainingChunks() {
      const queue = [];
      for (let i = 0; i < this.totalChunks; i++) {
        if (!this.uploadedSet.has(i)) queue.push(i);
      }

      let cursor = 0;
      const concurrency = pickChunkConcurrency();
      const worker = async () => {
        while (this.status === "uploading") {
          const myPos = cursor++;
          if (myPos >= queue.length) break;
          const chunkIdx = queue[myPos];
          await this._uploadSingleChunkWithRetry(chunkIdx);
        }
      };

      const workers = Array.from({ length: Math.min(concurrency, Math.max(1, queue.length)) }, () => worker());
      await Promise.all(workers);
    }

    async _checkChunkSavedOnServer(chunkIdx) {
      if (!this.uploadId) return false;
      try {
        const st = await apiJson(`/api/uploads/${this.uploadId}/status`);
        if (st && Array.isArray(st.uploaded_chunks) && st.uploaded_chunks.includes(chunkIdx)) {
          return true;
        }
      } catch (_) {}
      return false;
    }

    async _uploadSingleChunkWithRetry(chunkIdx) {
      const maxRetries = 4;
      for (let attempt = 0; attempt <= maxRetries; attempt++) {
        if (this.status !== "uploading") return;
        try {
          await this._uploadChunkFetch(chunkIdx, attempt);
          this.uploadedSet.add(chunkIdx);
          this.inFlightBytes.delete(chunkIdx);
          this.stageText = "";
          this.recordSample();
          throttledRenderUploads();
          return;
        } catch (err) {
          this.inFlightBytes.delete(chunkIdx);
          if (this.status !== "uploading") return;

          // Double-insurance: if the server already saved the chunk (e.g. response packet lost over Wi-Fi/proxy), count it as done!
          if (await this._checkChunkSavedOnServer(chunkIdx)) {
            this.uploadedSet.add(chunkIdx);
            this.stageText = "";
            this.recordSample();
            renderActiveUploads();
            return;
          }

          if (attempt === maxRetries) throw err;
          this.stageText = `分片 #${chunkIdx + 1} 重试中 (${attempt + 1}/${maxRetries})...`;
          renderActiveUploads();
          await new Promise((r) => setTimeout(r, 500 * (attempt + 1)));
        }
      }
    }

    async _uploadChunkFetch(chunkIdx, attempt = 0) {
      const start = chunkIdx * this.chunkSize;
      const end = Math.min(this.file.size, start + this.chunkSize);
      const expectedBytes = Math.max(0, end - start);
      const sliceBlob = this.file.slice(start, end);

      if (this.status !== "uploading") {
        throw new Error("已暂停");
      }

      // Raw Blob body: the browser streams the slice from disk (no FormData encoding),
      // and the host writes it straight into the destination file.
      await new Promise((resolve, reject) => {
        const xhr = new XMLHttpRequest();
        let idleTimer = null;
        let timedOut = false;
        const armTimer = (ms) => {
          clearTimeout(idleTimer);
          idleTimer = setTimeout(() => {
            timedOut = true;
            xhr.abort();
          }, ms);
        };
        const abortHandle = () => xhr.abort();
        const cleanup = () => {
          clearTimeout(idleTimer);
          this.controllers.delete(abortHandle);
        };
        this.controllers.add(abortHandle);

        xhr.open("PUT", `/api/uploads/${this.uploadId}/chunk/${chunkIdx}`);
        xhr.setRequestHeader("Content-Type", "application/octet-stream");
        xhr.upload.onprogress = (ev) => {
          if (ev.lengthComputable) {
            const loaded = Math.min(expectedBytes, ev.loaded);
            this.inFlightBytes.set(chunkIdx, loaded);
            throttledRenderUploads();
            if (loaded >= expectedBytes) {
              armTimer(CHUNK_SERVER_COMMIT_TIMEOUT_MS);
            } else {
              armTimer(CHUNK_PROGRESS_STALL_TIMEOUT_MS);
            }
          } else {
            armTimer(CHUNK_PROGRESS_STALL_TIMEOUT_MS);
          }
        };
        xhr.onload = () => {
          cleanup();
          let data = {};
          try {
            data = JSON.parse(xhr.responseText || "{}");
          } catch (_) {}
          if (xhr.status >= 200 && xhr.status < 300) {
            resolve();
          } else {
            reject(new Error(data.error || `分片 #${chunkIdx + 1} 上传失败 (${xhr.status})`));
          }
        };
        xhr.onerror = () => {
          cleanup();
          reject(new Error(`分片 #${chunkIdx + 1} 网络中断`));
        };
        xhr.onabort = () => {
          cleanup();
          if (this.status !== "uploading") reject(new Error("已暂停"));
          else reject(new Error(timedOut ? `分片 #${chunkIdx + 1} 响应超时` : "已取消"));
        };
        armTimer(CHUNK_CONNECT_TIMEOUT_MS);
        xhr.send(sliceBlob);
      });
    }

    pause() {
      if (this.status !== "uploading" && this.status !== "preparing" && this.status !== "queued") return;
      this.status = "paused";
      for (const abortFn of this.controllers) abortFn();
      this.controllers.clear();
      this.inFlightBytes.clear();
      renderActiveUploads();
      loadFiles();
      pumpUploadQueue();
    }

    resume() {
      if (this.status !== "paused" && this.status !== "error") return;
      clearAlert();
      this.status = "queued";
      renderActiveUploads();
      pumpUploadQueue();
    }

    async cancel() {
      this.status = "cancelled";
      for (const abortFn of this.controllers) abortFn();
      this.controllers.clear();
      this.inFlightBytes.clear();
      this._releaseSourceInput();
      if (this.uploadId) {
        fetch(`/api/uploads/${this.uploadId}`, { method: "DELETE" }).catch(() => {});
      }
      state.activeTasks.delete(this.key);
      renderActiveUploads();
      loadFiles();
      pumpUploadQueue();
    }
  }

  let uploadRenderTimer = null;
  function throttledRenderUploads() {
    if (uploadRenderTimer) return;
    uploadRenderTimer = setTimeout(() => {
      uploadRenderTimer = null;
      renderActiveUploads();
    }, 120);
  }

  function pumpUploadQueue() {
    for (const task of state.activeTasks.values()) {
      if (task.status === "preparing" || task.status === "uploading" || task.status === "merging") {
        return;
      }
    }
    for (const task of state.activeTasks.values()) {
      if (task.status === "queued") {
        task.start();
        return;
      }
    }
  }

  function parkSourceFileInput(inp) {
    if (!inp) return null;
    inp.removeAttribute("id");
    inp.className = "parked-file-input";
    inp.tabIndex = -1;
    inp.setAttribute("aria-hidden", "true");
    document.body.appendChild(inp);
    return inp;
  }

  function mountDropzoneFileInput() {
    if (!el.fileDropzone) return;
    let inp = el.fileDropzone.querySelector(".dropzone-file-input");
    if (!inp) {
      inp = document.createElement("input");
      inp.id = "fileInput";
      inp.type = "file";
      inp.multiple = true;
      inp.className = "dropzone-file-input";
      inp.setAttribute("aria-label", "点击或拖拽选择文件上传");
      el.fileDropzone.prepend(inp);
    }
    el.fileInput = inp;
    inp.addEventListener(
      "change",
      () => {
        if (inp.files && inp.files.length) {
          const parked = parkSourceFileInput(inp);
          mountDropzoneFileInput();
          enqueueFiles(parked.files, parked);
        }
      },
      { once: true }
    );
  }

  function enqueueFiles(fileList, sourceInput = null) {
    const files = Array.from(fileList || []);
    if (!files.length) {
      if (sourceInput) {
        try {
          sourceInput.remove();
        } catch (_) {}
      }
      return;
    }
    for (let i = 0; i < files.length; i++) {
      // Attach sourceInput to the last task so it stays alive until upload completes on iOS Safari
      const task = new UploadTask(files[i], i === files.length - 1 ? sourceInput : null);
      state.activeTasks.set(task.key, task);
    }
    renderActiveUploads();
    toast(files.length === 1 ? `开始准备上传：${files[0].name}` : `已加入上传队列（共 ${files.length} 个文件）`);
    if (el.activeUploadsSection && IS_MOBILE) {
      try {
        el.activeUploadsSection.scrollIntoView({ behavior: "smooth", block: "nearest" });
      } catch (_) {}
    }
    pumpUploadQueue();
  }

  function renderActiveUploads() {
    const tasks = Array.from(state.activeTasks.values());
    el.activeUploadsSection.hidden = tasks.length === 0;
    el.activeUploadCount.textContent = String(tasks.length);
    if (tasks.length === 0) {
      el.activeUploadsList.innerHTML = "";
      return;
    }

    el.activeUploadsList.innerHTML = tasks
      .map((t) => {
        const pct = t.percent.toFixed(1);
        const speed = t.speedBytesPerSec;
        const remainingBytes = Math.max(0, t.file.size - t.completedBytes);
        const eta = speed > 0 ? formatDuration(remainingBytes / speed) : "--";

        let badgeText = "传输中";
        let badgeCls = "";
        let barCls = "";
        if (t.status === "queued") {
          badgeText = "排队等待中";
          badgeCls = "paused";
        } else if (t.status === "preparing") badgeText = "校验分片";
        else if (t.status === "uploading" && t.resumed) {
          badgeText = `断点续传 · 已跳过 ${formatBytes(t.resumedBytes)}`;
          badgeCls = "resumed";
        } else if (t.status === "paused") {
          badgeText = "已暂停";
          badgeCls = "paused";
          barCls = "paused";
        } else if (t.status === "merging") {
          badgeText = "正在合并文件";
        } else if (t.status === "done") {
          badgeText = "完成";
          badgeCls = "resumed";
          barCls = "done";
        } else if (t.status === "error") {
          badgeText = "传输中断";
          badgeCls = "error";
          barCls = "paused";
        }

        const ctrlBtn =
          t.status === "uploading" || t.status === "preparing" || t.status === "queued"
            ? `<button type="button" class="action-btn" data-upload-action="pause" data-key="${escapeHtml(t.key)}">暂停</button>`
            : t.status === "paused" || t.status === "error"
            ? `<button type="button" class="action-btn copy-primary" data-upload-action="resume" data-key="${escapeHtml(t.key)}">继续传输</button>`
            : "";

        return `
          <div class="upload-card">
            <div class="upload-top">
              <span class="upload-name" title="${escapeHtml(t.file.name)}">${escapeHtml(t.file.name)}</span>
              <span class="upload-status-badge ${badgeCls}">${badgeText}</span>
            </div>
            <div class="progress-track" role="progressbar" aria-valuenow="${Math.round(t.percent)}" aria-valuemin="0" aria-valuemax="100">
              <div class="progress-fill ${barCls}" style="width:${pct}%"></div>
            </div>
            <div class="upload-bottom">
              <div class="upload-stats">
                ${pct}% · ${formatBytes(t.completedBytes)} / ${formatBytes(t.file.size)} · ${t.uploadedSet.size}/${t.totalChunks} 片${
                  t.status === "uploading" && speed > 0 ? ` · ${formatBytes(speed)}/s · 剩 ${eta}` : ""
                }${t.stageText ? ` · ${escapeHtml(t.stageText)}` : ""}
              </div>
              <div class="upload-controls">
                ${ctrlBtn}
                ${
                  t.status !== "done" && t.status !== "merging"
                    ? `<button type="button" class="action-btn danger" data-upload-action="cancel" data-key="${escapeHtml(t.key)}">取消</button>`
                    : ""
                }
              </div>
            </div>
          </div>
        `;
      })
      .join("");
  }

  function renderPendingUploads() {
    // Filter out sessions currently active in this tab
    const activeIds = new Set(Array.from(state.activeTasks.values()).map((t) => t.uploadId).filter(Boolean));
    const list = state.pendingUploads.filter((p) => !activeIds.has(p.upload_id) && p.uploaded_chunks > 0);
    el.pendingUploadsSection.hidden = list.length === 0;
    if (list.length === 0) {
      el.pendingUploadsList.innerHTML = "";
      return;
    }

    el.pendingUploadsList.innerHTML = list
      .map((p) => {
        const pct = p.total_size > 0 ? ((p.uploaded_bytes / p.total_size) * 100).toFixed(1) : "0";
        return `
          <div class="upload-card">
            <div class="upload-top">
              <span class="upload-name" title="${escapeHtml(p.filename)}">${escapeHtml(p.filename)}</span>
              <span class="upload-status-badge paused">已传 ${pct}%</span>
            </div>
            <div class="upload-bottom">
              <div class="upload-stats">${formatBytes(p.uploaded_bytes)} / ${formatBytes(p.total_size)} (${p.uploaded_chunks}/${p.total_chunks} 片)</div>
              <div class="upload-controls">
                <label class="action-btn copy-primary file-picker-label">
                  <input type="file" multiple class="inline-file-input" data-pending-file-input="1" aria-label="选择原文件续传">
                  <span>选原文件续传</span>
                </label>
                <button type="button" class="action-btn danger" data-pending-action="discard" data-id="${escapeHtml(p.upload_id)}">清理</button>
              </div>
            </div>
          </div>
        `;
      })
      .join("");
  }

  // ==================== Shared Files Rendering ====================
  function upsertFile(file) {
    const idx = state.files.findIndex((f) => f.id === file.id);
    if (idx !== -1) state.files.splice(idx, 1);
    state.files.unshift(file);
    renderFiles();
  }

  function updateBatchBar() {
    const count = state.selectedFileIds.size;
    el.batchBar.hidden = count === 0;
    el.batchCountText.textContent = `已选 ${count} 个文件`;
  }

  function renderFiles() {
    el.fileCountBadge.textContent = String(state.files.length);
    el.mobileFileCount.textContent = String(state.files.length);

    // Prune stale selections
    const validIds = new Set(state.files.map((f) => f.id));
    for (const id of Array.from(state.selectedFileIds)) {
      if (!validIds.has(id)) state.selectedFileIds.delete(id);
    }
    updateBatchBar();

    if (state.files.length === 0) {
      el.fileList.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon" aria-hidden="true">
            <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
              <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/>
            </svg>
          </div>
          <p class="empty-title">暂无共享文件</p>
          <p class="empty-desc">拖入压缩包、安装包或任意大文件，即可在 Windows 与 Mac 之间高速互传</p>
        </div>
      `;
      return;
    }

    el.fileList.innerHTML = state.files
      .map((f) => {
        const badge = classifyFile(f.original_name);
        const checked = state.selectedFileIds.has(f.id) ? "checked" : "";
        return `
          <div class="file-row" data-file-id="${escapeHtml(f.id)}">
            <input type="checkbox" class="file-checkbox" data-file-select="${escapeHtml(f.id)}" ${checked} aria-label="选择 ${escapeHtml(f.original_name)}">
            <div class="file-badge ${badge.cls}" aria-hidden="true">${escapeHtml(badge.label)}</div>
            <div class="file-info">
              <div class="file-name" title="${escapeHtml(f.original_name)}">${escapeHtml(f.original_name)}</div>
              <div class="file-meta">
                <span class="file-size">${formatBytes(f.size)}</span>
                <span>${escapeHtml(f.source || "浏览器")}</span>
                <span>${formatRelativeTime(f.created_at)}</span>
              </div>
            </div>
            <div class="file-actions">
              <a href="${escapeHtml(f.download_url)}" class="action-btn copy-primary" download="${escapeHtml(f.original_name)}" title="支持断点续传下载">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/>
                  <polyline points="7 10 12 15 17 10"/>
                  <line x1="12" y1="15" x2="12" y2="3"/>
                </svg>
                <span>下载</span>
              </a>
              <button type="button" class="action-btn danger" data-file-action="delete" data-id="${escapeHtml(f.id)}" aria-label="删除文件" title="删除">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <polyline points="3 6 5 6 21 6"/>
                  <path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/>
                </svg>
              </button>
            </div>
          </div>
        `;
      })
      .join("");
  }

  // ==================== QR Modal & Lightbox ====================
  function renderQrModal() {
    if (!state.info) return;
    const urls = state.info.urls || [];
    const ts = state.info.tailscale || {};
    if (!state.activeUrl && urls.length) state.activeUrl = urls[0].url;

    el.qrBox.innerHTML = window.LanQRCode ? window.LanQRCode.toSVG(state.activeUrl) : "";
    const lanItems = [];
    urls.forEach((u) => {
      lanItems.push({
        url: u.url,
        sub: `局域网 HTTP · ${u.adapter}`,
        tag: "标准直连",
        secure: false,
      });
      if (u.https_url) {
        lanItems.push({
          url: u.https_url,
          sub: `局域网 HTTPS 加密 · ${u.adapter}（支持手机麦克风语音操控）`,
          tag: "语音智控推荐",
          secure: true,
        });
      }
    });
    const caHintHtml = state.info.ca_cert_url
      ? `<div style="margin-top:8px;text-align:center;">
           <a href="${escapeHtml(state.info.ca_cert_url)}" style="font-size:12px;font-weight:600;color:var(--color-primary);text-decoration:none;">
             下载 iOS / Mac 信任根证书（消除 HTTPS 自签证书提示）
           </a>
         </div>`
      : "";
    el.urlOptionsList.innerHTML =
      lanItems
        .map(
          (u) => `
          <button type="button" class="url-option ${u.url === state.activeUrl ? "active" : ""}" data-select-url="${escapeHtml(u.url)}">
            <div>
              <div class="url-option-main">${escapeHtml(u.url)}</div>
              <div class="url-option-sub">${escapeHtml(u.sub)}</div>
            </div>
            <span style="font-size:12px;font-weight:600;white-space:nowrap;flex-shrink:0;color:${u.secure ? "var(--color-emerald)" : "var(--color-primary)"};">${escapeHtml(u.tag)}</span>
          </button>
        `
        )
        .join("") + caHintHtml;

    if (!el.tailscaleModalBox) return;

    if (ts.state === "running" && ts.url) {
      const tsUrls = [{ url: ts.url, sub: "Tailscale P2P 异地直连 IP (HTTP)" }];
      if (ts.https_url) {
        tsUrls.push({ url: ts.https_url, sub: "Tailscale HTTPS 加密直连（外网语音智控推荐）" });
      }
      if (ts.magic_url) {
        tsUrls.push({ url: ts.magic_url, sub: "Tailscale MagicDNS 域名" });
      }
      if (ts.https_magic_url) {
        tsUrls.push({ url: ts.https_magic_url, sub: "Tailscale MagicDNS HTTPS 域名" });
      }
      el.tailscaleModalBox.innerHTML = `
        <div class="ts-section-hdr">
          <span class="ts-section-title">外网异地直连 (Tailscale)</span>
          <span class="ts-badge ok">P2P 已连通</span>
        </div>
        <div class="url-list">
          ${tsUrls
            .map(
              (tu) => `
                <button type="button" class="url-option ${tu.url === state.activeUrl ? "active" : ""}" data-select-url="${escapeHtml(tu.url)}">
                  <div>
                    <div class="url-option-main">${escapeHtml(tu.url)}</div>
                    <div class="url-option-sub">${escapeHtml(tu.sub)}</div>
                  </div>
                  <span style="font-size:12px;font-weight:600;color:var(--color-primary);">扫码 / 复制</span>
                </button>
              `
            )
            .join("")}
        </div>
      `;
    } else {
      const isInstalled = Boolean(ts.installed);
      const badgeCls = isInstalled ? "warn" : "";
      const badgeTxt = isInstalled ? "待登录连接" : "未开启";
      const descTxt = isInstalled
        ? "检测到宿主机已安装 Tailscale，在电脑与手机端登录同一账号连接后，即可在外网 5G 下 P2P 满速直连。"
        : "在电脑和手机/iPad 安装免费开源的 Tailscale 登录同一账号，即可生成 100.x.x.x 外网 P2P 直连地址（无需公网 IP，不限速）。";
      el.tailscaleModalBox.innerHTML = `
        <div class="ts-section-hdr">
          <span class="ts-section-title">外网异地直连 (Tailscale P2P)</span>
          <span class="ts-badge ${badgeCls}">${badgeTxt}</span>
        </div>
        <div class="ts-guide-card">
          <p class="ts-guide-desc">${descTxt}</p>
          <div class="ts-guide-actions">
            <a href="https://tailscale.com/download" target="_blank" rel="noopener noreferrer" class="btn btn-primary" style="text-decoration:none;min-height:32px;padding:4px 12px;font-size:12.5px;">下载 Tailscale</a>
            <button id="refreshTsBtn" type="button" class="btn btn-secondary" style="min-height:32px;padding:4px 12px;font-size:12.5px;">刷新检测</button>
          </div>
        </div>
      `;
      const refreshBtn = document.getElementById("refreshTsBtn");
      if (refreshBtn) {
        refreshBtn.addEventListener("click", async () => {
          refreshBtn.disabled = true;
          refreshBtn.textContent = "检测中...";
          try {
            const freshTs = await apiJson("/api/tailscale");
            state.info.tailscale = freshTs;
            renderQrModal();
            toast(freshTs.state === "running" ? `已识别外网地址 ${freshTs.url}` : "暂未检测到 Tailscale 在线连接");
          } catch (_) {
            refreshBtn.disabled = false;
            refreshBtn.textContent = "刷新检测";
          }
        });
      }
    }
  }

  async function openQrModal() {
    renderQrModal();
    el.qrModal.hidden = false;
    try {
      const freshTs = await apiJson("/api/tailscale");
      if (state.info) {
        state.info.tailscale = freshTs;
        if (!el.qrModal.hidden) renderQrModal();
      }
    } catch (_) {}
  }

  function closeQrModal() {
    el.qrModal.hidden = true;
  }

  const viewer = {
    scale: 1,
    tx: 0,
    ty: 0,
    minScale: 0.25,
    maxScale: 6,
    dragging: false,
    startX: 0,
    startY: 0,
    startTx: 0,
    startTy: 0,
    pinchStartDist: 0,
    pinchStartScale: 1,
  };

  function applyLightboxTransform() {
    el.lightboxImg.style.transform = `translate3d(${viewer.tx}px, ${viewer.ty}px, 0) scale(${viewer.scale})`;
    el.zoomResetBtn.textContent = `${Math.round(viewer.scale * 100)}%`;
    el.lightboxStage.classList.toggle("is-zoomed", viewer.scale > 1.01);
  }

  function resetLightboxView() {
    viewer.scale = 1;
    viewer.tx = 0;
    viewer.ty = 0;
    applyLightboxTransform();
  }

  function setLightboxScale(nextScale, pivotClientX = null, pivotClientY = null) {
    const clamped = Math.max(viewer.minScale, Math.min(viewer.maxScale, nextScale));
    if (clamped === viewer.scale) return;

    if (pivotClientX !== null && pivotClientY !== null) {
      const rect = el.lightboxStage.getBoundingClientRect();
      const cx = pivotClientX - (rect.left + rect.width / 2);
      const cy = pivotClientY - (rect.top + rect.height / 2);
      const ratio = clamped / viewer.scale;
      viewer.tx = cx - (cx - viewer.tx) * ratio;
      viewer.ty = cy - (cy - viewer.ty) * ratio;
    }

    viewer.scale = clamped;
    if (viewer.scale <= 1.01) {
      viewer.tx = 0;
      viewer.ty = 0;
    }
    applyLightboxTransform();
  }

  function zoomToActualPixels() {
    const natW = el.lightboxImg.naturalWidth;
    const natH = el.lightboxImg.naturalHeight;
    const baseW = el.lightboxImg.clientWidth;
    const baseH = el.lightboxImg.clientHeight;
    if (!natW || !baseW) return;
    const actualScale = Math.max(natW / baseW, natH / baseH);
    viewer.tx = 0;
    viewer.ty = 0;
    viewer.scale = Math.max(viewer.minScale, Math.min(viewer.maxScale, actualScale));
    applyLightboxTransform();
  }

  function openLightbox(url, title) {
    el.lightboxImg.src = url;
    el.lightboxTitle.textContent = title || "图片预览";
    el.lightboxDownload.href = url;
    el.lightboxModal.hidden = false;
    resetLightboxView();
  }

  function closeLightbox() {
    el.lightboxModal.hidden = true;
    el.lightboxImg.src = "";
    viewer.dragging = false;
    el.lightboxStage.classList.remove("is-dragging");
  }

  // ==================== Mobile Tab Switching ====================
  function setMobileTab(tab) {
    state.activeMobileTab = tab;
    const isClip = tab === "clipboard";
    const isFiles = tab === "files";
    const isRemote = tab === "remote";

    if (el.tabClipboard) {
      el.tabClipboard.classList.toggle("active", isClip);
      el.tabClipboard.setAttribute("aria-selected", String(isClip));
    }
    if (el.tabFiles) {
      el.tabFiles.classList.toggle("active", isFiles);
      el.tabFiles.setAttribute("aria-selected", String(isFiles));
    }
    if (el.tabRemote) {
      el.tabRemote.classList.toggle("active", isRemote);
      el.tabRemote.setAttribute("aria-selected", String(isRemote));
    }

    if (window.LanBridgeRemote) {
      window.LanBridgeRemote.setActive(isRemote);
    }

    if (!isRemote) {
      el.clipboardPane.setAttribute("data-mobile-hidden", String(!isClip));
      el.filesPane.setAttribute("data-mobile-hidden", String(!isFiles));
    }
  }

  // ==================== Resilient SSE Auto-Reconnect & Catch-up Sync ====================
  const sseState = {
    es: null,
    connected: false,
    everConnected: false,
    retryTimer: null,
    retryDelay: 1500,
    lastActivityAt: Date.now(),
    syncingCatchup: false,
  };

  function setConnectionUI(isOnline, label) {
    sseState.connected = isOnline;
    el.liveStatus.classList.toggle("disconnected", !isOnline);
    el.liveStatusText.textContent = label || (isOnline ? activeSyncLabel() : "已断开，正在重连...");
  }

  async function syncAllAfterReconnect(showToast) {
    if (sseState.syncingCatchup) return;
    sseState.syncingCatchup = true;
    try {
      await Promise.all([loadInfo(), loadClips(), loadFiles()]);
      if (showToast) {
        toast("服务已重新连接，内容已自动同步");
      }
    } finally {
      sseState.syncingCatchup = false;
    }
  }

  function closeCurrentSSE() {
    if (sseState.es) {
      try {
        sseState.es.close();
      } catch (_) {}
      sseState.es = null;
    }
  }

  function scheduleReconnect(immediate = false) {
    if (sseState.retryTimer) {
      if (!immediate) return;
      clearTimeout(sseState.retryTimer);
      sseState.retryTimer = null;
    }
    const wait = immediate ? 200 : sseState.retryDelay;
    sseState.retryDelay = Math.min(sseState.retryDelay + 1000, 4000);
    sseState.retryTimer = setTimeout(() => {
      sseState.retryTimer = null;
      connectSSE();
    }, wait);
  }

  function connectSSE() {
    closeCurrentSSE();
    const es = new EventSource("/api/events");
    sseState.es = es;
    sseState.lastActivityAt = Date.now();

    const markConnected = () => {
      const wasDisconnected = sseState.everConnected && !sseState.connected;
      sseState.everConnected = true;
      sseState.retryDelay = 1500;
      sseState.lastActivityAt = Date.now();
      setConnectionUI(true, "实时同步中");
      clearAlert();
      if (wasDisconnected) {
        syncAllAfterReconnect(true);
        window.LanBridgeAI?.refreshTask();
        if (window.LanBridgeRemote && typeof window.LanBridgeRemote.onHostAlive === "function") {
          window.LanBridgeRemote.onHostAlive();
        }
      }
    };

    es.addEventListener("connected", markConnected);
    es.onopen = markConnected;

    es.addEventListener("ping", () => {
      sseState.lastActivityAt = Date.now();
      if (!sseState.connected) markConnected();
    });

    es.onerror = () => {
      if (sseState.es !== es) return;
      closeCurrentSSE();
      setConnectionUI(false, "服务已断开，正在自动重连...");
      scheduleReconnect(false);
    };

    es.addEventListener("clipboard_added", (e) => {
      sseState.lastActivityAt = Date.now();
      try {
        upsertClip(JSON.parse(e.data), true);
      } catch (_) {}
    });

    es.addEventListener("clipboard_updated", (e) => {
      sseState.lastActivityAt = Date.now();
      try {
        upsertClip(JSON.parse(e.data), false);
      } catch (_) {}
    });

    es.addEventListener("clipboard_deleted", (e) => {
      sseState.lastActivityAt = Date.now();
      try {
        const { id } = JSON.parse(e.data);
        state.clips = state.clips.filter((c) => c.id !== id);
        renderClips();
      } catch (_) {}
    });

    es.addEventListener("clipboard_cleared", () => {
      sseState.lastActivityAt = Date.now();
      loadClips();
    });

    es.addEventListener("file_added", (e) => {
      sseState.lastActivityAt = Date.now();
      try {
        upsertFile(JSON.parse(e.data));
      } catch (_) {}
    });

    es.addEventListener("file_deleted", (e) => {
      sseState.lastActivityAt = Date.now();
      try {
        const { id } = JSON.parse(e.data);
        state.files = state.files.filter((f) => f.id !== id);
        state.selectedFileIds.delete(id);
        renderFiles();
      } catch (_) {}
    });

    es.addEventListener("settings_updated", (e) => {
      sseState.lastActivityAt = Date.now();
      try {
        if (state.info) state.info.settings = JSON.parse(e.data);
        if (window.LanBridgeRemote && window.LanBridgeRemote.isActive()) {
          window.LanBridgeRemote.refreshStatus();
        }
      } catch (_) {}
    });

    es.addEventListener("tailscale_updated", (e) => {
      sseState.lastActivityAt = Date.now();
      try {
        if (state.info) {
          state.info.tailscale = JSON.parse(e.data);
          if (!el.qrModal.hidden) renderQrModal();
        }
      } catch (_) {}
    });

    es.addEventListener("ai_task_update", () => {
      sseState.lastActivityAt = Date.now();
      window.LanBridgeAI?.refreshTask();
      window.LanBridgeSchedules?.onUpdated();
    });

    es.addEventListener("ai_schedules_updated", () => {
      sseState.lastActivityAt = Date.now();
      window.LanBridgeSchedules?.onUpdated();
    });

    es.addEventListener("ai_config_updated", (e) => {
      sseState.lastActivityAt = Date.now();
      try {
        if (window.LanBridgeAI && typeof window.LanBridgeAI.onConfigEvent === "function") {
          window.LanBridgeAI.onConfigEvent(JSON.parse(e.data));
        }
      } catch (_) {}
    });
  }

  // Watchdog: detect silent dead sockets (e.g. Windows reboot / Safari sleep) & reconnect automatically
  setInterval(() => {
    if (document.visibilityState === "hidden") return;
    if (sseState.connected && Date.now() - sseState.lastActivityAt > 24000) {
      closeCurrentSSE();
      setConnectionUI(false, "连接超时，正在自动重连...");
      scheduleReconnect(true);
    } else if (!sseState.connected && !sseState.retryTimer && !sseState.es) {
      scheduleReconnect(true);
    }
  }, 5000);

  // Instant recovery when switching back to tab, waking Mac, or rejoining Wi-Fi
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") {
      if (!sseState.connected || Date.now() - sseState.lastActivityAt > 18000) {
        closeCurrentSSE();
        scheduleReconnect(true);
      } else {
        syncAllAfterReconnect(false);
      }
    }
  });

  window.addEventListener("online", () => {
    closeCurrentSSE();
    setConnectionUI(false, "网络已恢复，正在重连...");
    scheduleReconnect(true);
  });

  // ==================== Event Bindings ====================
  function bindEvents() {
    el.alertDismissBtn.addEventListener("click", clearAlert);

    el.copyUrlBtn.addEventListener("click", async () => {
      const ok = await copyToBrowserClipboard(el.lanUrlText.textContent.trim());
      toast(ok ? "已复制局域网访问地址" : "复制失败，请手动选中地址复制");
    });

    el.openQrBtn.addEventListener("click", openQrModal);
    if (el.lockSessionBtn) {
      el.lockSessionBtn.addEventListener("click", async () => {
        el.lockSessionBtn.disabled = true;
        try {
          await fetch("/api/auth/logout", { method: "POST", credentials: "same-origin" });
        } catch (_) {}
        window.location.reload();
      });
    }
    el.closeQrModalBtn.addEventListener("click", closeQrModal);
    el.qrModal.addEventListener("click", (e) => {
      if (e.target === el.qrModal) closeQrModal();
    });

    function handleUrlSelectClick(e) {
      const btn = e.target.closest("[data-select-url]");
      if (!btn) return;
      const url = btn.getAttribute("data-select-url");
      state.activeUrl = url;
      el.lanUrlText.textContent = url;
      renderQrModal();
      copyToBrowserClipboard(url).then((ok) => {
        toast(ok ? `已复制 ${url}` : "已切换二维码地址");
      });
    }

    el.urlOptionsList.addEventListener("click", handleUrlSelectClick);
    if (el.tailscaleModalBox) {
      el.tailscaleModalBox.addEventListener("click", handleUrlSelectClick);
    }

    el.closeLightboxBtn.addEventListener("click", closeLightbox);
    el.lightboxModal.addEventListener("click", (e) => {
      if (e.target === el.lightboxModal) closeLightbox();
    });

    // Lightbox zoom & pan controls (guarded against stale cached HTML)
    if (el.zoomInBtn) el.zoomInBtn.addEventListener("click", () => setLightboxScale(viewer.scale * 1.25));
    if (el.zoomOutBtn) el.zoomOutBtn.addEventListener("click", () => setLightboxScale(viewer.scale / 1.25));
    if (el.zoomResetBtn) el.zoomResetBtn.addEventListener("click", resetLightboxView);
    if (el.zoomFitBtn) el.zoomFitBtn.addEventListener("click", resetLightboxView);
    if (el.zoomActualBtn) el.zoomActualBtn.addEventListener("click", zoomToActualPixels);

    if (el.lightboxStage) {
      el.lightboxStage.addEventListener(
        "wheel",
        (e) => {
          e.preventDefault();
          const factor = e.deltaY < 0 ? 1.15 : 1 / 1.15;
          setLightboxScale(viewer.scale * factor, e.clientX, e.clientY);
        },
        { passive: false }
      );

      el.lightboxStage.addEventListener("dblclick", (e) => {
        if (viewer.scale > 1.05) {
          resetLightboxView();
        } else {
          setLightboxScale(2.2, e.clientX, e.clientY);
        }
      });

      el.lightboxStage.addEventListener("pointerdown", (e) => {
        if (e.button !== 0 || viewer.scale <= 1.01) return;
        viewer.dragging = true;
        viewer.startX = e.clientX;
        viewer.startY = e.clientY;
        viewer.startTx = viewer.tx;
        viewer.startTy = viewer.ty;
        el.lightboxStage.classList.add("is-dragging");
        try {
          el.lightboxStage.setPointerCapture(e.pointerId);
        } catch (_) {}
      });

      el.lightboxStage.addEventListener("pointermove", (e) => {
        if (!viewer.dragging) return;
        viewer.tx = viewer.startTx + (e.clientX - viewer.startX);
        viewer.ty = viewer.startTy + (e.clientY - viewer.startY);
        applyLightboxTransform();
      });

      const endDrag = () => {
        if (!viewer.dragging) return;
        viewer.dragging = false;
        el.lightboxStage.classList.remove("is-dragging");
      };
      el.lightboxStage.addEventListener("pointerup", endDrag);
      el.lightboxStage.addEventListener("pointercancel", endDrag);

      // Touch pinch-to-zoom on iPhone / iPad
      el.lightboxStage.addEventListener(
        "touchstart",
        (e) => {
          if (e.touches.length === 2) {
            const dx = e.touches[0].clientX - e.touches[1].clientX;
            const dy = e.touches[0].clientY - e.touches[1].clientY;
            viewer.pinchStartDist = Math.hypot(dx, dy);
            viewer.pinchStartScale = viewer.scale;
          }
        },
        { passive: true }
      );

      el.lightboxStage.addEventListener(
        "touchmove",
        (e) => {
          if (e.touches.length === 2 && viewer.pinchStartDist > 0) {
            e.preventDefault();
            const dx = e.touches[0].clientX - e.touches[1].clientX;
            const dy = e.touches[0].clientY - e.touches[1].clientY;
            const dist = Math.hypot(dx, dy);
            const midX = (e.touches[0].clientX + e.touches[1].clientX) / 2;
            const midY = (e.touches[0].clientY + e.touches[1].clientY) / 2;
            setLightboxScale(viewer.pinchStartScale * (dist / viewer.pinchStartDist), midX, midY);
          }
        },
        { passive: false }
      );
    }

    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        closeQrModal();
        closeLightbox();
        return;
      }
      if (!el.lightboxModal.hidden) {
        if (e.key === "+" || e.key === "=") {
          e.preventDefault();
          setLightboxScale(viewer.scale * 1.25);
        } else if (e.key === "-" || e.key === "_") {
          e.preventDefault();
          setLightboxScale(viewer.scale / 1.25);
        } else if (e.key === "0") {
          e.preventDefault();
          resetLightboxView();
        } else if (e.key === "1") {
          e.preventDefault();
          zoomToActualPixels();
        }
      }
    });

    // Mobile tabs
    el.tabClipboard.addEventListener("click", () => setMobileTab("clipboard"));
    el.tabFiles.addEventListener("click", () => setMobileTab("files"));
    if (el.tabRemote) {
      el.tabRemote.addEventListener("click", () => setMobileTab("remote"));
    }

    // Composer events
    el.sendClipBtn.addEventListener("click", sendComposer);
    el.composerInput.addEventListener("keydown", (e) => {
      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
        e.preventDefault();
        sendComposer();
      }
    });

    el.pasteImageFileInput.addEventListener("change", (e) => {
      const file = e.target.files && e.target.files[0];
      if (file) setPendingImage(file);
    });
    el.clearPreviewBtn.addEventListener("click", clearPendingImage);

    // Smart paste handler: pasting a screenshot in composer or anywhere on page captures it cleanly
    document.addEventListener("paste", (e) => {
      const activeTag = document.activeElement && document.activeElement.tagName;
      if (activeTag === "INPUT" && document.activeElement.type === "search") return;

      const items = e.clipboardData && e.clipboardData.items;
      if (!items) return;

      for (const item of items) {
        if (item.type && item.type.startsWith("image/")) {
          const file = item.getAsFile();
          if (file) {
            e.preventDefault();
            setPendingImage(file);
            toast("已捕获截图，点击「发送到剪贴板」即可同步");
            return;
          }
        }
      }

      // If user pressed Cmd+V outside textarea, focus textarea and let paste populate it
      if (document.activeElement !== el.composerInput) {
        const text = e.clipboardData.getData("text/plain");
        if (text) {
          e.preventDefault();
          el.composerInput.value = text;
          el.composerInput.focus();
          toast("已粘贴到输入框，按 Cmd/Ctrl+Enter 发送");
        }
      }
    });

    // Filter & search
    el.clipSearchInput.addEventListener("input", (e) => {
      state.search = e.target.value;
      renderClips();
    });

    document.querySelectorAll(".filter-pill").forEach((btn) => {
      btn.addEventListener("click", () => {
        document.querySelectorAll(".filter-pill").forEach((b) => b.classList.remove("active"));
        btn.classList.add("active");
        state.filter = btn.getAttribute("data-filter");
        renderClips();
      });
    });

    el.clearClipsBtn.addEventListener("click", async () => {
      if (!state.clips.length) return;
      if (!confirm("确定清空所有未置顶的剪贴板记录吗？（置顶记录会保留）")) return;
      try {
        const res = await apiJson("/api/clipboard/clear", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ include_pinned: false }),
        });
        await loadClips();
        toast(`已清空 ${res.deleted} 条记录`);
      } catch (err) {
        showAlert(`清空失败：${err.message}`);
      }
    });

    // Delegated clipboard list actions
    el.clipList.addEventListener("click", async (e) => {
      const previewEl = e.target.closest("[data-action='preview-img']");
      if (previewEl) {
        openLightbox(previewEl.getAttribute("data-url"), previewEl.getAttribute("data-title"));
        return;
      }

      const btn = e.target.closest("[data-action]");
      if (!btn) return;
      const action = btn.getAttribute("data-action");
      const id = Number(btn.getAttribute("data-id"));
      const item = state.clips.find((c) => c.id === id);

      if (action === "toggle-expand") {
        if (state.expandedClipIds.has(id)) state.expandedClipIds.delete(id);
        else state.expandedClipIds.add(id);
        renderClips();
        return;
      }

      if (action === "copy" && item) {
        const ok = await copyToBrowserClipboard(item.content);
        toast(ok ? "已复制到本机剪贴板" : "复制失败，请手动选中复制");
        return;
      }

      if (action === "sync-win") {
        try {
          await apiJson(`/api/clipboard/${id}/sync-windows`, { method: "POST" });
          toast("已写入 Windows 剪贴板，可直接按 Ctrl+V");
        } catch (err) {
          showAlert(err.message);
        }
        return;
      }

      if (action === "pin") {
        try {
          const res = await apiJson(`/api/clipboard/${id}/pin`, { method: "POST" });
          upsertClip(res.item, false);
        } catch (err) {
          showAlert(`置顶操作失败：${err.message}`);
        }
        return;
      }

      if (action === "delete") {
        try {
          await apiJson(`/api/clipboard/${id}`, { method: "DELETE" });
          state.clips = state.clips.filter((c) => c.id !== id);
          renderClips();
        } catch (err) {
          showAlert(`删除失败：${err.message}`);
        }
      }
    });

    // File upload interactions (native overlay <input type="file"> works in all browsers & WebViews)
    mountDropzoneFileInput();

    ["dragenter", "dragover"].forEach((evt) => {
      el.fileDropzone.addEventListener(evt, (e) => {
        e.preventDefault();
        el.fileDropzone.classList.add("dragover");
      });
    });

    ["dragleave", "drop"].forEach((evt) => {
      el.fileDropzone.addEventListener(evt, (e) => {
        e.preventDefault();
        el.fileDropzone.classList.remove("dragover");
      });
    });

    el.fileDropzone.addEventListener("drop", (e) => {
      if (e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files.length) {
        enqueueFiles(e.dataTransfer.files);
      }
    });

    // Active upload card buttons
    el.activeUploadsList.addEventListener("click", (e) => {
      const btn = e.target.closest("[data-upload-action]");
      if (!btn) return;
      const action = btn.getAttribute("data-upload-action");
      const key = btn.getAttribute("data-key");
      const task = state.activeTasks.get(key);
      if (!task) return;
      if (action === "pause") task.pause();
      else if (action === "resume") task.resume();
      else if (action === "cancel") task.cancel();
    });

    // Pending resumable upload buttons & native inline file input
    el.pendingUploadsList.addEventListener("change", (e) => {
      const inp = e.target.closest("[data-pending-file-input]");
      if (!inp || !inp.files || !inp.files.length) return;
      const parked = parkSourceFileInput(inp);
      renderPendingUploads();
      enqueueFiles(parked.files, parked);
    });

    el.pendingUploadsList.addEventListener("click", async (e) => {
      const btn = e.target.closest("[data-pending-action]");
      if (!btn) return;
      const action = btn.getAttribute("data-pending-action");
      if (action === "discard") {
        const uploadId = btn.getAttribute("data-id");
        try {
          await apiJson(`/api/uploads/${uploadId}`, { method: "DELETE" });
          state.pendingUploads = state.pendingUploads.filter((p) => p.upload_id !== uploadId);
          renderPendingUploads();
          toast("已清理未完成的分片缓存");
        } catch (err) {
          showAlert(`清理失败：${err.message}`);
        }
      }
    });

    // File list checkboxes & delete
    el.fileList.addEventListener("change", (e) => {
      const cb = e.target.closest("[data-file-select]");
      if (!cb) return;
      const id = cb.getAttribute("data-file-select");
      if (cb.checked) state.selectedFileIds.add(id);
      else state.selectedFileIds.delete(id);
      updateBatchBar();
    });

    el.fileList.addEventListener("click", async (e) => {
      const btn = e.target.closest("[data-file-action='delete']");
      if (!btn) return;
      const id = btn.getAttribute("data-id");
      try {
        await apiJson(`/api/files/${id}`, { method: "DELETE" });
        state.files = state.files.filter((f) => f.id !== id);
        state.selectedFileIds.delete(id);
        renderFiles();
        toast("文件已删除");
      } catch (err) {
        showAlert(`删除文件失败：${err.message}`);
      }
    });

    el.batchClearBtn.addEventListener("click", () => {
      state.selectedFileIds.clear();
      renderFiles();
    });

    el.batchZipBtn.addEventListener("click", async () => {
      const ids = Array.from(state.selectedFileIds);
      if (!ids.length) return;
      el.batchZipBtn.disabled = true;
      el.batchZipBtn.textContent = "正在打包...";
      try {
        const res = await fetch("/api/files/batch-zip", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ ids }),
        });
        if (!res.ok) {
          const data = await res.json().catch(() => ({}));
          throw new Error(data.error || "打包下载失败");
        }
        const blob = await res.blob();
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url;
        a.download = `lanbridge_${Date.now()}.zip`;
        document.body.appendChild(a);
        a.click();
        a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 5000);
        toast("已开始下载打包文件");
      } catch (err) {
        showAlert(err.message);
      } finally {
        el.batchZipBtn.disabled = false;
        el.batchZipBtn.textContent = "打包下载 (.zip)";
      }
    });

    // Periodic relative time refresh
    setInterval(() => {
      renderClips();
      renderFiles();
    }, 30000);
  }

  window.LanBridgeToast = toast;
  window.LanBridgeAppInfo = () => state.info;

  // ==================== Init ====================
  async function init() {
    setMobileTab("clipboard");
    bindEvents();
    await Promise.all([loadInfo(), loadClips(), loadFiles()]);
    connectSSE();
    if (window.location.hash === "#remote") {
      setMobileTab("remote");
      if (window.LanBridgeRemote) window.LanBridgeRemote.setActive(true);
    }
    if (window.LanBridgeAI && typeof window.LanBridgeAI.onAppReady === "function") {
      window.LanBridgeAI.onAppReady(state.info);
    }
  }

  init();
})();
