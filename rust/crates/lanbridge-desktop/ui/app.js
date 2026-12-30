(function () {
  const $ = (id) => document.getElementById(id);
  const tauri = window.__TAURI__;
  if (!tauri || !tauri.core || typeof tauri.core.invoke !== "function") {
    $("railStatus").textContent = "IPC 未就绪";
    $("liveDot").style.background = "#dc2626";
    return;
  }
  const { invoke } = tauri.core;

  let data = null;
  let pinVisible = false;
  let selectedBackend = "auto";
  let qrKind = "http";
  let toastTimer = null;

  const TAB_META = {
    overview: { title: "概览", sub: "局域网剪贴板、大文件续传与远程桌面已就绪" },
    remote: { title: "远程桌面", sub: "内置 Rust WebRTC H.264 引擎，低延迟直连" },
    ai: { title: "AI 操控", sub: "配置 OpenAI 兼容或 Anthropic 视觉模型（本机私密存储）" },
    settings: { title: "偏好设置", sub: "同步选项、全局截图热键与存储端口" },
  };

  function toast(msg) {
    const el = $("toastBadge");
    el.textContent = msg;
    el.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { el.hidden = true; }, 2800);
  }

  async function copyValue(text, label) {
    try {
      await invoke("copy_text", { text });
      toast(`已复制${label}`);
      return true;
    } catch (_) {
      try {
        await navigator.clipboard.writeText(text);
        toast(`已复制${label}`);
        return true;
      } catch (__) {
        const ta = document.createElement("textarea");
        ta.value = text;
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        const ok = document.execCommand("copy");
        ta.remove();
        toast(ok ? `已复制${label}` : "复制失败");
        return ok;
      }
    }
  }

  function switchTab(tab) {
    const meta = TAB_META[tab] || TAB_META.overview;
    $("pageTitle").textContent = meta.title;
    $("pageSub").textContent = meta.sub;
    document.querySelectorAll(".nav-item").forEach((btn) => {
      const on = btn.dataset.tab === tab;
      btn.classList.toggle("active", on);
      btn.setAttribute("aria-pressed", String(on));
    });
    $("paneOverview").hidden = tab !== "overview";
    $("paneRemote").hidden = tab !== "remote";
    $("paneAi").hidden = tab !== "ai";
    $("paneSettings").hidden = tab !== "settings";
  }

  function renderQr() {
    if (!data) return;
    const ts = data.tailscale || {};
    let url = data.primary_url;
    if (qrKind === "https") url = data.primary_https_url || "";
    if (qrKind === "ts") url = ts.url || "";
    document.querySelectorAll("#qrSeg button").forEach((b) => {
      b.classList.toggle("active", b.dataset.kind === qrKind);
    });
    if (!url) {
      $("qrSvgWrap").innerHTML = `<span class="muted-text">当前通道不可用</span>`;
      $("qrUrlText").textContent = "—";
      return;
    }
    $("qrSvgWrap").innerHTML = window.LanQRCode ? window.LanQRCode.toSVG(url) : "";
    $("qrUrlText").textContent = url;
  }

  function render() {
    if (!data) return;
    const s = data.settings || {};
    const rm = data.remote || {};
    const mons = Array.isArray(rm.monitors) ? rm.monitors : [];
    const ts = data.tailscale || {};

    $("lanUrl").textContent = data.primary_url;
    $("portPill").textContent = `HTTP ${data.port}`;
    $("railStatus").textContent = `运行中 · ${data.port}`;
    if (data.primary_https_url) {
      $("httpsPill").hidden = false;
      $("httpsPill").textContent = `HTTPS ${data.https_port}`;
    } else {
      $("httpsPill").hidden = true;
    }

    // Remote desktop overview + tab
    const rmOn = !!rm.enabled;
    $("remoteNavDot").classList.toggle("off", !rmOn);
    $("rmEnabledToggle").checked = rmOn;
    $("ovRemoteBadge").textContent = rmOn ? (rm.webrtc_available ? "WebRTC 就绪" : "启动中") : "已关闭";
    $("ovRemoteBadge").className = rmOn && rm.webrtc_available ? "pill pill-ok" : "pill pill-warn";
    if (mons.length > 0) {
      const m0 = mons[0];
      $("ovRemoteMeta").textContent = `${m0.w}×${m0.h} · ${m0.hz}Hz（${mons.length} 屏）`;
    } else {
      $("ovRemoteMeta").textContent = rmOn ? "等待显示器检测" : "已关闭远控";
    }
    $("ovRemoteEngine").textContent = `${rm.engine || "rust-webrtc-h264"} · ${rm.active_sessions || 0} 在线`;
    $("rmEngineText").textContent = rmOn
      ? `${rm.engine || "rust-webrtc-h264"} · 采集后端 ${rm.capture_backend || s.capture_backend || "auto"} · 当前 ${rm.active_sessions || 0} 个会话`
      : "已关闭远程桌面与 AI 操控";
    $("rmMonCount").textContent = `${mons.length} 屏`;
    $("rmMonList").innerHTML = mons
      .map(
        (m) => `
      <div class="mon-item">
        <div>
          <div class="mon-name">${m.name || `显示器 ${m.id + 1}`}</div>
          <div class="mon-spec">坐标 (${m.x}, ${m.y}) · ${m.w}×${m.h} · ${m.hz}Hz</div>
        </div>
        <span class="pill ${m.primary ? "pill-ok" : "pill-neutral"}">${m.primary ? "主屏" : "副屏"}</span>
      </div>`
      )
      .join("");

    // PIN
    $("pinValue").textContent = pinVisible ? (data.remote_pin || "无") : "••••";

    // Tailscale
    if (ts.state === "running") {
      $("tsDesc").textContent = `已连接 · ${ts.ip}`;
      $("tsUrl").hidden = false;
      $("tsUrl").textContent = ts.url || "";
    } else if (ts.state === "needs_login") {
      $("tsDesc").textContent = "已安装，等待登录";
      $("tsUrl").hidden = true;
    } else if (ts.state === "stopped") {
      $("tsDesc").textContent = "已安装，未运行";
      $("tsUrl").hidden = true;
    } else {
      $("tsDesc").textContent = "未安装";
      $("tsUrl").hidden = true;
    }

    // Save dir & Settings
    $("saveDirPreview").textContent = s.save_dir || "—";
    $("chkAutoSync").checked = !!s.auto_sync_to_windows;
    $("chkWatcher").checked = !!s.watcher_enabled;
    $("chkHotkey").checked = !!s.screenshot_hotkey_enabled;
    $("inputSaveDir").value = s.save_dir || "";
    $("inputPort").value = s.server_port || data.port;
    selectedBackend = s.capture_backend || "auto";
    document.querySelectorAll("#backendSeg button").forEach((b) => {
      const on = b.dataset.val === selectedBackend;
      b.classList.toggle("active", on);
      b.setAttribute("aria-pressed", String(on));
    });
    if (data.hotkey_ok === false && data.hotkey_error) {
      $("hotkeyStatusHint").textContent = data.hotkey_error;
      $("hotkeyStatusHint").style.color = "#dc2626";
    } else {
      $("hotkeyStatusHint").textContent = "含窗口吸附、矩形/椭圆/箭头/马赛克/序号/文字、OCR 与保存";
      $("hotkeyStatusHint").style.color = "";
    }

    // AI
    const aiLabel = data.ai_active_label || "未配置模型";
    $("ovAiLabel").textContent = aiLabel;
    const prof = (data.ai_config && data.ai_config.profiles && data.ai_config.profiles[0]) || {};
    $("aiProto").value = prof.protocol === "anthropic" ? "anthropic" : "openai_chat";
    $("aiTabProtoPill").textContent = prof.protocol === "anthropic" ? "Anthropic" : "OpenAI Compatible";
    $("aiBaseUrl").value = prof.base_url || "https://api.openai.com/v1";
    $("aiModel").value = prof.model || "gpt-4o-mini";
    $("aiKey").value = prof.api_key_masked || "";
    $("versionLabel").textContent = `LanBridge ${data.version}`;
  }

  async function savePartialSettings(patch, toastMsg) {
    try {
      data.settings = await invoke("update_settings", { payload: patch });
      data = await invoke("get_dashboard");
      render();
      if (toastMsg) toast(toastMsg);
    } catch (e) {
      toast(String(e));
    }
  }

  async function loadDashboard() {
    try {
      data = await invoke("get_dashboard");
      render();
    } catch (e) {
      $("railStatus").textContent = "加载失败";
      $("liveDot").style.background = "#dc2626";
      toast(String(e));
    }
  }

  // Nav bindings
  document.querySelectorAll(".nav-item").forEach((btn) => {
    btn.onclick = () => switchTab(btn.dataset.tab);
  });
  $("btnOpenRemoteFromOv").onclick = () => switchTab("remote");
  $("btnJumpAi").onclick = () => switchTab("ai");

  // Header & hero actions
  $("btnOpenWeb").onclick = () => data && invoke("open_browser", { url: data.primary_url });
  $("btnRmOpenWeb").onclick = () => data && invoke("open_browser", { url: `${data.primary_url}/#remote` });
  $("btnCopyUrl").onclick = async () => {
    if (!data) return;
    const ok = await copyValue(data.primary_url, "地址");
    if (ok) {
      $("copyUrlText").textContent = "已复制";
      setTimeout(() => { $("copyUrlText").textContent = "复制地址"; }, 1400);
    }
  };
  $("btnRailShot").onclick = () => invoke("trigger_screenshot").catch((e) => toast(String(e)));

  // QR modal
  function openQr() { qrKind = "http"; renderQr(); $("qrModal").hidden = false; }
  $("btnShowQr").onclick = openQr;
  $("btnRmQr").onclick = openQr;
  $("btnCloseQr").onclick = () => { $("qrModal").hidden = true; };
  $("qrModal").onclick = (e) => { if (e.target === $("qrModal")) $("qrModal").hidden = true; };
  document.querySelectorAll("#qrSeg button").forEach((b) => {
    b.onclick = () => { qrKind = b.dataset.kind; renderQr(); };
  });

  // PIN / Tailscale / Dir
  $("btnTogglePin").onclick = () => { pinVisible = !pinVisible; render(); };
  $("btnCopyPin").onclick = () => data && data.remote_pin && copyValue(data.remote_pin, " PIN");
  $("btnRegenPin").onclick = async () => {
    data.remote_pin = await invoke("regenerate_pin");
    pinVisible = true;
    render();
    toast("已生成新 PIN");
  };
  $("btnRefreshTs").onclick = async () => {
    data.tailscale = await invoke("refresh_tailscale");
    render();
    toast("已刷新组网状态");
  };
  $("btnOpenDir").onclick = () => invoke("open_save_dir");

  // Remote toggles & backend pills (instant save)
  $("rmEnabledToggle").onchange = () =>
    savePartialSettings({ remote_control_enabled: $("rmEnabledToggle").checked }, "已更新远控开关");
  document.querySelectorAll("#backendSeg button").forEach((btn) => {
    btn.onclick = () => {
      selectedBackend = btn.dataset.val;
      savePartialSettings({ capture_backend: selectedBackend }, `采集后端：${selectedBackend.toUpperCase()}`);
    };
  });

  // Settings instant switches + save port/dir
  $("chkAutoSync").onchange = () => savePartialSettings({ auto_sync_to_windows: $("chkAutoSync").checked });
  $("chkWatcher").onchange = () => savePartialSettings({ watcher_enabled: $("chkWatcher").checked });
  $("chkHotkey").onchange = () => savePartialSettings({ screenshot_hotkey_enabled: $("chkHotkey").checked });
  $("btnSaveSettings").onclick = () =>
    savePartialSettings(
      {
        save_dir: $("inputSaveDir").value.trim(),
        server_port: Number($("inputPort").value) || 8787,
      },
      "设置已保存"
    );

  // AI form
  $("aiProto").onchange = () => {
    $("aiTabProtoPill").textContent = $("aiProto").value === "anthropic" ? "Anthropic" : "OpenAI Compatible";
  };
  $("btnFetchModels").onclick = async () => {
    $("aiFeedback").textContent = "正在拉取模型列表…";
    try {
      const list = await invoke("fetch_ai_models", {
        payload: { base_url: $("aiBaseUrl").value.trim(), api_key: $("aiKey").value.trim() },
      });
      if (list && list.length) {
        $("aiModel").value = list[0];
        $("aiFeedback").textContent = `已找到 ${list.length} 个模型，已填入：${list[0]}`;
      } else {
        $("aiFeedback").textContent = "未返回可用模型";
      }
    } catch (e) {
      $("aiFeedback").textContent = String(e);
    }
  };
  $("btnTestAi").onclick = async () => {
    $("aiFeedback").textContent = "正在测试连接…";
    try {
      const res = await invoke("test_ai_connection", {
        payload: {
          protocol: $("aiProto").value,
          base_url: $("aiBaseUrl").value.trim(),
          model: $("aiModel").value.trim(),
          api_key: $("aiKey").value.trim(),
        },
      });
      $("aiFeedback").textContent = `连接成功（${res.latency_ms} ms）`;
    } catch (e) {
      $("aiFeedback").textContent = String(e);
    }
  };
  $("btnSaveAi").onclick = async () => {
    try {
      const existing = (data && data.ai_config && data.ai_config.profiles && data.ai_config.profiles[0]) || {};
      const pid = existing.id || "prof_default";
      const modelName = $("aiModel").value.trim();
      data.ai_config = await invoke("save_ai_config", {
        payload: {
          active_profile_id: pid,
          profiles: [{
            id: pid,
            name: modelName || "Default",
            protocol: $("aiProto").value,
            base_url: $("aiBaseUrl").value.trim(),
            model: modelName,
            api_key: $("aiKey").value.trim(),
          }],
        },
      });
      data.ai_active_label = modelName || "已配置";
      $("aiFeedback").textContent = "模型配置已保存";
      render();
      toast("AI 配置已保存");
    } catch (e) {
      $("aiFeedback").textContent = String(e);
    }
  };

  // OCR Preview Modal
  function updateOcrMeta() {
    const len = ($("ocrTextArea").value || "").length;
    $("ocrMeta").textContent = len > 0 ? `${len} 字符（可编辑后再复制）` : "未识别出文字";
  }
  $("ocrTextArea").oninput = updateOcrMeta;
  function closeOcr() { $("ocrModal").hidden = true; }
  $("btnCloseOcr").onclick = closeOcr;
  $("btnOcrCancel").onclick = closeOcr;
  $("ocrModal").onclick = (e) => { if (e.target === $("ocrModal")) closeOcr(); };
  $("btnOcrCopy").onclick = async () => {
    const txt = ($("ocrTextArea").value || "").trim();
    if (!txt) {
      toast("没有可复制的文字");
      return;
    }
    try {
      await invoke("commit_ocr_text", { text: txt });
      toast("OCR 文字已复制并同步");
      closeOcr();
    } catch (e) {
      toast(String(e));
    }
  };

  // Listen for screenshot & OCR events from Rust overlay thread
  if (tauri.event && typeof tauri.event.listen === "function") {
    tauri.event.listen("shot-status", (ev) => {
      const p = ev.payload || {};
      if (p.message) toast(p.message);
    });
    tauri.event.listen("ocr-result", (ev) => {
      const p = ev.payload || {};
      $("ocrTextArea").value = p.text || "";
      updateOcrMeta();
      $("ocrModal").hidden = false;
      $("ocrTextArea").focus();
    });
  }

  loadDashboard();
})();
