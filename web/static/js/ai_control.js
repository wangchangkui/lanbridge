(function () {
  "use strict";

  const CTRL_MODE_STORAGE_KEY = "lanbridge_remote_ctrl_mode_v1";
  const DEFAULT_PROMPT_PLACEHOLDER = "输入指令或追问…";
  const ACTIVE_STATES = new Set(["transcribing", "thinking", "aiming", "acting", "waiting_confirm", "paused"]);
  const conversation = (() => {
    const key = "lanbridge_conversation_v1";
    try {
      const saved = localStorage.getItem(key);
      if (/^[0-9a-f]{32}$/.test(saved)) return saved;
    } catch (_) {}
    const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), x => x.toString(16).padStart(2, "0")).join("");
    try { localStorage.setItem(key, id); } catch (_) {}
    return id;
  })();
  const NativeSpeechRecognition = window.SpeechRecognition || window.webkitSpeechRecognition || null;

  const aiState = {
    aiMode: false,
    task: null,
    permissionPending: false,
    modelIndex: 0,
    followModel: true,
    topPillOverride: null,
    lastErrorToastKey: "",
    guide: null,
    capabilities: {},
    messageStamp: "",
    voiceTarget: null,
    voicePause: null,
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
    headers["X-LanBridge-Conversation"] = conversation;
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
    try {
      const data = await aiFetchJson("/api/ai/capabilities");
      const c = data.capabilities || {};
      aiState.capabilities = c;
      const linuxBlocked = c.linux_input && !(c.linux_input.xdotool && c.linux_input.display);
      qs("aiQuickPanel").querySelector("p").textContent = linuxBlocked
        ? "此电脑缺少 X11 图形会话或 xdotool，暂时无法使用本机快捷指令。"
        : "点击后直接操作当前窗口，不调用模型。网页指令需要浏览器位于前台。";
      for (const button of document.querySelectorAll("[data-quick]")) button.disabled = Boolean(linuxBlocked);
      renderOptions();
      const level = qs("aiWindowsPermission");
      if (level) {
        level.hidden = c.platform !== "win32";
        level.textContent = c.windows_uia?.admin
          ? "Windows · 管理员。退出电脑端后正常打开可恢复普通权限。"
          : "Windows · 普通权限。控制管理员窗口时，请在电脑端设置中点「以管理员身份重启」。";
        if (c.windows_uia?.target_higher) level.textContent += " 当前窗口权限更高。";
      }
    } catch (_) {
      // Retain the last known settings if the capabilities request fails.
    }
  }

  function setControlMode(enableAi, opts) {
    const isAi = Boolean(enableAi);
    const persist = !opts || opts.persist !== false;
    aiState.aiMode = isAi;
    if (!isAi && dom.aiPermissionDialog?.open) dom.aiPermissionDialog.close();
    if (!isAi) frameViewer.close();
    if (!isAi && dom.aiModelDialog?.open) dom.aiModelDialog.close();
    if (!isAi && qs("aiToolsDialog").open) qs("aiToolsDialog").close();
    if (!isAi) window.LanBridgeSchedules?.closeDialogs();
    if (!isAi) closeReplay();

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
      if (window.LanBridgeRemote?.isConnected()) {
        onRemoteConnected();
        window.LanBridgeSchedules?.onRemoteConnected();
      }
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

    aiState.voiceTarget = isTaskRunning() ? aiState.task.task_id : "";
    aiState.voicePause = aiState.voiceTarget && aiState.task.state !== "paused"
      ? control("pause") : Promise.resolve(true);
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
          if (aiState.speechRec !== rec) return;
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
          sendVoice(spoken, aiState.voiceTarget, aiState.voicePause);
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

    const {voiceTarget, voicePause} = aiState;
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
      fd.append("auto_execute", "0");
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

      if (data.text) await sendVoice(data.text, voiceTarget, voicePause);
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
    const label = !aiState.task ? "操作权限" : allowed ? "全部允许" : "逐次确认";
    dom.aiPermissionLabel.textContent = label;
    dom.aiPermissionBtn.setAttribute("aria-label", aiState.task ? "操作权限，当前" + label : label);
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

  async function sendVoice(text, target, paused) {
    const ready = await paused;
    if (!window.LanBridgeRemote?.isConnected() || !aiState.aiMode) return;
    dom.aiPromptInput.value = text;
    if (!ready || (isTaskRunning() ? aiState.task.task_id : "") !== target) {
      toast("任务已变化，请检查语音内容后重新发送");
      return;
    }
    await submitAiInstruction(text);
  }

  async function submitAiInstruction(customText, { replay = false } = {}) {
    if (dom.aiRunBtn.disabled) return;
    if (replay && (isTaskRunning() || !window.LanBridgeRemote?.isConnected() || !aiState.aiMode)) return;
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
      if (isTaskRunning()) {
        if (await control("steer", {text})) dom.aiPromptInput.value = "";
        return;
      }
      const data = await aiFetchJson("/api/ai/start", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ instruction: text, monitor: monId, guide_id: replay ? "" : aiState.guide?.id || "" }),
      });
      if (!replay) {
        if (dom.aiPromptInput.value.trim() === text) dom.aiPromptInput.value = "";
        selectGuide(null);
      } else {
        qs("aiToolsDialog").close();
        chatPanel(false);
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
    acting: "执行中", waiting_confirm: "等待确认", paused: "已暂停", completed: "已完成", stopped: "已停止", error: "执行失败",
  };

  function logRow(entry) {
    const row = document.createElement("li");
    row.className = "ai-operation-log-entry";
    row.dataset.step = String(entry.step);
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
    // A frame can arrive after its first log entry, or age out before the text.
    const steps = new Set(Object.keys(snap.frames || {}));
    qs("aiFramesOpen").hidden = dom.aiOperationLog.hidden || !steps.size;
    // Entries are chronological. Stop scanning once all retained steps are covered.
    for (const old of list.querySelectorAll(".ai-step-frame")) {
      if (!steps.has(old.closest("li").dataset.step)) old.remove();
    }
    for (const row of list.children) {
      if (!steps.size) break;
      const id = row.dataset.step;
      if (steps.delete(id) && !row.querySelector(".ai-step-frame")) {
        const open = modelText("button", "看图", "ai-step-frame");
        open.type = "button";
        open.setAttribute("aria-label", "查看第 " + id + " 步截图");
        open.setAttribute("aria-haspopup", "dialog");
        open.addEventListener("click", () => frameViewer.show(id));
        row.querySelector(".ai-operation-log-detail").append(open);
      }
    }
    if (follow) list.scrollTop = list.scrollHeight;
  }

  function modelText(tag, text, className) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    node.textContent = text;
    return node;
  }

  let frameViewer;

  function createFrameViewer() {
    const el = {};
    for (const name of ["Dialog", "Close", "Stop", "Step", "Prev", "Next", "Screen", "Crop", "Marks",
      "Stage", "Sheet", "Image", "Overlay", "Size", "Status", "Minus", "Fit", "Plus", "Info", "Legend", "Notes"]) {
      el[name] = qs("aiFrame" + name);
    }
    let step, kind, request, url, key, focus, noteStamp;
    let zoom = 1;
    let marks = true;

    function release() {
      request?.abort();
      request = key = null;
      el.Image.removeAttribute("src");
      if (url) URL.revokeObjectURL(url);
      url = null;
      el.Sheet.hidden = true;
      el.Size.textContent = "";
      el.Status.textContent = "";
    }

    function close() {
      if (el.Dialog.open) el.Dialog.close();
      release();
      el.Notes.replaceChildren();
      noteStamp = "";
      el.Overlay.replaceChildren();
      el.Legend.replaceChildren();
      el.Step.replaceChildren();
      el.Step.removeAttribute("data-steps");
    }

    function resize(factor = zoom, center) {
      if (el.Sheet.hidden || !el.Image.naturalWidth) return;
      zoom = Math.min(12, Math.max(1, factor));
      const w = el.Image.naturalWidth, h = el.Image.naturalHeight;
      const width = el.Stage.clientWidth, height = el.Stage.clientHeight;
      const scale = Math.min(width / w, height / h) * zoom;
      el.Sheet.style.width = w * scale + "px";
      el.Sheet.style.height = h * scale + "px";
      if (center) {
        el.Stage.scrollLeft = w * scale * center[0] / 100 - width / 2;
        el.Stage.scrollTop = h * scale * center[1] / 100 - height / 2;
      }
      el.Minus.disabled = zoom === 1;
      el.Plus.disabled = zoom >= 12;
      el.Fit.textContent = zoom === 1 ? "适应" : zoom + "×";
    }

    async function loadFrame(path, monitor) {
      release();
      key = path;
      const controller = request = new AbortController();
      el.Status.textContent = "正在加载截图…";
      el.Minus.disabled = el.Plus.disabled = true;
      el.Fit.textContent = "适应";
      zoom = 1;
      try {
        const response = await fetch(path, {
          headers: getAuthHeaders(), cache: "no-store", signal: controller.signal,
        });
        if (!response.ok) throw new Error(response.status === 404 ? "截图已过期或被清除" : "无法读取截图");
        const blob = await response.blob();
        if (request !== controller) return;
        el.Image.alt = "第 " + step + " 步 · " + (kind === "screen" ? "整屏" : el.Crop.textContent);
        el.Image.src = url = URL.createObjectURL(blob);
        await el.Image.decode();
        if (request !== controller) return;
        el.Status.textContent = "";
        el.Size.textContent = "显示器 " + (monitor + 1) + " · " + el.Image.naturalWidth + "×" + el.Image.naturalHeight;
        el.Sheet.hidden = false;
        resize(1, [50, 50]);
      } catch (err) {
        if (request !== controller) return;
        release();
        el.Status.textContent = err.message || "截图加载失败，请重新打开";
      }
    }

    function annotate(meta, entry, rows) {
      el.Overlay.replaceChildren();
      el.Legend.replaceChildren();
      const areas = meta.areas || [];
      const verified = rows.find(r => r.kind === "observation" && r.x != null && r.y != null);
      const points = (entry?.points || []).map(p => p.percent);
      const checked = verified && [verified.x * 100, verified.y * 100];
      focus = [50, 50];
      function legend(text, type) {
        el.Legend.append(modelText("span", text, type));
      }
      function marker(text, type, x, y) {
        const node = modelText("span", text, type);
        node.style.left = x + "%";
        node.style.top = y + "%";
        el.Overlay.append(node);
        return node;
      }
      if (kind === "screen") {
        areas.forEach(([x, y, w, h], index) => {
          const box = marker(areas.length > 1 ? index + 1 : "", "frame-area", x, y);
          box.style.width = w + "%";
          box.style.height = h + "%";
        });
        if (areas.length) legend(meta.detail ? "⛶ 阅读范围" : "⛶ 复核范围", "frame-area");
        if (entry?.target_box) {
          const [x, y, w, h] = entry.target_box;
          const box = marker("", "frame-bound", x, y);
          box.style.width = w + "%";
          box.style.height = h + "%";
          legend("□ 模型目标框", "frame-bound");
        }
      }
      function point(pair, type, label) {
        if (!pair) return;
        let [x, y] = pair;
        if (kind !== "screen") {
          // ClickView may vertically stack two crops from different desktop regions.
          const i = areas.findIndex(([l,t,w,h]) => x >= l && x <= l+w && y >= t && y <= t+h);
          if (i < 0) return;
          const [l,t,w,h] = areas[i];
          x = (x-l) * 100 / w;
          y = (i + (y-t) / h) * 100 / areas.length;
        }
        focus = [x, y];
        marker("", type, x, y);
        legend(label, type);
      }
      point(points[0], "frame-proposal", "◎ 模型建议点");
      point(points[1], "frame-proposal", "◎ 拖动终点");
      point(checked, "frame-checked", "● 复核通过位置");
      el.Marks.hidden = !el.Overlay.childElementCount;
      el.Marks.setAttribute("aria-pressed", String(marks));
      el.Legend.hidden = el.Overlay.hidden = !marks;
    }

    function refresh() {
      if (!el.Dialog.open) return;
      const task = aiState.task;
      const meta = task.frames?.[step];
      if (!meta) {
        close();
        toast("该步截图已清除");
        return;
      }
      const steps = Object.keys(task.frames);
      const logs = task.steps_log || [];
      const stepStamp = steps.join() + "/" + logs.length;
      if (el.Step.dataset.steps !== stepStamp) {
        const labels = {retry:"重试", error:"失败", stopped:"停止", completed:"完成"};
        const lastKind = new Map(logs.map(r => [String(r.step), r.kind]));
        el.Step.replaceChildren(...steps.map(s => {
          const label = labels[lastKind.get(s)];
          return new Option("第 " + s + " 步" + (label ? " · " + label : ""), s);
        }));
        el.Step.dataset.steps = stepStamp;
      }
      el.Step.value = step;
      el.Prev.disabled = step === steps[0];
      el.Next.disabled = step === steps[steps.length-1];
      el.Stop.hidden = !ACTIVE_STATES.has(task.state);
      el.Crop.hidden = !(meta.review || meta.detail);
      el.Crop.textContent = meta.review ? "局部复核" : "放大阅读";
      if (!meta[kind]) kind = "screen";
      el.Screen.setAttribute("aria-pressed", String(kind === "screen"));
      el.Crop.setAttribute("aria-pressed", String(kind !== "screen"));
      const entry = task.model_log?.find(r => String(r.step) === step);
      const rows = logs.filter(r => String(r.step) === step);
      annotate(meta, entry, rows);
      const path = "/api/ai/frame/" + encodeURIComponent(task.task_id) + "/" + step + "/" + kind + "/" + meta[kind];
      if (path !== key) {
        el.Info.scrollTop = 0;
        loadFrame(path, Number(meta.monitor_id || 0));
      }
      const notes = [];
      if (kind === "review" && meta.areas?.length > 1) notes.push(["上下两块依次对应整屏标记 1、2", "hint"]);
      const target = entry?.output?.aim || entry?.output?.target;
      if (target) notes.push(["目标 · " + target, "target"]);
      if (entry?.error) notes.push([entry.error, "error"]);
      for (const r of rows) notes.push([r.action, r.kind]);
      if (String(task.step) === step) {
        const reason = task.error || (task.state === "paused" && task.thought);
        if (reason && !rows.some(r => r.action === reason)) notes.push([reason, task.error ? "error" : "retry"]);
      }
      if (!notes.length) notes.push([stateLabels[task.state] || "等待本步结果", "hint"]);
      const stamp = JSON.stringify(notes);
      if (noteStamp !== stamp) {
        el.Notes.replaceChildren(...notes.map(([text, type]) => modelText("p", text, type)));
        noteStamp = stamp;
      }
    }

    function show(id) {
      step = String(id);
      kind = "screen";
      if (!el.Dialog.open) {
        el.Dialog.showModal();
        marks = true;
      }
      refresh();
    }

    el.Close.onclick = close;
    el.Dialog.addEventListener("close", () => { if (!el.Dialog.open) close(); });
    el.Stop.onclick = () => {
      close();
      if (dom.aiModelDialog.open) dom.aiModelDialog.close();
      stopAiTask("已从截图面板停止任务");
    };
    el.Step.onchange = () => show(el.Step.value);
    el.Prev.onclick = () => show(el.Step.options[el.Step.selectedIndex - 1].value);
    el.Next.onclick = () => show(el.Step.options[el.Step.selectedIndex + 1].value);
    el.Screen.onclick = () => show(step);
    el.Crop.onclick = () => { kind = aiState.task.frames[step].review ? "review" : "detail"; refresh(); };
    el.Marks.onclick = () => { marks = !marks; refresh(); };
    el.Plus.onclick = () => resize(zoom * 2, focus);
    el.Minus.onclick = () => resize(zoom === 12 ? 8 : zoom / 2, focus);
    el.Fit.onclick = () => resize(1, focus);
    el.Sheet.ondblclick = e => {
      const r = el.Sheet.getBoundingClientRect();
      resize(zoom === 1 ? 4 : 1, [100 * (e.clientX-r.left)/r.width, 100 * (e.clientY-r.top)/r.height]);
    };
    if (window.ResizeObserver) new ResizeObserver(() => resize()).observe(el.Stage);
    return {show, refresh, close};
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
    qs("aiModelFrame").hidden = !task.frames?.[entry.step];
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
    if (entry.image && entry.screen) {
      field("本步分析范围", "显示器 " + (Number(entry.monitor_id || 0) + 1) + " · 整屏 " +
        entry.screen.join("×") + " · 发送给主模型 " + entry.image.join("×"));
    }
    field("模型观察", out.observation);
    field("截图定位", entry.calibration);
    field("规划方式", entry.planning);
    if (entry.progress?.[1]) field("本步开始时", "已核实 " + entry.progress.join(" / ") + " 个检查点");
    field("电脑复查", entry.feedback);
    field("恢复策略", entry.recovery);
    if (out.reasoning) field("深度思考过程", out.reasoning, "pre");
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
      const streamTag = entry.planning && entry.planning.startsWith("Freefall") ? "流式" : "完整回复";
      const thinkTag = out.reasoning ? "深度思考" : "";
      const tag = [out.action, out.ref, thinkTag, streamTag, modelTiming(entry)].filter(Boolean).join(" · ");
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

  async function control(action, fields = {}) {
    const error = qs("aiToolsError");
    error.textContent = "";
    try {
      const data = await aiFetchJson("/api/ai/control", {
        method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({action, task_id: aiState.task?.task_id || "", ...fields}),
      });
      if (!window.LanBridgeRemote?.isConnected()) return false;
      onTaskEvent(data.task);
      return true;
    } catch (err) {
      if (qs("aiToolsDialog").open) error.textContent = err.message;
      else toast(err.message);
      refreshTask();
      return false;
    }
  }

  function chatPanel(mode) {
    const view = mode === true || mode === "log" ? "log" : mode === "schedule" ? "schedule" : "chat";
    qs("aiChatTab").setAttribute("aria-pressed", String(view === "chat"));
    qs("aiLogTab").setAttribute("aria-pressed", String(view === "log"));
    qs("aiChat").hidden = view !== "chat";
    dom.aiOperationLog.hidden = view !== "log";
    qs("aiFramesOpen").hidden = view !== "log" || !Object.keys(aiState.task?.frames || {}).length;
    if (dom.remoteAiDrawer) {
      dom.remoteAiDrawer.classList.toggle("is-schedules-open", view === "schedule");
    }
    window.LanBridgeSchedules?.setVisible(view === "schedule");
    window.LanBridgeRemote?.fitLayout?.();
  }

  function selectGuide(guide) {
    aiState.guide = guide;
    qs("aiGuideBtn").textContent = guide ? "取消经验" : "经验";
    if (guide) {
      chatPanel(false);
      dom.aiPromptInput.value = guide.goal;
      dom.aiPromptInput.focus();
      toast("已选用「" + guide.name + "」，可修改目标后发送");
    }
  }

  function closeReplay() {
    qs("aiReplayDialog").close();
    qs("aiReplayText").textContent = "";
  }

  function messageBubble(row) {
    if (row.role !== "user") return modelText("div", row.text, "ai-reply");
    const line = document.createElement("div");
    line.className = "ai-user-line";
    if (row.replayable) {
      const button = qs("aiReplayTemplate").content.firstElementChild.cloneNode(true);
      button.onclick = () => {
        if (isTaskRunning() || dom.aiRunBtn.disabled) return;
        qs("aiReplayText").textContent = row.text;
        qs("aiReplayDialog").showModal();
        qs("aiReplayText").scrollTop = 0;
      };
      line.append(button);
    }
    line.append(modelText("div", row.text, "ai-sent"));
    return line;
  }

  function renderHistory(rows) {
    const list = qs("aiHistoryList");
    list.replaceChildren(...rows.map(messageBubble));
    qs("aiHistoryEmpty").hidden = rows.length > 0;
    list.hidden = !rows.length;
    list.scrollTop = list.scrollHeight;
  }

  function renderChat(task, reset) {
    const chat = qs("aiChat");
    const active = isTaskRunning();
    const own = task.own_task !== false;
    const follow = reset || chat.scrollHeight - chat.scrollTop - chat.clientHeight < 16;
    const rows = task.messages || [];
    const stamp = JSON.stringify(rows);
    if (active || reset || stamp !== aiState.messageStamp) closeReplay();
    if (stamp !== aiState.messageStamp) {
      qs("aiMessages").replaceChildren(...rows.map(messageBubble));
      if (qs("aiToolsDialog").open && !qs("aiHistoryPanel").hidden) renderHistory(rows);
      aiState.messageStamp = stamp;
    }
    qs("aiHistoryBtn").hidden = active;
    for (const button of qs("aiMessages").querySelectorAll(".ai-replay")) button.disabled = active;
    qs("aiWelcome").hidden = Boolean(rows.length || active);
    qs("aiLiveReply").hidden = !active;
    const live = own ? (task.confirm_question || task.thought || stateLabels[task.state]) : "其他设备正在操作电脑";
    if (qs("aiLiveReply").textContent !== live) qs("aiLiveReply").textContent = live;
    if (follow) chat.scrollTop = chat.scrollHeight;
    qs("aiChatState").textContent = active ? stateLabels[task.state]
      : task.local_command ? "本机 · " + stateLabels[task.state] : stateLabels[task.state] || "就绪";
    qs("aiChatState").dataset.state = task.state;
    qs("aiQuickBtn").hidden = qs("aiGuideBtn").hidden = active;
    qs("aiStopBtn").hidden = !active;
    qs("aiPauseBtn").hidden = !active || !own;
    qs("aiPauseBtn").textContent = task.state === "paused" ? "继续" : "暂停";
    if (active && qs("aiToolsDialog").open &&
        (qs("aiOptionsPanel").hidden || task.state === "waiting_confirm")) qs("aiToolsDialog").close();
    renderOptions();
  }

  function renderOptions() {
    const task = aiState.task || {};
    const c = aiState.capabilities;
    const busy = isTaskRunning();
    qs("aiModelNames").textContent = "主模型 · " + (c.primary_model || task.model || "请在电脑端配置")
      + "　独立决策 · " + (c.decision_model ? c.decision_model + "（按需另发整屏和目标）" : "仅本地规则");
    qs("aiWatchNote").textContent = "操作后在本机检测变化，画面稳定后继续。" +
      (task.watch_frames ? "本次采样 " + task.watch_frames + " 帧，检测到 " + task.watch_changes + " 次变化。" : "");
    qs("aiReviewNote").textContent = c.review_model
      ? c.review_model + " · 需要核对位置或细节时发送局部截图。"
      : "在电脑端 AI 模型设置中添加第二个视觉模型，选为辅助模型并保存。";
    function toggle(id, checked, available) {
      const button = qs(id);
      button.disabled = busy || !available;
      button.setAttribute("aria-checked", String(checked));
      button.textContent = !available ? "未配置" : checked ? "已开启" : "已关闭";
    }
    toggle("aiWatchBtn", task.watch_enabled !== false, true);
    toggle("aiReviewBtn", Boolean(c.review_model && task.review_enabled !== false), !!c.review_model);
    toggle("aiFullTextBtn", task.full_text === true, typeof task.full_text === "boolean");
    qs("aiClearBtn").disabled = busy;
  }

  function renderGuides() {
    const task = aiState.task || {};
    const list = qs("aiGuides");
    list.replaceChildren();
    qs("aiGuideForm").hidden = !task.savable;
    qs("aiGuideForm").dataset.task = task.task_id || "";
    qs("aiSaveHint").hidden = Boolean(task.savable);
    qs("aiGuideName").value = "";
    qs("aiGuideGoal").value = (task.guide_goal || task.instruction || "").slice(0, 500);
    qs("aiGuidePreview").textContent = (task.guide_steps || []).join(" → ") || "只保存目标";
    for (const g of task.guides || []) {
      const row = document.createElement("div");
      row.className = "ai-pref";
      const use = modelText("button", g.name, "ai-use-guide");
      use.type = "button";
      use.append(modelText("small", g.goal), modelText("small", g.steps.join(" → ")));
      use.addEventListener("click", () => { qs("aiToolsDialog").close(); selectGuide(g); });
      const del = modelText("button", "删除");
      del.type = "button";
      del.addEventListener("click", async () => {
        if (confirm("确定删除经验「" + g.name + "」？") && await control("delete", {guide_id: g.id})) {
          renderGuides();
        }
      });
      row.append(use, del);
      list.append(row);
    }
  }

  function openTools(panel, title) {
    for (const name of ["Quick", "Guide", "Options", "History"]) qs("ai" + name + "Panel").hidden = panel !== name;
    qs("aiToolsTitle").textContent = title;
    qs("aiToolsError").textContent = "";
    if (panel === "Guide") renderGuides();
    if (panel === "Options") { renderOptions(); refreshAiCapabilities(); }
    qs("aiToolsDialog").showModal();
    if (panel === "History") renderHistory(aiState.task?.messages || []);
  }

  function bindChat() {
    const dialog = qs("aiToolsDialog");
    qs("aiChatTab").onclick = () => chatPanel("chat");
    qs("aiLogTab").onclick = () => chatPanel("log");
    const schedTab = qs("aiScheduleTab");
    if (schedTab) schedTab.onclick = () => chatPanel("schedule");
    qs("aiHistoryBtn").onclick = () => openTools("History", "历史对话");
    dialog.addEventListener("close", () => qs("aiHistoryList").replaceChildren());
    qs("aiReplayCancel").onclick = closeReplay;
    qs("aiReplayDialog").addEventListener("cancel", closeReplay);
    qs("aiReplayConfirm").onclick = () => {
      if (!qs("aiReplayDialog").open) return;
      const text = qs("aiReplayText").textContent;
      closeReplay();
      submitAiInstruction(text, { replay: true });
    };
    qs("aiPauseBtn").onclick = () => control(aiState.task?.state === "paused" ? "resume" : "pause");
    qs("aiStopBtn").onclick = () => stopAiTask();
    qs("aiOptionsBtn").onclick = () => openTools("Options", "对话设置");
    qs("aiToolsClose").onclick = () => dialog.close();
    qs("aiQuickBtn").onclick = () => openTools("Quick", "本机快捷指令");
    qs("aiGuideBtn").onclick = () => aiState.guide ? selectGuide(null) : openTools("Guide", "任务经验");
    qs("aiWatchBtn").onclick = () => control(aiState.task?.watch_enabled === false ? "watch_on" : "watch_off");
    qs("aiReviewBtn").onclick = () => control(aiState.task?.review_enabled === false ? "review_on" : "review_off");
    qs("aiFullTextBtn").onclick = async () => {
      const disable = aiState.task?.full_text;
      if (disable && !confirm("关闭后将清空当前对话和操作记录。已保存的经验仍保留在电脑上。")) return;
      qs("aiFullTextBtn").disabled = true;
      if (await control(disable ? "full_text_off" : "full_text_on")) {
        if (disable) {
          selectGuide(null);
          dom.aiPromptInput.value = "";
          renderGuides();
        }
      }
      renderOptions();
    };
    qs("aiClearBtn").onclick = async () => {
      if (!confirm("清空当前对话和任务记录？已保存的经验将保留。")) return;
      if (await control("clear")) {
        dialog.close();
        chatPanel(false);
        selectGuide(null);
        dom.aiPromptInput.value = "";
      }
    };
    qs("aiGuideForm").onsubmit = async e => {
      e.preventDefault();
      qs("aiSaveBtn").disabled = true;
      const saved = await control("save", {
        task_id: e.target.dataset.task, name: qs("aiGuideName").value, text: qs("aiGuideGoal").value,
      });
      qs("aiSaveBtn").disabled = false;
      if (saved) { dialog.close(); toast("经验已保存，点「经验」可再次使用"); }
    };
    for (const text of ["往上滚", "往下滚", "再来一点", "回到顶部", "滚到底部", "刷新网页",
      "上一个标签页", "下一个标签页", "新建标签页", "放大网页", "缩小网页", "返回上一页"]) {
      const btn = modelText("button", text);
      btn.type = "button";
      btn.dataset.quick = text;
      qs("aiQuickList").append(btn);
    }
    for (const btn of document.querySelectorAll("[data-quick]")) {
      btn.onclick = () => {
        if (isTaskRunning()) return;
        dialog.close();
        selectGuide(null);
        chatPanel(false);
        submitAiInstruction(btn.dataset.quick);
      };
    }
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
    renderChat(snap, reset);
    if (reset || (st === "waiting_confirm" && prior?.state !== st)) frameViewer.close();
    else frameViewer.refresh();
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
        dom.aiPromptInput.placeholder = st === "paused" ? "补充指令后继续…" : "补充或纠正…";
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
      dom.aiRunBtn.textContent = running ? "补充" : "发送";
      dom.aiRunBtn.setAttribute("aria-label", running ? "补充指令并继续" : "发送指令");
    }
  }

  // ==================== Event Wiring ====================

  function bindEvents() {
    bindChat();
    frameViewer = createFrameViewer();
    qs("aiFramesOpen").addEventListener("click", () => frameViewer.show(Object.keys(aiState.task.frames).pop()));
    qs("aiModelFrame").addEventListener("click", () => frameViewer.show(aiState.task.model_log[aiState.modelIndex].step));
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
        if (e.key === "Enter" && !e.isComposing && e.keyCode !== 229) {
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
      if (e.key === "Escape" && isTaskRunning() && !document.querySelector("dialog[open]")) {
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
    for (const list of [dom.aiOperationLogList, dom.aiModelLogList, qs("aiChat")]) {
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
      aiState.voiceTarget = null;
      if (aiState.recording) finishVoiceRecording(true);
      selectGuide(null);
      dom.aiPromptInput.value = "";
      closeReplay();
      if (qs("aiToolsDialog").open) qs("aiToolsDialog").close();
      if (dom.aiPermissionDialog.open) dom.aiPermissionDialog.close();
      window.LanBridgeSchedules?.closeDialogs();
      onTaskEvent({ state: "idle", task_id: "" });
    },
    onConfigEvent: () => { if (window.LanBridgeRemote?.isConnected()) onRemoteConnected(); },
    onAppReady: () => {},
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
