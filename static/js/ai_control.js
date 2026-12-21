(function () {
  "use strict";

  const CTRL_MODE_STORAGE_KEY = "lanbridge_remote_ctrl_mode_v1";
  const DEFAULT_PROMPT_PLACEHOLDER = "输入或语音操控电脑...";
  const ACTIVE_STATES = new Set(["transcribing", "thinking", "aiming", "acting", "waiting_confirm"]);
  const NativeSpeechRecognition = window.SpeechRecognition || window.webkitSpeechRecognition || null;

  const aiState = {
    aiMode: false,
    task: null,
    permissionPending: false,
    modelIndex: 0,
    followModel: true,
    topPillOverride: null,
    lastErrorToastKey: "",
    lastSubmittedPrompt: "",
    pollTimer: null,
    hudHideTimer: null,
    pillResetTimer: null,

    // Zero-Config Voice State (Native Streaming SpeechRecognition + 16kHz WAV fallback)
    recording: false,
    voiceMode: "", // "native" | "wav"
    pressStartedAt: 0,
    speechRec: null,
    finalTranscript: "",
    interimTranscript: "",
    nativeFailedToFallback: false,

    audioCtx: null,
    mediaStream: null,
    sourceNode: null,
    procNode: null,
    pcmChunks: [],
    inputSampleRate: 48000,
  };

  const dom = {};

  function qs(id) {
    return document.getElementById(id);
  }

  function toast(msg) {
    if (window.LanBridgeToast) window.LanBridgeToast(msg);
  }

  function getAuthHeaders(extra) {
    const headers = Object.assign({}, extra || {});
    const tok =
      window.LanBridgeRemote && typeof window.LanBridgeRemote.getToken === "function"
        ? window.LanBridgeRemote.getToken()
        : "";
    if (tok) {
      headers["Authorization"] = "Bearer " + tok;
    }
    return headers;
  }

  async function aiFetchJson(url, options) {
    const opts = Object.assign({}, options || {});
    opts.headers = getAuthHeaders(opts.headers);
    const res = await fetch(url, opts);
    const data = await res.json().catch(() => ({}));
    if (!res.ok || data.ok === false) {
      throw new Error(data.error || `请求失败 (${res.status})`);
    }
    return data;
  }

  function initDom() {
    dom.remoteStageWrap = qs("remoteStageWrap");
    dom.remoteLivePill = qs("remoteLivePill");
    dom.ctrlModeManualBtn = qs("ctrlModeManualBtn");
    dom.ctrlModeAiBtn = qs("ctrlModeAiBtn");
    dom.remoteManualTopTools = qs("remoteManualTopTools");
    dom.remoteAiDrawer = qs("remoteAiDrawer");

    dom.aiHoldTalkBtn = qs("aiHoldTalkBtn");
    dom.aiMicBtnLabel = qs("aiMicBtnLabel");
    dom.aiVoiceMeter = qs("aiVoiceMeter");
    dom.aiPromptInput = qs("aiPromptInput");
    dom.aiRunBtn = qs("aiRunBtn");
    dom.aiBackendStatus = qs("aiBackendStatus");
    dom.aiOpenBrowser = qs("aiOpenBrowser");
    dom.aiOperationLog = qs("aiOperationLog");
    dom.aiOperationLogList = qs("aiOperationLogList");
    dom.aiOperationLogCount = qs("aiOperationLogCount");
    dom.aiOperationLogToggle = qs("aiOperationLogToggle");
    dom.aiOperationLogToggleLabel = qs("aiOperationLogToggleLabel");
    for (const name of ["LogList", "Open", "Dialog", "Body", "Stop", "Close", "Prev", "Next", "Step", "Latest"]) {
      dom["aiModel" + name] = qs("aiModel" + name);
    }

    // Viewport Overlays
    dom.aiTargetReticle = qs("aiTargetReticle");
    dom.aiTelemetryHud = qs("aiTelemetryHud");
    dom.aiHudStep = qs("aiHudStep");
    dom.aiHudText = qs("aiHudText");
    dom.aiHudStopBtn = qs("aiHudStopBtn");

    dom.aiConfirmCard = qs("aiConfirmCard");
    dom.aiConfirmTitle = qs("aiConfirmTitle");
    dom.aiConfirmRejectBtn = qs("aiConfirmRejectBtn");
    dom.aiConfirmApproveBtn = qs("aiConfirmApproveBtn");
    dom.aiConfirmAllBtn = qs("aiConfirmAllBtn");
    dom.aiPermissionBtn = qs("aiPermissionBtn");
    dom.aiPermissionLabel = qs("aiPermissionLabel");
    dom.aiPermissionDialog = qs("aiPermissionDialog");
    dom.aiPermissionClose = qs("aiPermissionClose");
  }

  // ==================== HTTPS Secure Context Helper (for Mobile Mic) ====================

  function getHttpsJumpUrl() {
    const info = typeof window.LanBridgeAppInfo === "function" ? window.LanBridgeAppInfo() : null;
    const hp = info && info.https_port;
    if (!hp) return "";
    return `https://${window.location.hostname}:${hp}/#remote`;
  }

  // ==================== Dual-Mode Switch (Manual <-> Zero-Config AI) ====================

  async function refreshAiCapabilities() {
    if (!dom.aiBackendStatus) return;
    dom.aiBackendStatus.textContent = "正在检测语义操控后端...";
    try {
      const data = await aiFetchJson("/api/ai/capabilities");
      const c = data.capabilities || {};
      const pw = c.playwright || {};
      const status = !pw.driver ? "Playwright 驱动不可用" : pw.connected ? "Playwright 已连接"
        : pw.browser ? "Playwright 就绪" : "未检测到 Edge / Chrome / Chromium";
      const native = c.windows_uia?.active ? "Windows UIA" :
        c.macos_accessibility?.active ? "macOS 辅助功能" : "坐标回退";
      const level = qs("aiWindowsPermission");
      if (level) {
        level.hidden = c.platform !== "win32";
        level.textContent = c.windows_uia?.admin
          ? "Windows · 管理员。退出电脑端后正常打开可恢复普通权限。"
          : "Windows · 普通权限。控制管理员窗口时，请在电脑端设置中点「以管理员身份重启」。";
        if (c.windows_uia?.target_higher) level.textContent += " 当前窗口权限更高。";
      }
      dom.aiBackendStatus.textContent = [status, native].join(" · ");
      dom.aiBackendStatus.classList.toggle("is-ready", Boolean(pw.connected || c.windows_uia?.active || c.macos_accessibility?.active));
      if (dom.aiOpenBrowser) {
        dom.aiOpenBrowser.hidden = !pw.driver || !(pw.browser || pw.connected);
        dom.aiOpenBrowser.textContent = pw.connected ? "切到 AI 浏览器" : "打开 AI 浏览器";
      }
    } catch (_) {
      if (dom.aiOpenBrowser) dom.aiOpenBrowser.hidden = true;
      dom.aiBackendStatus.textContent = "后端检测失败 · 仍可使用截图坐标回退";
      dom.aiBackendStatus.classList.remove("is-ready");
    }
  }

  async function openAiBrowser() {
    dom.aiOpenBrowser.disabled = true;
    try {
      await aiFetchJson("/api/ai/browser/open", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ open: true }),
      });
      toast("请在打开的窗口访问目标网页。独立浏览器首次使用需要登录。");
    } catch (err) {
      toast(err.message || "浏览器启动失败");
    } finally {
      await refreshAiCapabilities();
      dom.aiOpenBrowser.disabled = false;
    }
  }

  function setControlMode(enableAi, opts) {
    const isAi = Boolean(enableAi);
    const persist = !opts || opts.persist !== false;
    aiState.aiMode = isAi;
    if (!isAi && dom.aiPermissionDialog?.open) dom.aiPermissionDialog.close();
    if (!isAi && dom.aiModelDialog?.open) dom.aiModelDialog.close();

    if (persist) {
      try {
        localStorage.setItem(CTRL_MODE_STORAGE_KEY, isAi ? "ai" : "manual");
      } catch (_) {}
    }

    if (dom.remoteStageWrap) {
      dom.remoteStageWrap.classList.toggle("is-ai-mode", isAi);
    }
    if (dom.ctrlModeManualBtn) {
      dom.ctrlModeManualBtn.classList.toggle("active", !isAi);
      dom.ctrlModeManualBtn.setAttribute("aria-selected", !isAi ? "true" : "false");
    }
    if (dom.ctrlModeAiBtn) {
      dom.ctrlModeAiBtn.classList.toggle("active", isAi);
      dom.ctrlModeAiBtn.setAttribute("aria-selected", isAi ? "true" : "false");
    }
    if (dom.remoteManualTopTools) {
      dom.remoteManualTopTools.hidden = isAi;
    }
    if (dom.remoteAiDrawer) {
      dom.remoteAiDrawer.hidden = !isAi;
    }

    if (isAi) {
      // A status update may already have arrived while the drawer was hidden.
      const list = dom.aiOperationLogList;
      if (list) list.scrollTop = list.scrollHeight;
      if (dom.aiModelLogList) dom.aiModelLogList.scrollTop = dom.aiModelLogList.scrollHeight;
      if (window.LanBridgeRemote?.isConnected()) onRemoteConnected();
      if (window.LanBridgeRemote && typeof window.LanBridgeRemote.closeManualDrawers === "function") {
        window.LanBridgeRemote.closeManualDrawers();
      }
    } else if (aiState.recording) {
      finishVoiceRecording(true);
    }

    if (window.LanBridgeRemote && typeof window.LanBridgeRemote.fitLayout === "function") {
      window.LanBridgeRemote.fitLayout();
    }
  }

  // ==================== Zero-Config Voice-to-Text (Native Streaming + WAV Fallback) ====================

  function setMicRecordingVisual(on, labelText) {
    if (dom.aiHoldTalkBtn) {
      dom.aiHoldTalkBtn.classList.toggle("is-recording", Boolean(on));
      dom.aiHoldTalkBtn.setAttribute("aria-pressed", on ? "true" : "false");
    }
    if (dom.aiMicBtnLabel) {
      dom.aiMicBtnLabel.textContent = labelText || (on ? "松手发送" : "按住说话");
    }
    if (dom.aiVoiceMeter) {
      dom.aiVoiceMeter.hidden = !on;
    }
  }

  function downsampleTo16kInt16(float32Buf, inRate) {
    const targetRate = 16000;
    if (inRate === targetRate) {
      const out = new Int16Array(float32Buf.length);
      for (let i = 0; i < float32Buf.length; i++) {
        const s = Math.max(-1, Math.min(1, float32Buf[i]));
        out[i] = s < 0 ? s * 0x8000 : s * 0x7fff;
      }
      return out;
    }
    const ratio = inRate / targetRate;
    const outLen = Math.round(float32Buf.length / ratio);
    const out = new Int16Array(outLen);
    let offsetResult = 0;
    let offsetBuffer = 0;
    while (offsetResult < outLen) {
      const nextOffsetBuffer = Math.min(float32Buf.length, Math.round((offsetResult + 1) * ratio));
      let accum = 0;
      let count = 0;
      for (let i = offsetBuffer; i < nextOffsetBuffer; i++) {
        accum += float32Buf[i];
        count++;
      }
      const sample = count > 0 ? accum / count : 0;
      const clamped = Math.max(-1, Math.min(1, sample));
      out[offsetResult] = clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff;
      offsetResult++;
      offsetBuffer = nextOffsetBuffer;
    }
    return out;
  }

  function encodeMono16kWav(chunks, inRate) {
    let totalLen = 0;
    for (const c of chunks) totalLen += c.length;
    const merged = new Float32Array(totalLen);
    let pos = 0;
    for (const c of chunks) {
      merged.set(c, pos);
      pos += c.length;
    }

    const pcm16 = downsampleTo16kInt16(merged, inRate);
    const byteLen = pcm16.length * 2;
    const buffer = new ArrayBuffer(44 + byteLen);
    const view = new DataView(buffer);

    function writeAscii(offset, str) {
      for (let i = 0; i < str.length; i++) {
        view.setUint8(offset + i, str.charCodeAt(i));
      }
    }

    writeAscii(0, "RIFF");
    view.setUint32(4, 36 + byteLen, true);
    writeAscii(8, "WAVE");
    writeAscii(12, "fmt ");
    view.setUint32(16, 16, true);
    view.setUint16(20, 1, true);
    view.setUint16(22, 1, true);
    view.setUint32(24, 16000, true);
    view.setUint32(28, 16000 * 2, true);
    view.setUint16(32, 2, true);
    view.setUint16(34, 16, true);
    writeAscii(36, "data");
    view.setUint32(40, byteLen, true);

    let byteOffset = 44;
    for (let i = 0; i < pcm16.length; i++, byteOffset += 2) {
      view.setInt16(byteOffset, pcm16[i], true);
    }
    return new Blob([buffer], { type: "audio/wav" });
  }

  function updateVoiceMeterLevel(rms) {
    if (!dom.aiVoiceMeter || dom.aiVoiceMeter.hidden) return;
    const bars = dom.aiVoiceMeter.querySelectorAll("i");
    const norm = Math.min(1, rms * 7.5);
    const weights = [0.55, 1.0, 0.82, 0.62];
    bars.forEach((bar, idx) => {
      const h = Math.round(4 + norm * 11 * weights[idx % weights.length]);
      bar.style.height = `${h}px`;
    });
  }

  function cleanupAudioGraph() {
    if (aiState.procNode) {
      try {
        aiState.procNode.disconnect();
      } catch (_) {}
      aiState.procNode.onaudioprocess = null;
      aiState.procNode = null;
    }
    if (aiState.sourceNode) {
      try {
        aiState.sourceNode.disconnect();
      } catch (_) {}
      aiState.sourceNode = null;
    }
    if (aiState.mediaStream) {
      aiState.mediaStream.getTracks().forEach((t) => t.stop());
      aiState.mediaStream = null;
    }
    if (aiState.audioCtx) {
      try {
        aiState.audioCtx.close();
      } catch (_) {}
      aiState.audioCtx = null;
    }
  }

  async function startWavFallbackRecording() {
    try {
      const stream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
      });
      const AudioCtx = window.AudioContext || window.webkitAudioContext;
      const ctx = new AudioCtx();
      if (ctx.state === "suspended") await ctx.resume();
      const source = ctx.createMediaStreamSource(stream);
      const proc = ctx.createScriptProcessor(4096, 1, 1);

      aiState.pcmChunks = [];
      aiState.inputSampleRate = ctx.sampleRate || 48000;
      aiState.mediaStream = stream;
      aiState.audioCtx = ctx;
      aiState.sourceNode = source;
      aiState.procNode = proc;
      aiState.recording = true;
      aiState.voiceMode = "wav";

      proc.onaudioprocess = (ev) => {
        if (!aiState.recording) return;
        const ch = ev.inputBuffer.getChannelData(0);
        aiState.pcmChunks.push(new Float32Array(ch));
        let sumSq = 0;
        for (let i = 0; i < ch.length; i += 4) sumSq += ch[i] * ch[i];
        updateVoiceMeterLevel(Math.sqrt(sumSq / Math.max(1, ch.length / 4)));
      };

      source.connect(proc);
      proc.connect(ctx.destination);
      setMicRecordingVisual(true, "松手发送");
    } catch (err) {
      cleanupAudioGraph();
      aiState.recording = false;
      toast("无法开启麦克风：" + (err.message || "请允许浏览器麦克风权限"));
    }
  }

  async function startVoiceRecording() {
    if (aiState.recording) return;
    if (!window.isSecureContext) {
      const jumpUrl = getHttpsJumpUrl();
      if (jumpUrl) {
        if (
          confirm(
            "浏览器规定麦克风语音必须在 HTTPS 加密连接下使用。\n\n是否一键切换到内置 HTTPS 通道？（首次提示自签证书点「高级 → 继续访问」即可）"
          )
        ) {
          window.location.href = jumpUrl;
        }
      } else {
        toast("请点击输入框使用手机键盘自带的麦克风语音听写");
        if (dom.aiPromptInput) dom.aiPromptInput.focus();
      }
      return;
    }

    // Layer 1: Zero-Config Browser/OS Native Streaming SpeechRecognition (iOS Siri / macOS / Chrome / Edge)
    if (NativeSpeechRecognition && !aiState.nativeFailedToFallback) {
      try {
        const rec = new NativeSpeechRecognition();
        rec.lang = navigator.language && navigator.language.startsWith("zh") ? navigator.language : "zh-CN";
        rec.continuous = true;
        rec.interimResults = true;

        aiState.finalTranscript = "";
        aiState.interimTranscript = "";
        aiState.speechRec = rec;
        aiState.recording = true;
        aiState.voiceMode = "native";
        setMicRecordingVisual(true, "正在聆听...");
        updateVoiceMeterLevel(0.11);

        rec.onresult = (event) => {
          let finalStr = "";
          let interimStr = "";
          for (let i = 0; i < event.results.length; i++) {
            const piece = event.results[i][0].transcript;
            if (event.results[i].isFinal) {
              finalStr += piece;
            } else {
              interimStr += piece;
            }
          }
          aiState.finalTranscript = finalStr;
          aiState.interimTranscript = interimStr;
          const combined = (finalStr + interimStr).trim();
          if (dom.aiPromptInput && combined) {
            dom.aiPromptInput.value = combined;
          }
          updateVoiceMeterLevel(0.08 + Math.random() * 0.09);
        };

        rec.onerror = (ev) => {
          const code = ev && ev.error;
          if (code === "network" || code === "service-not-allowed" || code === "language-not-supported") {
            aiState.nativeFailedToFallback = true;
            aiState.recording = false;
            aiState.speechRec = null;
            setMicRecordingVisual(false);
            if (navigator.mediaDevices && navigator.mediaDevices.getUserMedia) {
              startWavFallbackRecording();
            }
            return;
          }
          if (code && code !== "no-speech" && code !== "aborted") {
            aiState.recording = false;
            aiState.speechRec = null;
            setMicRecordingVisual(false);
            toast("语音识别提示：" + code);
          }
        };

        rec.onend = () => {
          const wasActive = aiState.recording && aiState.voiceMode === "native";
          aiState.recording = false;
          aiState.speechRec = null;
          setMicRecordingVisual(false);

          const spoken = (aiState.finalTranscript + aiState.interimTranscript).trim();
          if (!spoken) {
            if (wasActive) toast("未听清语音内容，请靠近麦克风重试");
            return;
          }
          if (dom.aiPromptInput) dom.aiPromptInput.value = spoken;
          submitAiInstruction(spoken);
        };

        rec.start();
        return;
      } catch (_) {
        aiState.nativeFailedToFallback = true;
      }
    }

    // Layer 2: 16kHz WAV -> Host Automatic / Offline System.Speech Fallback
    if (navigator.mediaDevices && navigator.mediaDevices.getUserMedia) {
      await startWavFallbackRecording();
    } else {
      toast("当前浏览器不支持网页麦克风，请使用键盘自带语音输入");
    }
  }

  async function finishVoiceRecording(cancelled) {
    if (!aiState.recording) return;

    if (aiState.voiceMode === "native" && aiState.speechRec) {
      const rec = aiState.speechRec;
      if (cancelled) {
        aiState.finalTranscript = "";
        aiState.interimTranscript = "";
        aiState.recording = false;
        aiState.speechRec = null;
        setMicRecordingVisual(false);
        try {
          rec.abort();
        } catch (_) {}
      } else {
        aiState.recording = false;
        try {
          rec.stop();
        } catch (_) {
          setMicRecordingVisual(false);
        }
      }
      return;
    }

    aiState.recording = false;
    const chunks = aiState.pcmChunks.slice();
    const sr = aiState.inputSampleRate;
    aiState.pcmChunks = [];
    cleanupAudioGraph();
    setMicRecordingVisual(false);

    if (cancelled || chunks.length === 0) return;

    const wavBlob = encodeMono16kWav(chunks, sr);
    if (wavBlob.size < 3600) {
      toast("说话时间太短，请按住说出完整指令");
      return;
    }

    const monId =
      window.LanBridgeRemote && typeof window.LanBridgeRemote.getActiveMonitor === "function"
        ? window.LanBridgeRemote.getActiveMonitor()
        : 0;

    if (dom.aiHoldTalkBtn) dom.aiHoldTalkBtn.classList.add("is-transcribing");
    if (dom.aiMicBtnLabel) dom.aiMicBtnLabel.textContent = "识别中...";

    try {
      const fd = new FormData();
      fd.append("file", wavBlob, "voice_cmd.wav");
      fd.append("auto_execute", "1");
      fd.append("monitor", String(monId));

      const res = await fetch("/api/ai/transcribe", {
        method: "POST",
        headers: getAuthHeaders(),
        body: fd,
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok || data.ok === false) {
        throw new Error(data.error || "语音转写失败");
      }

      if (data.task) {
        if (dom.aiPromptInput) dom.aiPromptInput.value = "";
        onTaskEvent(data.task);
        toast(`已识别：「${data.text}」`);
      } else if (dom.aiPromptInput && data.text) {
        dom.aiPromptInput.value = data.text;
      }
    } catch (err) {
      toast(err.message || "语音识别未成功");
    } finally {
      if (dom.aiHoldTalkBtn) dom.aiHoldTalkBtn.classList.remove("is-transcribing");
      if (dom.aiMicBtnLabel) dom.aiMicBtnLabel.textContent = "按住说话";
    }
  }

  // ==================== AI Computer Use Execution & Zero-Occlusion Telemetry ====================

  function isTaskRunning() {
    return Boolean(aiState.task && ACTIVE_STATES.has(aiState.task.state));
  }

  function renderPermission() {
    const allowed = aiState.task?.allow_all === true;
    dom.aiPermissionBtn.dataset.allowed = String(allowed);
    dom.aiPermissionLabel.textContent = allowed ? "全部允许" : "操作权限";
    dom.aiPermissionBtn.setAttribute("aria-label", "操作权限，当前" + (allowed ? "全部允许" : "逐次确认"));
    for (const button of dom.aiPermissionDialog.querySelectorAll("[data-permission]")) {
      button.setAttribute("aria-pressed", String((button.dataset.permission === "all") === allowed));
      button.disabled = aiState.permissionPending;
    }
    for (const button of [dom.aiPermissionBtn, dom.aiConfirmAllBtn, dom.aiConfirmApproveBtn, dom.aiConfirmRejectBtn]) {
      button.disabled = aiState.permissionPending;
    }
  }

  function openPermission() {
    const dialog = dom.aiPermissionDialog;
    dialog.dataset.taskId = aiState.task?.task_id || "";
    dialog.dataset.confirmId = aiState.task?.confirm_id || "";
    renderPermission();
    dialog.showModal();
    refreshAiCapabilities();
  }

  async function choosePermission(allowAll) {
    if (aiState.permissionPending) return;
    const { taskId, confirmId } = dom.aiPermissionDialog.dataset;
    aiState.permissionPending = true;
    renderPermission();
    try {
      const data = await aiFetchJson("/api/ai/permission", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ task_id: taskId, confirm_id: confirmId, allow_all: allowAll }),
      });
      if (!window.LanBridgeRemote?.isConnected()) return;
      onTaskEvent(data.task);
      toast(allowAll ? "电脑已保存全部允许，以后不再逐次确认" : "已恢复逐次确认");
    } catch (err) {
      toast(err.message || "未能保存操作权限");
      refreshTask();
    } finally {
      dom.aiPermissionDialog.close();
      aiState.permissionPending = false;
      renderPermission();
    }
  }

  async function submitAiInstruction(customText) {
    if (isTaskRunning()) {
      await stopAiTask("已手动停止并接管");
      return;
    }
    const text = String(
      typeof customText === "string" ? customText : (dom.aiPromptInput && dom.aiPromptInput.value) || ""
    ).trim();
    if (!text) {
      toast("请先输入或按住麦克风说出指令");
      if (dom.aiPromptInput) dom.aiPromptInput.focus();
      return;
    }
    const monId =
      window.LanBridgeRemote && typeof window.LanBridgeRemote.getActiveMonitor === "function"
        ? window.LanBridgeRemote.getActiveMonitor()
        : 0;

    if (dom.aiRunBtn) dom.aiRunBtn.disabled = true;
    try {
      aiState.lastSubmittedPrompt = text;
      const data = await aiFetchJson("/api/ai/start", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ instruction: text, monitor: monId }),
      });
      if (dom.aiPromptInput) {
        dom.aiPromptInput.value = "";
      }
      if (data.task) onTaskEvent(data.task);
    } catch (err) {
      toast(err.message || "启动 AI 操控失败");
    } finally {
      if (dom.aiRunBtn) dom.aiRunBtn.disabled = false;
    }
  }

  async function stopAiTask(reason) {
    try {
      const data = await aiFetchJson("/api/ai/stop", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ reason: reason || "已手动停止并接管控制权" }),
      });
      if (data.task) onTaskEvent(data.task);
    } catch (err) {
      toast(err.message || "停止指令发送失败");
    }
  }

  async function answerConfirmation(approved) {
    if (aiState.permissionPending || aiState.task?.state !== "waiting_confirm") return;
    aiState.permissionPending = true;
    renderPermission();
    try {
      const data = await aiFetchJson("/api/ai/confirm", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ approved: Boolean(approved), task_id: aiState.task.task_id,
          confirm_id: aiState.task.confirm_id }),
      });
      if (data.task) onTaskEvent(data.task);
    } catch (err) {
      toast(err.message || "确认操作失败");
      refreshTask();
    } finally {
      aiState.permissionPending = false;
      renderPermission();
    }
  }

  let fetchingTask = false;
  let refreshPending = false;

  async function refreshTask() {
    if (document.hidden || !window.LanBridgeRemote?.isConnected()) return;
    if (fetchingTask) {
      refreshPending = true;
      return;
    }
    fetchingTask = true;
    try {
      const task = aiState.task;
      const query = task?.task_id ? "?" + new URLSearchParams({
        model_task: task.task_id, model_after: String(task.model_log?.length || 0),
      }) : "";
      const res = await aiFetchJson("/api/ai/status" + query);
      if (res.task && window.LanBridgeRemote.isConnected()) onTaskEvent(res.task);
    } catch (_) {
      // Polling and the next connection event retry a missed update.
    } finally {
      fetchingTask = false;
      if (refreshPending) {
        refreshPending = false;
        refreshTask();
      }
    }
  }

  function onRemoteConnected() {
    if (aiState.aiMode) refreshAiCapabilities();
    refreshTask();
  }

  function ensureTaskPoll(running) {
    if (running && !aiState.pollTimer) {
      aiState.pollTimer = setInterval(refreshTask, 1600);
    } else if (!running && aiState.pollTimer) {
      clearInterval(aiState.pollTimer);
      aiState.pollTimer = null;
    }
  }

  function notifyRemotePillRefresh() {
    if (window.LanBridgeRemote && typeof window.LanBridgeRemote.refreshTelemetry === "function") {
      window.LanBridgeRemote.refreshTelemetry();
    }
  }

  function formatStepLabel(snap) {
    const step = Number(snap && snap.step) || 1;
    const max = Number(snap && snap.max_steps) || 0;
    return max > 0 ? `AI ${step}/${max}` : `AI 第 ${step} 步`;
  }

  const stateLabels = {
    idle: "等待指令", transcribing: "识别语音", thinking: "观察画面", aiming: "定位控件",
    acting: "执行中", waiting_confirm: "等待确认", completed: "已完成", stopped: "已停止", error: "执行失败",
  };

  function logRow(entry) {
    const row = document.createElement("li");
    row.className = "ai-operation-log-entry";
    row.dataset.kind = entry.kind || "action";
    const step = document.createElement("span");
    step.className = "ai-operation-log-step";
    step.textContent = String(entry.step);
    const detail = document.createElement("span");
    detail.className = "ai-operation-log-detail";
    detail.textContent = entry.action;
    const time = document.createElement("time");
    if (entry.ts) {
      const date = new Date(entry.ts * 1000);
      time.textContent = date.toTimeString().slice(0, 8);
    }
    row.append(step, detail, time);
    return row;
  }

  function renderOperationLog(snap) {
    const list = dom.aiOperationLogList;
    if (!list) return;
    const state = snap.state || "idle";
    const active = ACTIVE_STATES.has(state);
    const entries = snap.steps_log || [];
    const newTask = list.dataset.task !== snap.task_id;
    const follow = newTask || list.scrollHeight - list.clientHeight - list.scrollTop <= 4;
    dom.aiOperationLog.dataset.state = state;
    dom.aiOperationLogCount.textContent = state === "idle" ? stateLabels.idle
      : `第 ${snap.step} 步 · ${stateLabels[state] || "执行中"}`;

    // Append only new rows, so polling doesn't interrupt scrolling or re-announce history.
    if (newTask) {
      list.replaceChildren();
      list.dataset.task = snap.task_id;
    }
    if (list.lastElementChild?.dataset.kind === "current") list.lastElementChild.remove();
    for (let i = list.childElementCount; i < entries.length; i++) {
      list.appendChild(logRow(entries[i]));
    }
    if (active && (!entries.length || entries[entries.length - 1].step < snap.step)) {
      list.appendChild(logRow({
        step: snap.step, kind: "current",
        action: snap.confirm_question || snap.thought || stateLabels[state],
      }));
    }
    if (follow) list.scrollTop = list.scrollHeight;
  }

  function modelText(tag, text, className) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    node.textContent = text;
    return node;
  }

  function modelTiming(entry) {
    return (entry.elapsed_ms / 1000).toFixed(1) + " 秒";
  }

  function renderModelDetail() {
    const task = aiState.task;
    const log = task?.model_log || [];
    if (!dom.aiModelDialog.open || !log.length) return;
    if (aiState.followModel) aiState.modelIndex = log.length - 1;
    const index = aiState.modelIndex;
    const entry = log[index];
    if (!entry) return;
    const out = entry.output;
    const body = dom.aiModelBody;
    const sameStep = Number(body.dataset.step) === entry.step;
    const scroll = sameStep ? body.scrollTop : 0;
    dom.aiModelStep.value = String(index);
    dom.aiModelPrev.disabled = index === 0;
    dom.aiModelNext.disabled = index === log.length - 1;
    dom.aiModelLatest.setAttribute("aria-pressed", String(aiState.followModel));
    dom.aiModelStop.hidden = !ACTIVE_STATES.has(task.state);
    const result = (task.steps_log || []).filter(row => row.step === entry.step);
    const current = entry.step === task.step && ACTIVE_STATES.has(task.state);
    const feedback = result.map(row => row.action);
    if (current && !result.some(row => row.kind === "action")) feedback.push(stateLabels[task.state]);
    const resultText = feedback.join("\n") || "未记录执行结果";
    const nextObservation = log[index + 1]?.output.observation || "";
    // Polling should not lose text selection or scroll position on earlier steps.
    if (sameStep && body.dataset.feedback === resultText && body.dataset.next === nextObservation) return;
    body.dataset.step = String(entry.step);
    body.dataset.feedback = resultText;
    body.dataset.next = nextObservation;
    body.replaceChildren();
    function field(name, value, tag = "p") {
      if (value) body.append(modelText("h4", name), modelText(tag, value));
    }
    body.append(modelText("p", [task.model, modelTiming(entry), entry.source,
      entry.control_count + " 个控件"].filter(Boolean).join(" · "), "ai-model-meta"));
    field("模型观察", out.observation);
    field("操作意图", out.thought || out.notice || out.summary || entry.error || "模型未提供本步说明");
    field("计划", Array.isArray(out.plan) ? out.plan.join(" → ") : out.plan);
    field("预期结果", out.expected);
    field("截图目标", out.aim);
    if (entry.control) {
      const c = entry.control;
      const checked = typeof c.checked === "boolean" ? (c.checked ? "已选中" : "未选中") : "";
      field("编号对应的控件", [out.ref, c.role, c.target, c.scope, checked].filter(Boolean).join(" · "));
    }
    if (entry.points) {
      const units = {norm_1000: "0–1000", norm_1: "0–1", pixel: "截图像素"};
      const info = entry.points.map(p => p.percent.join("% × ") + "% → (" + p.pixel.join(", ") + ")");
      const unit = units[entry.coord_mode] || entry.coord_mode;
      field("模型最初落点", "截图 " + entry.image.join("×") + " · " + unit +
        (out.coord_mode ? "（模型声明）" : "（默认单位）") +
        "\n桌面 " + entry.screen.join("×") + " · 预计像素\n" + info.join("\n"));
    }
    if (entry.error && out.action) field("定位提示", entry.error);
    field("电脑执行记录", resultText);
    field("下一步模型观察", nextObservation);
    if (out.action) field("模型指令 · 已脱敏", JSON.stringify(out, null, 2), "pre");
    body.scrollTop = scroll;
  }

  function showModel(index, follow = false) {
    const log = aiState.task?.model_log || [];
    if (!log.length) return;
    aiState.modelIndex = Math.max(0, Math.min(index, log.length - 1));
    aiState.followModel = follow;
    if (!dom.aiModelDialog.open) {
      dom.aiModelDialog.showModal();
      dom.aiModelBody.dataset.step = "";
    }
    renderModelDetail();
  }

  function renderModelLog(snap, reset) {
    const list = dom.aiModelLogList;
    if (!list) return;
    const log = snap.model_log || [];
    const follow = reset || list.scrollHeight - list.clientHeight - list.scrollTop <= 4;
    if (reset) {
      list.replaceChildren();
      dom.aiModelStep.replaceChildren();
      if (dom.aiModelDialog.open) dom.aiModelDialog.close();
      dom.aiModelBody.replaceChildren();
      dom.aiModelBody.removeAttribute("data-feedback");
      dom.aiModelBody.removeAttribute("data-next");
      dom.aiModelBody.removeAttribute("data-step");
    }
    dom.aiModelOpen.disabled = !log.length;
    for (let i = list.childElementCount; i < log.length; i++) {
      const entry = log[i];
      const out = entry.output;
      const row = document.createElement("li");
      const button = document.createElement("button");
      button.type = "button";
      button.setAttribute("aria-haspopup", "dialog");
      const summary = out.thought || out.observation || out.summary || entry.error || out.notice || "未提供操作意图";
      const tag = [out.action, out.ref, modelTiming(entry)].filter(Boolean).join(" · ");
      button.append(modelText("span", String(entry.step), "ai-operation-log-step"),
        modelText("span", summary, "ai-model-preview"), modelText("span", tag, "ai-model-tag"));
      button.addEventListener("click", () => showModel(i));
      row.append(button);
      list.append(row);
      dom.aiModelStep.add(new Option("第 " + entry.step + " 步", String(i)));
    }
    if (follow) list.scrollTop = list.scrollHeight;
    renderModelDetail();
  }

  function onTaskEvent(snap) {
    if (!snap || (aiState.task?.updated_at && snap.updated_at <= aiState.task.updated_at)) return;
    const prior = aiState.task;
    const reset = prior?.task_id !== snap.task_id;
    if (snap.model_from) {
      if (reset || snap.model_from > (prior.model_log?.length || 0)) return;
      snap.model_log = prior.model_log.slice(0, snap.model_from).concat(snap.model_log);
    }
    aiState.task = snap;
    const st = snap.state || "idle";
    const running = ACTIVE_STATES.has(st);
    if (dom.aiPermissionDialog.open && (reset || prior?.confirm_id !== snap.confirm_id ||
        ACTIVE_STATES.has(prior?.state) !== running)) dom.aiPermissionDialog.close();
    renderPermission();
    ensureTaskPoll(running);
    renderOperationLog(snap);
    if (st === "waiting_confirm" && prior?.state !== st && dom.aiModelDialog?.open) dom.aiModelDialog.close();
    renderModelLog(snap, reset);

    if (aiState.hudHideTimer) {
      clearTimeout(aiState.hudHideTimer);
      aiState.hudHideTimer = null;
    }
    if (aiState.pillResetTimer) {
      clearTimeout(aiState.pillResetTimer);
      aiState.pillResetTimer = null;
    }

    const stepLabel = formatStepLabel(snap);
    if (running) {
      const detail = String(snap.thought || snap.summary || "正在分析画面...").trim();
      aiState.topPillOverride = {
        active: true,
        kind: "running",
        text: `${stepLabel} · ${detail}`,
      };
      if (dom.aiPromptInput) {
        dom.aiPromptInput.placeholder = `${stepLabel} · ${detail}`;
      }
    } else if (st === "completed") {
      const doneText = String(snap.summary || snap.thought || "已完成指令").trim();
      aiState.topPillOverride = {
        active: true,
        kind: "done",
        text: `✓ ${doneText}`,
      };
      if (dom.aiPromptInput) {
        dom.aiPromptInput.placeholder = DEFAULT_PROMPT_PLACEHOLDER;
      }
      aiState.pillResetTimer = setTimeout(() => {
        if (!isTaskRunning()) {
          aiState.topPillOverride = null;
          notifyRemotePillRefresh();
        }
      }, 4500);
    } else if (st === "error" || st === "stopped") {
      const errText = String(snap.error || snap.summary || "已停止").trim();
      aiState.topPillOverride = {
        active: true,
        kind: st === "error" ? "error" : "done",
        text: errText,
      };
      if (st === "error" && errText && !aiState.aiMode) {
        const errKey = `${snap.task_id || ""}:${snap.step || 0}:${errText}`;
        if (aiState.lastErrorToastKey !== errKey) {
          aiState.lastErrorToastKey = errKey;
          toast(`AI 执行异常：${errText}`);
        }
      }
      if (dom.aiPromptInput) {
        dom.aiPromptInput.placeholder = DEFAULT_PROMPT_PLACEHOLDER;
        if (st === "error" && !dom.aiPromptInput.value && aiState.lastSubmittedPrompt) {
          dom.aiPromptInput.value = aiState.lastSubmittedPrompt;
        }
      }
      aiState.pillResetTimer = setTimeout(() => {
        if (!isTaskRunning()) {
          aiState.topPillOverride = null;
          notifyRemotePillRefresh();
        }
      }, 6500);
    } else {
      aiState.topPillOverride = null;
      if (dom.aiPromptInput) {
        dom.aiPromptInput.placeholder = DEFAULT_PROMPT_PLACEHOLDER;
      }
    }
    notifyRemotePillRefresh();

    if (dom.aiTargetReticle) {
      if (running && typeof snap.target_x === "number" && typeof snap.target_y === "number") {
        dom.aiTargetReticle.hidden = false;
        dom.aiTargetReticle.style.left = `${(snap.target_x * 100).toFixed(2)}%`;
        dom.aiTargetReticle.style.top = `${(snap.target_y * 100).toFixed(2)}%`;
      } else {
        dom.aiTargetReticle.hidden = true;
      }
    }

    if (dom.aiTelemetryHud) {
      if (st === "idle") {
        dom.aiTelemetryHud.hidden = true;
      } else {
        dom.aiTelemetryHud.hidden = false;
        dom.aiTelemetryHud.classList.toggle("is-done", st === "completed");
        dom.aiTelemetryHud.classList.toggle("is-error", st === "error" || st === "stopped");
        if (dom.aiHudStep) {
          dom.aiHudStep.textContent = formatStepLabel(snap).replace(/^AI\s+/, "");
        }
        if (dom.aiHudText) {
          dom.aiHudText.textContent = snap.error || snap.summary || snap.thought || "执行中...";
        }
        if (dom.aiHudStopBtn) {
          dom.aiHudStopBtn.hidden = !running;
        }
        if (!running) {
          aiState.hudHideTimer = setTimeout(() => {
            if (!isTaskRunning() && dom.aiTelemetryHud) {
              dom.aiTelemetryHud.hidden = true;
            }
          }, 5500);
        }
      }
    }

    if (dom.aiConfirmCard) {
      if (st === "waiting_confirm") {
        dom.aiConfirmCard.hidden = false;
        if (dom.aiConfirmTitle) {
          dom.aiConfirmTitle.textContent = snap.confirm_question || "AI 请求确认执行下一步敏感操作";
        }
      } else {
        dom.aiConfirmCard.hidden = true;
      }
    }

    if (dom.aiRunBtn) {
      dom.aiRunBtn.textContent = running ? "停止" : "执行";
      dom.aiRunBtn.setAttribute("aria-label", running ? "停止 AI 任务" : "执行 AI 指令");
      dom.aiRunBtn.classList.toggle("is-stop", running);
    }
  }

  // ==================== Event Wiring ====================

  function bindEvents() {
    dom.aiPermissionBtn.addEventListener("click", openPermission);
    dom.aiConfirmAllBtn.addEventListener("click", openPermission);
    dom.aiPermissionClose.addEventListener("click", () => dom.aiPermissionDialog.close());
    for (const button of dom.aiPermissionDialog.querySelectorAll("[data-permission]")) {
      button.addEventListener("click", () => choosePermission(button.dataset.permission === "all"));
    }
    dom.aiModelOpen.addEventListener("click", () => showModel(0, true));
    dom.aiModelPrev.addEventListener("click", () => showModel(aiState.modelIndex - 1));
    dom.aiModelNext.addEventListener("click", () => showModel(aiState.modelIndex + 1));
    dom.aiModelStep.addEventListener("change", () => showModel(Number(dom.aiModelStep.value)));
    dom.aiModelLatest.addEventListener("click", () => showModel(aiState.modelIndex, !aiState.followModel));
    dom.aiModelClose.addEventListener("click", () => dom.aiModelDialog.close());
    dom.aiModelStop.addEventListener("click", () => {
      dom.aiModelDialog.close();
      stopAiTask("已从模型输出面板停止任务");
    });
    if (dom.aiOpenBrowser) dom.aiOpenBrowser.addEventListener("click", openAiBrowser);
    if (dom.ctrlModeManualBtn) {
      dom.ctrlModeManualBtn.addEventListener("click", () => setControlMode(false));
    }
    if (dom.ctrlModeAiBtn) {
      dom.ctrlModeAiBtn.addEventListener("click", () => setControlMode(true));
    }
    if (dom.remoteLivePill) {
      dom.remoteLivePill.addEventListener("click", () => {
        if (aiState.topPillOverride && aiState.topPillOverride.text) {
          toast(aiState.topPillOverride.text);
        }
      });
    }

    if (dom.aiHoldTalkBtn) {
      dom.aiHoldTalkBtn.addEventListener("contextmenu", (e) => e.preventDefault());
      dom.aiHoldTalkBtn.addEventListener("pointerdown", (e) => {
        if (e.button && e.button !== 0) return;
        e.preventDefault();
        if (aiState.recording) {
          finishVoiceRecording(false);
          return;
        }
        aiState.pressStartedAt = performance.now();
        try {
          dom.aiHoldTalkBtn.setPointerCapture(e.pointerId);
        } catch (_) {}
        startVoiceRecording();
      });

      const onRelease = (e) => {
        if (!aiState.recording) return;
        const heldMs = performance.now() - aiState.pressStartedAt;
        if (heldMs < 300) {
          if (dom.aiMicBtnLabel) dom.aiMicBtnLabel.textContent = "点击发送";
          return;
        }
        e.preventDefault();
        finishVoiceRecording(false);
      };
      dom.aiHoldTalkBtn.addEventListener("pointerup", onRelease);
      dom.aiHoldTalkBtn.addEventListener("pointercancel", () => finishVoiceRecording(true));
    }

    if (dom.aiRunBtn) {
      dom.aiRunBtn.addEventListener("click", () => submitAiInstruction());
    }
    if (dom.aiPromptInput) {
      dom.aiPromptInput.addEventListener("keydown", (e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          submitAiInstruction();
        }
      });
    }
    if (dom.aiHudStopBtn) {
      dom.aiHudStopBtn.addEventListener("click", () => stopAiTask("已点击停止并接管控制权"));
    }
    if (dom.aiConfirmApproveBtn) {
      dom.aiConfirmApproveBtn.addEventListener("click", () => answerConfirmation(true));
    }
    if (dom.aiConfirmRejectBtn) {
      dom.aiConfirmRejectBtn.addEventListener("click", () => answerConfirmation(false));
    }
    if (dom.aiOperationLogToggle && dom.aiOperationLogList) {
      dom.aiOperationLogToggle.addEventListener("click", () => {
        const collapsed = dom.aiOperationLogList.hidden;
        dom.aiOperationLogList.hidden = !collapsed;
        dom.aiModelLogList.hidden = !collapsed;
        dom.aiOperationLogToggleLabel.textContent = collapsed ? "收起" : "展开";
        if (collapsed) dom.aiOperationLogList.scrollTop = dom.aiOperationLogList.scrollHeight;
        if (collapsed) dom.aiModelLogList.scrollTop = dom.aiModelLogList.scrollHeight;
        dom.aiOperationLogToggle.setAttribute("aria-expanded", collapsed ? "true" : "false");
      });
    }

    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && isTaskRunning()) {
        e.preventDefault();
        stopAiTask("已按 Esc 急停并接管");
      }
    });
  }

  function init() {
    initDom();
    if (!dom.remoteAiDrawer) return;
    bindEvents();
    renderPermission();
    renderOperationLog({state: "idle", task_id: ""});
    for (const list of [dom.aiOperationLogList, dom.aiModelLogList]) {
      if (!window.ResizeObserver || !list) continue;
      let oldHeight = 0;
      new ResizeObserver(() => {
        if (!list.clientHeight) return;
        if (!oldHeight || list.scrollHeight - list.scrollTop - oldHeight <= 4) {
          list.scrollTop = list.scrollHeight;
        }
        oldHeight = list.clientHeight;
      }).observe(list);
    }
    document.addEventListener("visibilitychange", refreshTask);
    try {
      const savedMode = localStorage.getItem(CTRL_MODE_STORAGE_KEY);
      if (savedMode === "ai") {
        setControlMode(true, { persist: false });
      }
    } catch (_) {}
  }

  window.LanBridgeAI = {
    isRunning: isTaskRunning,
    isAiMode: () => aiState.aiMode,
    setMode: (mode) => setControlMode(mode === "ai"),
    getTopPillStatus: () => aiState.topPillOverride,
    closeDrawer: () => {},
    refreshTask,
    onRemoteConnected,
    onRemoteDisconnected: () => {
      aiState.lastSubmittedPrompt = "";
      if (dom.aiPermissionDialog.open) dom.aiPermissionDialog.close();
      onTaskEvent({ state: "idle", task_id: "" });
    },
    onConfigEvent: () => {},
    onAppReady: () => {},
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
