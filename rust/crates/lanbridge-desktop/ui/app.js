(function () {
  const $ = (id) => document.getElementById(id);
  const tauriCore = window.__TAURI__ && window.__TAURI__.core;
  if (!tauriCore || typeof tauriCore.invoke !== "function") {
    $("statusSub").textContent = "Tauri IPC 未初始化";
    $("statusPill").textContent = "异常";
    return;
  }
  const { invoke } = tauriCore;
  let data = null;
  let pinVisible = false;
  let selectedBackend = "auto";
  let toastTimer = null;

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch (_) {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      return ok;
    }
  }

  function toast(msg) {
    $("toastText").textContent = msg;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { $("toastText").textContent = ""; }, 2600);
  }

  function render() {
    if (!data) return;
    $("lanUrl").textContent = data.primary_url;
    $("statusSub").textContent = data.https_port
      ? `HTTP ${data.port} / HTTPS ${data.https_port}`
      : `HTTP ${data.port}`;
    if (data.primary_https_url) {
      $("httpsNote").hidden = false;
      $("httpsNote").textContent = `HTTPS：${data.primary_https_url}`;
    } else {
      $("httpsNote").hidden = true;
    }
    $("pinValue").textContent = pinVisible ? (data.remote_pin || "无") : "••••";
    $("btnTogglePin").textContent = pinVisible ? "隐藏" : "显示";

    const ts = data.tailscale || {};
    if (ts.state === "running") {
      $("tsDesc").textContent = `已连接 (${ts.ip})`;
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

    const s = data.settings || {};
    $("saveDirPreview").textContent = s.save_dir || "—";
    $("chkAutoSync").checked = !!s.auto_sync_to_windows;
    $("chkWatcher").checked = !!s.watcher_enabled;
    $("chkHotkey").checked = !!s.screenshot_hotkey_enabled;
    $("chkRemote").checked = !!s.remote_control_enabled;
    $("inputSaveDir").value = s.save_dir || "";
    $("inputPort").value = s.server_port || data.port;
    selectedBackend = s.capture_backend || "auto";
    document.querySelectorAll("#backendSeg button").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.val === selectedBackend);
    });
    $("aiModelBadge").textContent = data.ai_active_label || "未配置模型";
    $("versionLabel").textContent = `LanBridge ${data.version}`;
  }

  async function loadDashboard() {
    try {
      data = await invoke("get_dashboard");
      render();
    } catch (err) {
      $("statusSub").textContent = String(err);
    }
  }

  function showSettings(open) {
    $("viewMain").hidden = open;
    $("viewSettings").hidden = !open;
    $("mainHeaderLeft").hidden = open;
    $("settingsHeaderLeft").hidden = !open;
    $("btnSettings").hidden = open;
  }

  $("btnSettings").onclick = () => showSettings(true);
  $("btnBack").onclick = () => showSettings(false);
  $("btnOpenWeb").onclick = () => data && invoke("open_browser", { url: data.primary_url });
  $("btnCopyUrl").onclick = async () => {
    if (!data) return;
    const ok = await copyText(data.primary_url);
    toast(ok ? "已复制地址" : "复制失败");
  };
  $("btnQuickShot").onclick = async () => {
    try {
      await invoke("trigger_screenshot");
      toast("截图已保存并复制");
    } catch (e) {
      toast(String(e));
    }
  };
  $("btnTogglePin").onclick = () => {
    pinVisible = !pinVisible;
    render();
  };
  $("btnCopyPin").onclick = async () => {
    if (!data || !data.remote_pin) return;
    const ok = await copyText(data.remote_pin);
    toast(ok ? "已复制 PIN" : "复制失败");
  };
  $("btnRegenPin").onclick = async () => {
    const nextPin = await invoke("regenerate_pin");
    data.remote_pin = nextPin;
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

  document.querySelectorAll("#backendSeg button").forEach((btn) => {
    btn.onclick = () => {
      selectedBackend = btn.dataset.val;
      document.querySelectorAll("#backendSeg button").forEach((b) => {
        b.classList.toggle("active", b === btn);
      });
    };
  });

  $("btnSaveSettings").onclick = async () => {
    try {
      const saved = await invoke("update_settings", {
        payload: {
          auto_sync_to_windows: $("chkAutoSync").checked,
          watcher_enabled: $("chkWatcher").checked,
          screenshot_hotkey_enabled: $("chkHotkey").checked,
          remote_control_enabled: $("chkRemote").checked,
          capture_backend: selectedBackend,
          save_dir: $("inputSaveDir").value.trim(),
          server_port: Number($("inputPort").value) || 8787,
        },
      });
      data.settings = saved;
      render();
      toast("设置已保存");
    } catch (e) {
      toast(String(e));
    }
  };

  $("btnOpenAiModal").onclick = () => {
    const prof = (data && data.ai_config && data.ai_config.profiles && data.ai_config.profiles[0]) || {};
    $("aiProto").value = prof.protocol === "anthropic" ? "anthropic" : "openai_chat";
    $("aiBaseUrl").value = prof.base_url || "https://api.openai.com/v1";
    $("aiModel").value = prof.model || "gpt-4o-mini";
    $("aiKey").value = prof.api_key_masked || "";
    $("aiFeedback").textContent = "";
    $("aiModal").hidden = false;
  };
  $("btnCloseAi").onclick = () => { $("aiModal").hidden = true; };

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
      const cfg = await invoke("save_ai_config", {
        payload: {
          active_profile_id: pid,
          profiles: [{
            id: pid,
            name: $("aiModel").value.trim() || "Default",
            protocol: $("aiProto").value,
            base_url: $("aiBaseUrl").value.trim(),
            model: $("aiModel").value.trim(),
            api_key: $("aiKey").value.trim(),
          }],
        },
      });
      data.ai_config = cfg;
      data.ai_active_label = $("aiModel").value.trim() || "已配置";
      render();
      $("aiModal").hidden = true;
      toast("AI 配置已保存");
    } catch (e) {
      $("aiFeedback").textContent = String(e);
    }
  };

  loadDashboard();
})();
