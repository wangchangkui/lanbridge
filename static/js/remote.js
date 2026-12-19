(function () {
  "use strict";

  const TOKEN_STORAGE_KEY = "lanbridge_remote_token_v1";
  const IS_TOUCH_DEVICE =
    "ontouchstart" in window ||
    (navigator.maxTouchPoints && navigator.maxTouchPoints > 0) ||
    /iPhone|iPad|iPod|Android/i.test(navigator.userAgent || "");

  const rState = {
    active: false, // Whether Remote tab/mode is currently visible
    connected: false,
    connecting: false,
    wantConnected: false, // True until user explicitly clicks Disconnect or auth/enabled revokes
    reconnecting: false,
    reconnectAttempt: 0,
    reconnectTimer: null,
    webrtcDisconnectGraceTimer: null,
    gatePollTimer: null,
    statusUnreachable: false,
    lastPongAt: 0,
    transport: "", // "webrtc" | "ws"
    ws: null,
    pc: null,
    dcFast: null,
    dcReliable: null,
    webrtcConnectTimer: null,
    token: localStorage.getItem(TOKEN_STORAGE_KEY) || "",
    status: null,

    monitors: [],
    activeMonitor: 0,
    quality: "hd",
    screenW: 1920,
    screenH: 1080,

    // Pointer & Viewport Zoom/Pan state
    pointerMode: IS_TOUCH_DEVICE ? "trackpad" : "direct", // "direct" | "trackpad"
    cursorX: 0.5, // Normalized 0..1 virtual cursor position
    cursorY: 0.5,
    rightClickArmed: false,
    dragLocked: false,

    zoom: 1.0,
    panX: 0,
    panY: 0,
    immersive: false,

    // Live FPS & RTT telemetry
    framesInWindow: 0,
    fps: 0,
    rttMs: 0,
    pingTimer: null,
    fpsTimer: null,
    rvfcHandle: null,
    lastTotalVideoFrames: 0,
    lastFpsTick: performance.now(),
    decodeQueue: [],
    drainingQueue: false,
  };

  const dom = {};

  function qs(id) {
    return document.getElementById(id);
  }

  function initDom() {
    dom.modeWorkbenchBtn = qs("modeWorkbenchBtn");
    dom.modeRemoteBtn = qs("modeRemoteBtn");
    dom.tabRemote = qs("tabRemote");

    dom.workbenchMain = qs("workbenchMain");
    dom.remoteSection = qs("remoteSection");

    // Auth / Gate Card
    dom.remoteGate = qs("remoteGate");
    dom.remoteHostTitle = qs("remoteHostTitle");
    dom.remoteHostMeta = qs("remoteHostMeta");
    dom.remotePinGroup = qs("remotePinGroup");
    dom.remotePinInput = qs("remotePinInput");
    dom.remoteAuthError = qs("remoteAuthError");
    dom.remoteConnectBtn = qs("remoteConnectBtn");

    // Live Stage
    dom.remoteStageWrap = qs("remoteStageWrap");
    dom.remoteLivePill = document.querySelector(".remote-live-pill");
    dom.remoteFpsBadge = qs("remoteFpsBadge");
    dom.remoteMonitorGroup = qs("remoteMonitorGroup");
    dom.remoteQualityBtns = document.querySelectorAll("[data-remote-quality]");
    dom.remoteModeDirectBtn = qs("remoteModeDirectBtn");
    dom.remoteModeTrackpadBtn = qs("remoteModeTrackpadBtn");
    dom.remoteShortcutsToggleBtn = qs("remoteShortcutsToggleBtn");
    dom.remoteKeyboardToggleBtn = qs("remoteKeyboardToggleBtn");
    dom.remoteFullscreenBtn = qs("remoteFullscreenBtn");
    dom.remoteExitImmersiveBtn = qs("remoteExitImmersiveBtn");
    dom.remoteDisconnectBtn = qs("remoteDisconnectBtn");

    dom.remoteShortcutsBar = qs("remoteShortcutsBar");
    dom.remoteViewport = qs("remoteViewport");
    dom.remoteCanvasWrap = qs("remoteCanvasWrap");
    dom.remoteVideo = qs("remoteVideo");
    dom.remoteCanvas = qs("remoteCanvas");
    dom.virtualCursor = qs("virtualCursor");
    dom.touchRipple = qs("touchRipple");

    // Non-drag Zoom Pill
    dom.remoteZoomPill = qs("remoteZoomPill");
    dom.remoteZoomOutBtn = qs("remoteZoomOutBtn");
    dom.remoteZoomResetBtn = qs("remoteZoomResetBtn");
    dom.remoteZoomInBtn = qs("remoteZoomInBtn");

    // Mobile / Tablet Bottom Tactile Dock
    dom.remoteTouchDock = qs("remoteTouchDock");
    dom.dockLeftClickBtn = qs("dockLeftClickBtn");
    dom.dockRightClickBtn = qs("dockRightClickBtn");
    dom.dockDragLockBtn = qs("dockDragLockBtn");
    dom.dockWheelUpBtn = qs("dockWheelUpBtn");
    dom.dockWheelDownBtn = qs("dockWheelDownBtn");
    dom.dockKeyboardBtn = qs("dockKeyboardBtn");

    // Text & Special Keys Drawer
    dom.remoteKeyDrawer = qs("remoteKeyDrawer");
    dom.remoteTextInput = qs("remoteTextInput");
    dom.remoteSendTextBtn = qs("remoteSendTextBtn");
    dom.remotePasteTextBtn = qs("remotePasteTextBtn");
    dom.remoteCloseKeyDrawerBtn = qs("remoteCloseKeyDrawerBtn");
  }

  function notifyToast(msg) {
    if (window.LanBridgeToast) {
      window.LanBridgeToast(msg);
    }
  }

  // ==================== Status, Self-Healing Poll & PIN Authentication ====================

  async function fetchWithTimeout(url, options, timeoutMs) {
    const ctrl = typeof AbortController === "function" ? new AbortController() : null;
    const timer = ctrl ? setTimeout(() => ctrl.abort(), timeoutMs || 3800) : null;
    try {
      const opts = Object.assign({}, options || {});
      if (ctrl) opts.signal = ctrl.signal;
      return await fetch(url, opts);
    } finally {
      if (timer) clearTimeout(timer);
    }
  }

  function ensureGatePollLoop() {
    const shouldPoll =
      rState.active &&
      !rState.connected &&
      !rState.connecting &&
      !rState.wantConnected &&
      (rState.statusUnreachable || !rState.status || !rState.status.enabled);

    if (!shouldPoll) {
      stopGatePollLoop();
      return;
    }
    if (rState.gatePollTimer) return;
    rState.gatePollTimer = setInterval(() => {
      if (document.visibilityState === "hidden") return;
      if (!rState.active || rState.connected || rState.connecting || rState.wantConnected) {
        stopGatePollLoop();
        return;
      }
      refreshRemoteStatus({ quiet: true });
    }, 2500);
  }

  function stopGatePollLoop() {
    if (rState.gatePollTimer) {
      clearInterval(rState.gatePollTimer);
      rState.gatePollTimer = null;
    }
  }

  async function refreshRemoteStatus(opts) {
    const quiet = Boolean(opts && opts.quiet);
    const silentGate = Boolean(opts && opts.silentGate);
    try {
      const headers = {};
      if (rState.token) {
        headers["Authorization"] = "Bearer " + rState.token;
      }
      const res = await fetchWithTimeout("/api/remote/status", { headers, cache: "no-store" }, 3500);
      if (!res.ok) throw new Error("状态获取失败");
      const st = await res.json();
      const wasUnreachable = rState.statusUnreachable;
      rState.statusUnreachable = false;
      rState.status = st;
      if (!silentGate) {
        renderGateState(st);
        ensureGatePollLoop();
      }
      if (wasUnreachable && rState.active && !rState.wantConnected && !quiet) {
        notifyToast("已重新连接宿主机服务");
      }
      return st;
    } catch (err) {
      rState.statusUnreachable = true;
      if (!silentGate && !rState.connected && !rState.reconnecting) {
        if (dom.remoteHostMeta) {
          dom.remoteHostMeta.textContent = "正在后台自动探测宿主机远控服务...";
        }
        if (dom.remoteConnectBtn) {
          dom.remoteConnectBtn.disabled = false;
          dom.remoteConnectBtn.textContent = "重新检测并连接";
        }
        showAuthError("暂未连上宿主机，正在自动重连探测（请确认电脑端 LanBridge 运行中）");
        ensureGatePollLoop();
      }
      return null;
    }
  }

  function renderGateState(st) {
    if (!dom.remoteGate) return;
    const monCount = (st.monitors && st.monitors.length) || 1;
    const primaryMon = (st.monitors && st.monitors[0]) || { w: 1920, h: 1080 };
    const engineLabel = st.webrtc_available ? "60 FPS WebRTC 硬件直连就绪" : "低延迟画面直连";
    dom.remoteHostMeta.textContent = !st.enabled
      ? "宿主机已在桌面「偏好设置」中关闭网页远程控制"
      : `${monCount > 1 ? monCount + " 个显示视图可用" : primaryMon.w + " × " + primaryMon.h} · ${engineLabel}`;

    if (!st.enabled) {
      dom.remotePinGroup.hidden = true;
      dom.remoteConnectBtn.disabled = true;
      dom.remoteConnectBtn.textContent = "远控已在宿主机关闭";
      showAuthError("请在电脑端 LanBridge「设置」中开启「启用网页远程桌面控制」");
      return;
    }

    clearAuthError();
    dom.remoteConnectBtn.disabled = false;
    if (st.pin_required && !st.authorized) {
      dom.remotePinGroup.hidden = false;
      dom.remoteConnectBtn.textContent = "验证 PIN 并进入桌面";
    } else {
      dom.remotePinGroup.hidden = true;
      dom.remoteConnectBtn.textContent = "立即连接远程桌面";
    }
  }

  function showAuthError(msg) {
    if (!dom.remoteAuthError) return;
    dom.remoteAuthError.textContent = msg;
    dom.remoteAuthError.hidden = false;
  }

  function clearAuthError() {
    if (!dom.remoteAuthError) return;
    dom.remoteAuthError.textContent = "";
    dom.remoteAuthError.hidden = true;
  }

  async function handleConnectSubmit(e) {
    if (e) e.preventDefault();
    if (rState.connecting || rState.connected) return;
    clearAuthError();

    const st = await refreshRemoteStatus();
    if (!st || !st.enabled) return;

    if (st.pin_required && !st.authorized) {
      const pinVal = (dom.remotePinInput.value || "").trim();
      if (!pinVal) {
        showAuthError("请输入电脑端 LanBridge 面板底部显示的远控 PIN 码");
        dom.remotePinInput.focus();
        return;
      }
      dom.remoteConnectBtn.disabled = true;
      dom.remoteConnectBtn.textContent = "正在验证...";
      try {
        const authRes = await fetchWithTimeout(
          "/api/remote/auth",
          {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ pin: pinVal }),
          },
          4500
        );
        const data = await authRes.json();
        if (!authRes.ok || !data.ok) {
          showAuthError(data.error || "PIN 密码校验未通过");
          dom.remoteConnectBtn.disabled = false;
          dom.remoteConnectBtn.textContent = "验证 PIN 并进入桌面";
          return;
        }
        rState.token = data.token || "";
        localStorage.setItem(TOKEN_STORAGE_KEY, rState.token);
        dom.remotePinInput.value = "";
      } catch (err) {
        showAuthError("网络请求异常，请重试");
        dom.remoteConnectBtn.disabled = false;
        dom.remoteConnectBtn.textContent = "验证 PIN 并进入桌面";
        return;
      }
    }

    rState.wantConnected = true;
    rState.reconnectAttempt = 0;
    stopGatePollLoop();
    stopAutoReconnect();

    if (st.webrtc_available && typeof window.RTCPeerConnection === "function") {
      openRemoteWebRtc();
    } else {
      openRemoteWebSocket();
    }
  }

  // ==================== WebRTC 60 FPS Hardware Stream + Auto-Reconnect ====================

  function stopAutoReconnect() {
    if (rState.reconnectTimer) {
      clearTimeout(rState.reconnectTimer);
      rState.reconnectTimer = null;
    }
    if (rState.webrtcDisconnectGraceTimer) {
      clearTimeout(rState.webrtcDisconnectGraceTimer);
      rState.webrtcDisconnectGraceTimer = null;
    }
  }

  function setReconnectingBadge(active, customText) {
    if (dom.remoteLivePill) {
      dom.remoteLivePill.classList.toggle("is-reconnecting", Boolean(active));
    }
    if (active && dom.remoteFpsBadge) {
      dom.remoteFpsBadge.textContent = customText || "连接中断 · 正在自动重连...";
    }
  }

  function handleUnexpectedDrop(statusText) {
    if (!rState.wantConnected) {
      disconnectRemote({ manual: true });
      return;
    }
    if (rState.dragLocked) {
      rState.dragLocked = false;
      if (dom.dockDragLockBtn) {
        dom.dockDragLockBtn.classList.remove("active");
        dom.dockDragLockBtn.setAttribute("aria-pressed", "false");
      }
    }
    cleanupTransports({ keepVisualStage: true });
    rState.connected = false;
    rState.connecting = false;
    rState.reconnecting = true;
    dom.remoteGate.hidden = true;
    dom.remoteStageWrap.hidden = false;
    setReconnectingBadge(true, statusText || "连接中断 · 正在自动重连...");
    scheduleAutoReconnect(false);
  }

  function scheduleAutoReconnect(immediate) {
    if (!rState.wantConnected) return;
    if (rState.reconnectTimer) {
      if (!immediate) return;
      clearTimeout(rState.reconnectTimer);
      rState.reconnectTimer = null;
    }
    const delay = immediate
      ? 60
      : Math.min(3000, 700 + rState.reconnectAttempt * 650);
    rState.reconnectTimer = setTimeout(attemptAutoReconnect, delay);
  }

  async function attemptAutoReconnect() {
    rState.reconnectTimer = null;
    if (!rState.wantConnected || rState.connected || rState.connecting) return;
    if (document.visibilityState === "hidden") return;

    rState.reconnectAttempt += 1;
    setReconnectingBadge(true, "正在重连宿主机...");

    const st = await refreshRemoteStatus({ quiet: true, silentGate: true });
    if (!rState.wantConnected || rState.connected || rState.connecting) return;

    if (!st) {
      setReconnectingBadge(true, "等待宿主机响应 · 自动重连中...");
      scheduleAutoReconnect(false);
      return;
    }

    if (!st.enabled) {
      disconnectRemote({ manual: true });
      notifyToast("宿主机已关闭网页远程控制");
      return;
    }

    if (st.pin_required && !st.authorized) {
      rState.token = "";
      localStorage.removeItem(TOKEN_STORAGE_KEY);
      disconnectRemote({ manual: true, authError: "远控 PIN 已更新，请重新输入 PIN 码" });
      return;
    }

    if (st.webrtc_available && typeof window.RTCPeerConnection === "function") {
      openRemoteWebRtc();
    } else {
      openRemoteWebSocket();
    }
  }

  function cleanupTransports(opts) {
    const keepVisualStage = Boolean(opts && opts.keepVisualStage);
    stopPingLoop();
    stopVideoFpsMonitor();
    if (rState.webrtcConnectTimer) {
      clearTimeout(rState.webrtcConnectTimer);
      rState.webrtcConnectTimer = null;
    }
    if (rState.webrtcDisconnectGraceTimer) {
      clearTimeout(rState.webrtcDisconnectGraceTimer);
      rState.webrtcDisconnectGraceTimer = null;
    }
    if (rState.dcFast) {
      try {
        rState.dcFast.onopen = null;
        rState.dcFast.onmessage = null;
        rState.dcFast.onclose = null;
        rState.dcFast.close();
      } catch (_) {}
      rState.dcFast = null;
    }
    if (rState.dcReliable) {
      try {
        rState.dcReliable.onopen = null;
        rState.dcReliable.onmessage = null;
        rState.dcReliable.onclose = null;
        rState.dcReliable.close();
      } catch (_) {}
      rState.dcReliable = null;
    }
    if (rState.pc) {
      try {
        rState.pc.ontrack = null;
        rState.pc.onconnectionstatechange = null;
        rState.pc.oniceconnectionstatechange = null;
        rState.pc.close();
      } catch (_) {}
      rState.pc = null;
    }
    if (!keepVisualStage) {
      if (dom.remoteVideo) {
        try {
          dom.remoteVideo.pause();
          dom.remoteVideo.srcObject = null;
        } catch (_) {}
        dom.remoteVideo.hidden = true;
      }
      if (dom.remoteCanvas) {
        dom.remoteCanvas.hidden = false;
      }
    }
    if (rState.ws) {
      try {
        rState.ws.onopen = null;
        rState.ws.onmessage = null;
        rState.ws.onerror = null;
        rState.ws.onclose = null;
        rState.ws.close();
      } catch (_) {}
      rState.ws = null;
    }
    rState.transport = "";
  }

  function applyDefaultWanQuality() {
    const isWan = /^100\./.test(window.location.hostname) || /\.ts\.net$/i.test(window.location.hostname);
    if (isWan && rState.quality === "hd" && !rState.userPickedQuality) {
      rState.quality = "smooth";
      syncQualityButtons();
    }
  }

  function enterConnectedStage(transportMode) {
    if (rState.webrtcConnectTimer) {
      clearTimeout(rState.webrtcConnectTimer);
      rState.webrtcConnectTimer = null;
    }
    if (rState.webrtcDisconnectGraceTimer) {
      clearTimeout(rState.webrtcDisconnectGraceTimer);
      rState.webrtcDisconnectGraceTimer = null;
    }
    stopAutoReconnect();
    const wasReconnecting = rState.reconnecting;
    const alreadyConnected = rState.connected && rState.transport === transportMode;
    rState.connecting = false;
    rState.connected = true;
    rState.reconnecting = false;
    rState.reconnectAttempt = 0;
    rState.lastPongAt = performance.now();
    rState.transport = transportMode;
    setReconnectingBadge(false);

    if (!alreadyConnected) {
      rState.fps = 0;
      rState.framesInWindow = 0;
      rState.lastFpsTick = performance.now();
      dom.remoteGate.hidden = true;
      dom.remoteStageWrap.hidden = false;
      syncPointerModeUI();
      if (!wasReconnecting) {
        resetZoom();
      }
      fitCanvasLayout();
      updateTelemetryBadge();
      if (wasReconnecting && rState.active) {
        notifyToast("远程桌面已自动恢复连接");
      } else if (
        transportMode === "webrtc" &&
        rState.status &&
        rState.status.platform === "darwin"
      ) {
        if (rState.status.screen_permission === false) {
          notifyToast("Mac 端尚未开启「屏幕录制」权限，请在 Mac 面板点击「授权录屏」");
        } else if (rState.status.input_permission === false) {
          notifyToast("Mac 端尚未开启「辅助功能」权限，当前无法点击操控，请在 Mac 面板点击「授权操控」");
        }
      }
    }
  }

  function startVideoFpsMonitor() {
    stopVideoFpsMonitor();
    const vid = dom.remoteVideo;
    if (!vid) return;

    rState.framesInWindow = 0;
    rState.lastFpsTick = performance.now();
    rState.lastTotalVideoFrames = 0;
    let usingRvfc = false;

    if (typeof vid.requestVideoFrameCallback === "function") {
      usingRvfc = true;
      const onFrame = () => {
        if (!rState.connected || rState.transport !== "webrtc") return;
        rState.framesInWindow += 1;
        if (vid.videoWidth > 0 && vid.videoHeight > 0 && rState.fps === 0) {
          updateTelemetryBadge();
        }
        rState.rvfcHandle = vid.requestVideoFrameCallback(onFrame);
      };
      rState.rvfcHandle = vid.requestVideoFrameCallback(onFrame);
    }

    rState.fpsTimer = setInterval(() => {
      if (!rState.connected || rState.transport !== "webrtc") return;
      const now = performance.now();
      const dt = Math.max(1, now - rState.lastFpsTick);
      if (usingRvfc) {
        rState.fps = Math.round((rState.framesInWindow * 1000) / dt);
        rState.framesInWindow = 0;
      } else if (typeof vid.getVideoPlaybackQuality === "function") {
        const q = vid.getVideoPlaybackQuality();
        const total = (q && q.totalVideoFrames) || 0;
        if (rState.lastTotalVideoFrames > 0 && total >= rState.lastTotalVideoFrames) {
          rState.fps = Math.round(((total - rState.lastTotalVideoFrames) * 1000) / dt);
        }
        rState.lastTotalVideoFrames = total;
      }
      rState.lastFpsTick = now;
      updateTelemetryBadge();
    }, 1000);
  }

  function stopVideoFpsMonitor() {
    if (rState.fpsTimer) {
      clearInterval(rState.fpsTimer);
      rState.fpsTimer = null;
    }
    if (
      rState.rvfcHandle !== null &&
      dom.remoteVideo &&
      typeof dom.remoteVideo.cancelVideoFrameCallback === "function"
    ) {
      try {
        dom.remoteVideo.cancelVideoFrameCallback(rState.rvfcHandle);
      } catch (_) {}
    }
    rState.rvfcHandle = null;
  }

  async function openRemoteWebRtc() {
    cleanupTransports({ keepVisualStage: rState.reconnecting });
    rState.connecting = true;
    if (!rState.reconnecting) {
      dom.remoteConnectBtn.disabled = true;
      dom.remoteConnectBtn.textContent = "正在建立 60FPS WebRTC 直连...";
    }
    applyDefaultWanQuality();

    let fellBack = false;
    const fallbackToWs = (reason) => {
      if (fellBack) return;
      fellBack = true;
      cleanupTransports({ keepVisualStage: rState.reconnecting });
      if (reason && !rState.reconnecting) {
        notifyToast(reason);
      }
      openRemoteWebSocket();
    };

    try {
      // Empty iceServers avoids 5-40s blocked Google STUN timeouts in mainland China;
      // LAN & Tailscale Layer-3 UDP host candidates connect directly in < 15ms.
      const pc = new RTCPeerConnection({ iceServers: [] });
      rState.pc = pc;

      const transceiver = pc.addTransceiver("video", { direction: "recvonly" });
      try {
        if (transceiver && transceiver.receiver && "playoutDelayHint" in transceiver.receiver) {
          transceiver.receiver.playoutDelayHint = 0;
        }
      } catch (_) {}

      const dcFast = pc.createDataChannel("fast", { ordered: false, maxRetransmits: 0 });
      const dcReliable = pc.createDataChannel("reliable", { ordered: true });
      rState.dcFast = dcFast;
      rState.dcReliable = dcReliable;

      dcFast.onmessage = (ev) => {
        if (typeof ev.data === "string") handleServerJson(ev.data);
      };
      dcReliable.onmessage = (ev) => {
        if (typeof ev.data === "string") handleServerJson(ev.data);
      };
      dcReliable.onopen = () => {
        if (rState.pc !== pc || fellBack) return;
        enterConnectedStage("webrtc");
        startVideoFpsMonitor();
        sendWsJson({ t: "cfg", quality: rState.quality, monitor: rState.activeMonitor });
        startPingLoop();
      };
      dcReliable.onclose = () => {
        if (rState.pc !== pc || fellBack) return;
        if (rState.wantConnected) {
          handleUnexpectedDrop();
        }
      };

      pc.ontrack = (ev) => {
        if (rState.pc !== pc || fellBack || !dom.remoteVideo) return;
        const stream = ev.streams && ev.streams[0] ? ev.streams[0] : new MediaStream([ev.track]);
        dom.remoteVideo.srcObject = stream;
        dom.remoteVideo.hidden = false;
        if (dom.remoteCanvas) dom.remoteCanvas.hidden = true;
        const playPromise = dom.remoteVideo.play();
        if (playPromise && typeof playPromise.catch === "function") {
          playPromise.catch(() => {});
        }
        if (rState.connected) {
          startVideoFpsMonitor();
        }
      };

      const onConnChange = () => {
        if (rState.pc !== pc || fellBack) return;
        const st = pc.connectionState || pc.iceConnectionState;
        if (st === "connected" || st === "completed") {
          enterConnectedStage("webrtc");
          startVideoFpsMonitor();
        } else if (st === "failed") {
          if (!rState.connected) {
            fallbackToWs("UDP 端口受限，已自动切换 WebSocket 兼容流");
          } else {
            handleUnexpectedDrop();
          }
        } else if (st === "closed") {
          if (rState.connected || rState.wantConnected) {
            handleUnexpectedDrop();
          }
        } else if (st === "disconnected") {
          if (rState.connected && !rState.webrtcDisconnectGraceTimer) {
            rState.webrtcDisconnectGraceTimer = setTimeout(() => {
              rState.webrtcDisconnectGraceTimer = null;
              if (rState.pc === pc && rState.wantConnected) {
                const cur = pc.connectionState || pc.iceConnectionState;
                if (cur !== "connected" && cur !== "completed") {
                  handleUnexpectedDrop();
                }
              }
            }, 2200);
          }
        }
      };
      pc.onconnectionstatechange = onConnChange;
      pc.oniceconnectionstatechange = onConnChange;

      rState.webrtcConnectTimer = setTimeout(() => {
        if (rState.pc === pc && !rState.connected && !fellBack) {
          fallbackToWs("WebRTC UDP 握手超时，已自动切换兼容模式");
        }
      }, 4200);

      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);

      if (pc.iceGatheringState !== "complete") {
        await new Promise((resolve) => {
          const t = setTimeout(resolve, 300);
          const check = () => {
            if (pc.iceGatheringState === "complete") {
              clearTimeout(t);
              pc.removeEventListener("icegatheringstatechange", check);
              resolve();
            }
          };
          pc.addEventListener("icegatheringstatechange", check);
        });
      }

      const localSdp = (pc.localDescription && pc.localDescription.sdp) || offer.sdp;
      const res = await fetchWithTimeout(
        "/api/remote/webrtc/offer",
        {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: "Bearer " + rState.token,
          },
          body: JSON.stringify({
            sdp: localSdp,
            quality: rState.quality,
            monitor: rState.activeMonitor,
          }),
        },
        5500
      );

      if (res.status === 401 || res.status === 403) {
        const checkSt = await refreshRemoteStatus({ quiet: true, silentGate: true });
        if (checkSt && !checkSt.enabled) {
          disconnectRemote({ manual: true });
          notifyToast("宿主机已关闭网页远程控制");
          return;
        }
        rState.token = "";
        localStorage.removeItem(TOKEN_STORAGE_KEY);
        disconnectRemote({ manual: true, authError: "远控授权已更新，请重新输入 PIN 码" });
        return;
      }

      const ans = await res.json();
      if (!res.ok || !ans.ok || !ans.sdp) {
        fallbackToWs("");
        return;
      }

      if (Array.isArray(ans.monitors)) {
        rState.monitors = ans.monitors;
        rState.activeMonitor = ans.active_monitor;
        rState.screenW = ans.screen_w || 1920;
        rState.screenH = ans.screen_h || 1080;
        if (ans.quality) rState.quality = ans.quality;
        renderMonitorButtons();
        syncQualityButtons();
      }

      await pc.setRemoteDescription({ type: "answer", sdp: ans.sdp });
    } catch (_) {
      fallbackToWs("");
    }
  }

  function openRemoteWebSocket() {
    cleanupTransports({ keepVisualStage: rState.reconnecting });

    rState.connecting = true;
    if (!rState.reconnecting) {
      dom.remoteConnectBtn.disabled = true;
      dom.remoteConnectBtn.textContent = "正在建立画面通道...";
    }
    applyDefaultWanQuality();

    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const wsUrl = `${proto}//${window.location.host}/api/remote/ws?token=${encodeURIComponent(rState.token)}`;
    const ws = new WebSocket(wsUrl);
    ws.binaryType = "arraybuffer";
    rState.ws = ws;

    ws.onopen = function () {
      rState.decodeQueue = [];
      rState.drainingQueue = false;
      if (dom.remoteVideo) dom.remoteVideo.hidden = true;
      if (dom.remoteCanvas) dom.remoteCanvas.hidden = false;
      enterConnectedStage("ws");
      sendWsJson({ t: "cfg", quality: rState.quality });
      startPingLoop();
    };

    ws.onmessage = function (ev) {
      if (typeof ev.data === "string") {
        handleServerJson(ev.data);
      } else if (ev.data instanceof ArrayBuffer) {
        handleServerBinaryFrame(ev.data);
      }
    };

    ws.onerror = function () {
      // Do not clear saved token on transient network drops; /api/remote/status verifies token validity
    };

    ws.onclose = function () {
      stopPingLoop();
      rState.connecting = false;
      rState.connected = false;
      rState.ws = null;
      if (rState.wantConnected) {
        handleUnexpectedDrop();
        return;
      }
      disconnectRemote({ manual: true });
    };
  }

  function disconnectRemote(opts) {
    const manual = !opts || opts.manual !== false;
    const authError = opts && opts.authError;
    if (manual) {
      rState.wantConnected = false;
      rState.reconnecting = false;
      rState.reconnectAttempt = 0;
      stopAutoReconnect();
    }
    if (rState.dragLocked) {
      rState.dragLocked = false;
      if (dom.dockDragLockBtn) {
        dom.dockDragLockBtn.classList.remove("active");
        dom.dockDragLockBtn.setAttribute("aria-pressed", "false");
      }
    }
    setReconnectingBadge(false);
    cleanupTransports({ keepVisualStage: false });
    rState.connected = false;
    rState.connecting = false;
    if (rState.immersive) {
      setImmersiveFullscreen(false);
    }
    dom.remoteStageWrap.hidden = true;
    dom.remoteGate.hidden = false;
    refreshRemoteStatus({ quiet: true }).then(() => {
      if (authError) {
        showAuthError(authError);
      }
    });
  }

  function postRemoteControlHttp(endpoint, bodyObj) {
    fetch(endpoint, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: "Bearer " + rState.token,
      },
      body: JSON.stringify(bodyObj),
    }).catch(() => {});
  }

  function sendWsJson(payload) {
    if (!payload) return;
    if (rState.transport === "webrtc") {
      if (payload.t === "hotkey" && payload.id === "lock") {
        postRemoteControlHttp("/api/remote/hotkey", { id: "lock" });
        return;
      }
      if (payload.t === "text" && payload.paste) {
        postRemoteControlHttp("/api/remote/paste", { text: payload.v || "" });
        return;
      }
      const raw = JSON.stringify(payload);
      if (
        payload.t === "mouse" &&
        (payload.a === "move" || payload.a === "wheel") &&
        rState.dcFast &&
        rState.dcFast.readyState === "open"
      ) {
        try {
          rState.dcFast.send(raw);
          return;
        } catch (_) {}
      }
      if (rState.dcReliable && rState.dcReliable.readyState === "open") {
        try {
          rState.dcReliable.send(raw);
        } catch (_) {}
      }
      return;
    }
    if (rState.ws && rState.ws.readyState === WebSocket.OPEN) {
      rState.ws.send(JSON.stringify(payload));
    }
  }

  function startPingLoop() {
    stopPingLoop();
    rState.lastPongAt = performance.now();
    const firePing = () => {
      if (!rState.connected) return;
      if (document.visibilityState !== "hidden") {
        const silenceMs = performance.now() - rState.lastPongAt;
        // Detect silent zombie WebRTC/WS sockets after iPad/iPhone lock-screen or Wi-Fi/5G switch
        if (silenceMs > 6500) {
          handleUnexpectedDrop("画面通道超时 · 正在自动重连...");
          return;
        }
      }
      sendWsJson({ t: "ping", ts: performance.now() });
    };
    firePing();
    rState.pingTimer = setInterval(firePing, 2000);
  }

  function stopPingLoop() {
    if (rState.pingTimer) {
      clearInterval(rState.pingTimer);
      rState.pingTimer = null;
    }
  }

  function handleServerJson(rawText) {
    let msg;
    try {
      msg = JSON.parse(rawText);
    } catch (_) {
      return;
    }
    if (msg.type === "pong") {
      rState.lastPongAt = performance.now();
      if (msg.ts) {
        rState.rttMs = Math.max(1, Math.round(rState.lastPongAt - Number(msg.ts)));
        updateTelemetryBadge();
      }
      return;
    }
    if (msg.type === "hello") {
      rState.lastPongAt = performance.now();
      rState.monitors = msg.monitors || [];
      rState.activeMonitor = msg.active_monitor;
      rState.screenW = msg.screen_w || 1920;
      rState.screenH = msg.screen_h || 1080;
      if (msg.quality) rState.quality = msg.quality;
      renderMonitorButtons();
      syncQualityButtons();
      fitCanvasLayout();
      if (msg.platform === "darwin") {
        if (msg.screen_permission === false) {
          notifyToast("Mac 端尚未开启「屏幕录制」权限，请在 Mac 面板点击「授权录屏」");
        } else if (msg.input_permission === false) {
          notifyToast("Mac 端尚未开启「辅助功能」权限，当前无法点击操控，请在 Mac 面板点击「授权操控」");
        }
      }
    } else if (msg.type === "error") {
      notifyToast(msg.message || "远控会话已中断");
      disconnectRemote({ manual: true });
    }
  }

  function handleServerBinaryFrame(buffer) {
    if (buffer.byteLength <= 20) return;
    const dv = new DataView(buffer);
    const magic = dv.getUint8(0);
    const ftype = dv.getUint8(1);
    if (magic !== 0x4b || (ftype !== 0x01 && ftype !== 0x02)) return;

    const seq = dv.getUint16(2, false);
    const logicalW = dv.getUint16(4, false);
    const logicalH = dv.getUint16(6, false);
    const streamW = dv.getUint16(8, false);
    const streamH = dv.getUint16(10, false);
    const rx = dv.getUint16(12, false);
    const ry = dv.getUint16(14, false);
    const rw = dv.getUint16(16, false);
    const rh = dv.getUint16(18, false);

    // Immediately acknowledge receipt so server flow-control window stays open
    rState.lastPongAt = performance.now();
    sendWsJson({ t: "ack", s: seq });

    if (logicalW > 0 && logicalH > 0 && (logicalW !== rState.screenW || logicalH !== rState.screenH)) {
      rState.screenW = logicalW;
      rState.screenH = logicalH;
      fitCanvasLayout();
    }

    // Full keyframe supersedes any pending stale frames in queue!
    if (ftype === 0x01 && rState.decodeQueue.length > 0) {
      rState.decodeQueue.length = 0;
    } else if (rState.decodeQueue.length > 14) {
      rState.decodeQueue.length = 0;
      sendWsJson({ t: "keyframe" });
      return;
    }

    const jpegSlice = new Uint8Array(buffer, 20);
    const blob = new Blob([jpegSlice], { type: "image/jpeg" });
    rState.decodeQueue.push({ ftype, streamW, streamH, rx, ry, rw, rh, blob });
    drainDecodeQueue();
  }

  function decodeBlobToImage(blob) {
    if (window.createImageBitmap) {
      return createImageBitmap(blob);
    }
    return new Promise((resolve, reject) => {
      const url = URL.createObjectURL(blob);
      const img = new Image();
      img.onload = () => {
        URL.revokeObjectURL(url);
        resolve(img);
      };
      img.onerror = (err) => {
        URL.revokeObjectURL(url);
        reject(err);
      };
      img.src = url;
    });
  }

  async function drainDecodeQueue() {
    if (rState.drainingQueue) return;
    rState.drainingQueue = true;
    try {
      while (rState.decodeQueue.length > 0 && rState.connected) {
        const item = rState.decodeQueue.shift();
        try {
          const bmp = await decodeBlobToImage(item.blob);
          paintPatchToCanvas(bmp, item.ftype, item.streamW, item.streamH, item.rx, item.ry, item.rw, item.rh);
          if (bmp && typeof bmp.close === "function") {
            bmp.close();
          }
        } catch (_) {}
      }
    } finally {
      rState.drainingQueue = false;
    }
  }

  function paintPatchToCanvas(source, ftype, streamW, streamH, rx, ry, rw, rh) {
    const cv = dom.remoteCanvas;
    if (!cv) return;
    if (cv.width !== streamW || cv.height !== streamH) {
      if (ftype !== 0x01) {
        sendWsJson({ t: "keyframe" });
        return;
      }
      cv.width = streamW;
      cv.height = streamH;
      fitCanvasLayout();
    }
    const ctx = cv.getContext("2d", { alpha: false });
    ctx.drawImage(source, rx, ry, rw, rh);

    const now = performance.now();
    rState.framesInWindow += 1;
    if (now - rState.lastFpsTick >= 1000) {
      rState.fps = Math.round((rState.framesInWindow * 1000) / (now - rState.lastFpsTick));
      rState.framesInWindow = 0;
      rState.lastFpsTick = now;
      updateTelemetryBadge();
    } else if (rState.fps === 0) {
      updateTelemetryBadge();
    }
  }

  function updateTelemetryBadge() {
    if (!dom.remoteFpsBadge || rState.reconnecting) return;
    const fpsTxt = rState.fps > 0 ? `${rState.fps} FPS` : "实时";
    const protoTxt = rState.transport === "webrtc" ? " · WebRTC" : "";
    const rttTxt = rState.rttMs > 0 ? ` · ${rState.rttMs} ms` : "";
    dom.remoteFpsBadge.textContent = `${fpsTxt}${protoTxt}${rttTxt} · ${rState.screenW}×${rState.screenH}`;
  }

  // ==================== Canvas Sizing, Zoom & Pan ====================

  function fitCanvasLayout() {
    if (!dom.remoteViewport || !dom.remoteCanvasWrap) return;
    const vw = dom.remoteViewport.clientWidth;
    const vh = dom.remoteViewport.clientHeight;
    if (vw <= 0 || vh <= 0) return;

    const aspect = rState.screenW / Math.max(1, rState.screenH);
    let baseW = vw;
    let baseH = Math.round(vw / aspect);
    if (baseH > vh) {
      baseH = vh;
      baseW = Math.round(vh * aspect);
    }

    dom.remoteCanvasWrap.style.width = `${baseW}px`;
    dom.remoteCanvasWrap.style.height = `${baseH}px`;
    applyZoomTransform();
    updateVirtualCursorPosition();
  }

  function clampPan() {
    if (!dom.remoteCanvasWrap || !dom.remoteViewport) return;
    if (rState.zoom <= 1.01) {
      rState.zoom = 1.0;
      rState.panX = 0;
      rState.panY = 0;
      return;
    }
    const bw = dom.remoteCanvasWrap.offsetWidth;
    const bh = dom.remoteCanvasWrap.offsetHeight;
    const maxX = Math.max(0, (bw * rState.zoom - dom.remoteViewport.clientWidth) * 0.5 + 40);
    const maxY = Math.max(0, (bh * rState.zoom - dom.remoteViewport.clientHeight) * 0.5 + 40);
    rState.panX = Math.max(-maxX, Math.min(maxX, rState.panX));
    rState.panY = Math.max(-maxY, Math.min(maxY, rState.panY));
  }

  function applyZoomTransform() {
    if (!dom.remoteCanvasWrap) return;
    clampPan();
    dom.remoteCanvasWrap.style.transform = `translate3d(${rState.panX}px, ${rState.panY}px, 0) scale(${rState.zoom})`;
    if (dom.remoteZoomResetBtn) {
      dom.remoteZoomResetBtn.textContent = `${Math.round(rState.zoom * 100)}%`;
    }
    if (dom.remoteZoomPill) {
      dom.remoteZoomPill.hidden = rState.zoom <= 1.02 && !IS_TOUCH_DEVICE;
    }
  }

  function setZoom(newZoom) {
    rState.zoom = Math.max(1.0, Math.min(4.0, Number(newZoom) || 1.0));
    applyZoomTransform();
  }

  function resetZoom() {
    rState.zoom = 1.0;
    rState.panX = 0;
    rState.panY = 0;
    applyZoomTransform();
  }

  // ==================== Monitor & Quality Controls ====================

  function renderMonitorButtons() {
    if (!dom.remoteMonitorGroup) return;
    dom.remoteMonitorGroup.innerHTML = "";
    if (!rState.monitors || rState.monitors.length <= 1) {
      dom.remoteMonitorGroup.hidden = true;
      return;
    }
    dom.remoteMonitorGroup.hidden = false;
    rState.monitors.forEach((m, index) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "r-pill" + (m.id === rState.activeMonitor ? " active" : "");
      btn.textContent = m.id === -1 ? "全屏总览" : m.primary ? "主屏" : `副屏 ${index + 1}`;
      btn.title = m.name;
      btn.setAttribute("aria-pressed", m.id === rState.activeMonitor ? "true" : "false");
      btn.addEventListener("click", () => {
        rState.activeMonitor = m.id;
        renderMonitorButtons();
        sendWsJson({ t: "cfg", monitor: m.id });
      });
      dom.remoteMonitorGroup.appendChild(btn);
    });
  }

  function syncQualityButtons() {
    dom.remoteQualityBtns.forEach((btn) => {
      const q = btn.getAttribute("data-remote-quality");
      const isAct = q === rState.quality;
      btn.classList.toggle("active", isAct);
      btn.setAttribute("aria-pressed", isAct ? "true" : "false");
    });
  }

  function syncPointerModeUI() {
    const isTrackpad = rState.pointerMode === "trackpad";
    if (dom.remoteModeDirectBtn) {
      dom.remoteModeDirectBtn.classList.toggle("active", !isTrackpad);
      dom.remoteModeDirectBtn.setAttribute("aria-pressed", !isTrackpad ? "true" : "false");
    }
    if (dom.remoteModeTrackpadBtn) {
      dom.remoteModeTrackpadBtn.classList.toggle("active", isTrackpad);
      dom.remoteModeTrackpadBtn.setAttribute("aria-pressed", isTrackpad ? "true" : "false");
    }
    if (dom.virtualCursor) {
      dom.virtualCursor.hidden = !isTrackpad;
    }
    updateVirtualCursorPosition();
  }

  function updateVirtualCursorPosition() {
    if (!dom.virtualCursor || rState.pointerMode !== "trackpad") return;
    dom.virtualCursor.style.left = `${(rState.cursorX * 100).toFixed(2)}%`;
    dom.virtualCursor.style.top = `${(rState.cursorY * 100).toFixed(2)}%`;
  }

  function showTapRipple(normX, normY, isRight) {
    if (!dom.touchRipple) return;
    dom.touchRipple.style.left = `${(normX * 100).toFixed(2)}%`;
    dom.touchRipple.style.top = `${(normY * 100).toFixed(2)}%`;
    dom.touchRipple.classList.toggle("is-right", Boolean(isRight));
    dom.touchRipple.classList.remove("animate");
    void dom.touchRipple.offsetWidth;
    dom.touchRipple.classList.add("animate");
  }

  // ==================== Desktop Mouse + iPad/iPhone Touch Engine ====================

  function clientPointToNormalized(clientX, clientY) {
    const surface = dom.remoteCanvasWrap || dom.remoteCanvas;
    const rect = surface.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return { x: 0.5, y: 0.5 };
    const x = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    const y = Math.max(0, Math.min(1, (clientY - rect.top) / rect.height));
    return { x, y };
  }

  function bindMouseAndTouchInput() {
    const cv = dom.remoteCanvasWrap || dom.remoteCanvas;
    const vp = dom.remoteViewport;
    if (!cv || !vp) return;

    let lastMoveSent = 0;
    let mouseButtonsDown = false;

    // 1. Desktop Physical Mouse Events (only fire for non-touch pointer)
    cv.addEventListener("contextmenu", (e) => e.preventDefault());

    cv.addEventListener("pointerdown", (e) => {
      if (e.pointerType === "touch") return;
      e.preventDefault();
      vp.focus({ preventScroll: true });
      const pt = clientPointToNormalized(e.clientX, e.clientY);
      rState.cursorX = pt.x;
      rState.cursorY = pt.y;
      const btn = e.button === 2 ? "right" : e.button === 1 ? "middle" : "left";
      mouseButtonsDown = true;
      cv.setPointerCapture(e.pointerId);
      sendWsJson({ t: "mouse", a: "down", x: pt.x, y: pt.y, b: btn });
    });

    cv.addEventListener("pointermove", (e) => {
      if (e.pointerType === "touch") return;
      const now = performance.now();
      const minGap = rState.transport === "webrtc" ? 8 : 16;
      if (!mouseButtonsDown && now - lastMoveSent < minGap) return;
      lastMoveSent = now;
      const pt = clientPointToNormalized(e.clientX, e.clientY);
      rState.cursorX = pt.x;
      rState.cursorY = pt.y;
      sendWsJson({ t: "mouse", a: "move", x: pt.x, y: pt.y });
    });

    cv.addEventListener("pointerup", (e) => {
      if (e.pointerType === "touch") return;
      e.preventDefault();
      mouseButtonsDown = false;
      const pt = clientPointToNormalized(e.clientX, e.clientY);
      const btn = e.button === 2 ? "right" : e.button === 1 ? "middle" : "left";
      sendWsJson({ t: "mouse", a: "up", x: pt.x, y: pt.y, b: btn });
    });

    cv.addEventListener(
      "wheel",
      (e) => {
        e.preventDefault();
        const pt = clientPointToNormalized(e.clientX, e.clientY);
        const dy = e.deltaY < 0 ? 120 : -120;
        sendWsJson({ t: "mouse", a: "wheel", x: pt.x, y: pt.y, dy });
      },
      { passive: false }
    );

    // 2. iPhone / iPad Multi-Touch Engine (Direct Tap + Relative Virtual Trackpad + 2-Finger Pinch/Scroll)
    let tStartTime = 0;
    let tStartX = 0;
    let tStartY = 0;
    let tLastX = 0;
    let tLastY = 0;
    let tMoved = false;
    let tDirectDragging = false;
    let longPressTimer = null;
    let longPressFired = false;
    let lastTapTime = 0;

    // Two-finger gesture state
    let twoFingerActive = false;
    let pinchStartDist = 0;
    let pinchStartZoom = 1.0;
    let twoMidX = 0;
    let twoMidY = 0;
    let wheelAccum = 0;

    function clearLongPress() {
      if (longPressTimer) {
        clearTimeout(longPressTimer);
        longPressTimer = null;
      }
    }

    vp.addEventListener(
      "touchstart",
      (e) => {
        if (!rState.connected) return;
        if (e.target.closest(".remote-zoom-pill") || e.target.closest(".remote-exit-immersive")) {
          return;
        }
        e.preventDefault();

        if (e.touches.length >= 2) {
          clearLongPress();
          if (tDirectDragging) {
            sendWsJson({ t: "mouse", a: "up", x: rState.cursorX, y: rState.cursorY, b: "left" });
            tDirectDragging = false;
          }
          twoFingerActive = true;
          const t0 = e.touches[0];
          const t1 = e.touches[1];
          pinchStartDist = Math.hypot(t1.clientX - t0.clientX, t1.clientY - t0.clientY);
          pinchStartZoom = rState.zoom;
          twoMidX = (t0.clientX + t1.clientX) * 0.5;
          twoMidY = (t0.clientY + t1.clientY) * 0.5;
          wheelAccum = 0;
          return;
        }

        twoFingerActive = false;
        const touch = e.touches[0];
        tStartTime = performance.now();
        tStartX = touch.clientX;
        tStartY = touch.clientY;
        tLastX = touch.clientX;
        tLastY = touch.clientY;
        tMoved = false;
        longPressFired = false;

        if (rState.pointerMode === "direct") {
          const pt = clientPointToNormalized(touch.clientX, touch.clientY);
          rState.cursorX = pt.x;
          rState.cursorY = pt.y;
          clearLongPress();
          longPressTimer = setTimeout(() => {
            if (!tMoved && !twoFingerActive) {
              longPressFired = true;
              showTapRipple(pt.x, pt.y, true);
              sendWsJson({ t: "mouse", a: "click", x: pt.x, y: pt.y, b: "right" });
            }
          }, 460);
        }
      },
      { passive: false }
    );

    vp.addEventListener(
      "touchmove",
      (e) => {
        if (!rState.connected) return;
        if (e.target.closest(".remote-zoom-pill") || e.target.closest(".remote-exit-immersive")) {
          return;
        }
        e.preventDefault();

        if (e.touches.length >= 2) {
          clearLongPress();
          const t0 = e.touches[0];
          const t1 = e.touches[1];
          const dist = Math.hypot(t1.clientX - t0.clientX, t1.clientY - t0.clientY);
          const midX = (t0.clientX + t1.clientX) * 0.5;
          const midY = (t0.clientY + t1.clientY) * 0.5;
          const dMidX = midX - twoMidX;
          const dMidY = midY - twoMidY;

          // Pinch zoom if finger spread changed noticeably (> 10%)
          if (pinchStartDist > 20 && Math.abs(dist - pinchStartDist) > 18) {
            setZoom(pinchStartZoom * (dist / pinchStartDist));
          }

          if (rState.zoom > 1.03) {
            rState.panX += dMidX;
            rState.panY += dMidY;
            applyZoomTransform();
          } else {
            // Two-finger vertical slide sends smooth mouse-wheel scroll!
            wheelAccum += dMidY;
            if (Math.abs(wheelAccum) >= 22) {
              const steps = Math.trunc(wheelAccum / 22);
              wheelAccum -= steps * 22;
              sendWsJson({
                t: "mouse",
                a: "wheel",
                x: rState.cursorX,
                y: rState.cursorY,
                dy: steps * 120,
              });
            }
          }

          twoMidX = midX;
          twoMidY = midY;
          return;
        }

        if (twoFingerActive) return;

        const touch = e.touches[0];
        const dx = touch.clientX - tLastX;
        const dy = touch.clientY - tLastY;
        tLastX = touch.clientX;
        tLastY = touch.clientY;

        if (Math.hypot(touch.clientX - tStartX, touch.clientY - tStartY) > 7) {
          tMoved = true;
          clearLongPress();
        }

        if (rState.pointerMode === "trackpad") {
          // Relative trackpad movement with subtle velocity acceleration
          const vpW = Math.max(240, vp.clientWidth);
          const vpH = Math.max(200, vp.clientHeight);
          const speed = Math.hypot(dx, dy);
          const accel = speed > 18 ? 1.55 : speed > 8 ? 1.25 : 1.0;
          rState.cursorX = Math.max(0, Math.min(1, rState.cursorX + (dx * accel) / (vpW * 0.75)));
          rState.cursorY = Math.max(0, Math.min(1, rState.cursorY + (dy * accel) / (vpH * 0.75)));
          updateVirtualCursorPosition();

          const now = performance.now();
          const minGap = rState.transport === "webrtc" ? 8 : 18;
          if (now - lastMoveSent >= minGap) {
            lastMoveSent = now;
            sendWsJson({ t: "mouse", a: "move", x: rState.cursorX, y: rState.cursorY });
          }
        } else if (tMoved && !longPressFired) {
          // Direct mode: 1-finger drag performs left-mouse drag (or pans viewport when zoomed in!)
          if (rState.zoom > 1.05 && !rState.dragLocked) {
            rState.panX += dx;
            rState.panY += dy;
            applyZoomTransform();
          } else {
            const pt = clientPointToNormalized(touch.clientX, touch.clientY);
            rState.cursorX = pt.x;
            rState.cursorY = pt.y;
            if (!tDirectDragging) {
              tDirectDragging = true;
              sendWsJson({ t: "mouse", a: "down", x: pt.x, y: pt.y, b: "left" });
            } else {
              const now = performance.now();
              const minGap = rState.transport === "webrtc" ? 8 : 18;
              if (now - lastMoveSent >= minGap) {
                lastMoveSent = now;
                sendWsJson({ t: "mouse", a: "move", x: pt.x, y: pt.y });
              }
            }
          }
        }
      },
      { passive: false }
    );

    vp.addEventListener(
      "touchend",
      (e) => {
        if (!rState.connected) return;
        clearLongPress();

        if (tDirectDragging) {
          tDirectDragging = false;
          sendWsJson({ t: "mouse", a: "up", x: rState.cursorX, y: rState.cursorY, b: "left" });
          return;
        }

        if (twoFingerActive) {
          if (e.touches.length === 0) twoFingerActive = false;
          return;
        }

        if (!tMoved && !longPressFired && performance.now() - tStartTime < 420) {
          const btn = rState.rightClickArmed ? "right" : "left";
          if (rState.rightClickArmed) {
            setRightClickArmed(false);
          }

          const now = performance.now();
          const isDouble = btn === "left" && now - lastTapTime < 310;
          lastTapTime = isDouble ? 0 : now;

          showTapRipple(rState.cursorX, rState.cursorY, btn === "right");
          sendWsJson({
            t: "mouse",
            a: isDouble ? "dblclick" : "click",
            x: rState.cursorX,
            y: rState.cursorY,
            b: btn,
          });
        }
      },
      { passive: false }
    );
  }

  // ==================== Desktop Physical Keyboard Capture ====================

  function bindPhysicalKeyboard() {
    if (!dom.remoteViewport) return;
    dom.remoteViewport.addEventListener("keydown", (e) => {
      if (!rState.connected) return;
      if (document.activeElement === dom.remoteTextInput || document.activeElement === dom.remotePinInput) {
        return;
      }
      e.preventDefault();
      const mods = [];
      if (e.metaKey) mods.push("meta");
      if (e.ctrlKey) mods.push("ctrl");
      if (e.shiftKey) mods.push("shift");
      if (e.altKey) mods.push("alt");
      sendWsJson({ t: "key", a: "tap", k: e.key, mods });
    });
  }

  // ==================== Mobile Dock, System Hotkeys & Fullscreen ====================

  function setRightClickArmed(armed) {
    rState.rightClickArmed = Boolean(armed);
    if (dom.dockRightClickBtn) {
      dom.dockRightClickBtn.classList.toggle("active", rState.rightClickArmed);
      dom.dockRightClickBtn.setAttribute("aria-pressed", rState.rightClickArmed ? "true" : "false");
    }
  }

  function toggleDragLock(forceState) {
    const next = typeof forceState === "boolean" ? forceState : !rState.dragLocked;
    rState.dragLocked = next;
    if (dom.dockDragLockBtn) {
      dom.dockDragLockBtn.classList.toggle("active", next);
      dom.dockDragLockBtn.setAttribute("aria-pressed", next ? "true" : "false");
    }
    sendWsJson({
      t: "mouse",
      a: next ? "down" : "up",
      x: rState.cursorX,
      y: rState.cursorY,
      b: "left",
    });
  }

  function setImmersiveFullscreen(enable) {
    rState.immersive = Boolean(enable);
    document.body.classList.toggle("remote-immersive", rState.immersive);
    if (dom.remoteExitImmersiveBtn) {
      dom.remoteExitImmersiveBtn.hidden = !rState.immersive;
    }
    if (dom.remoteFullscreenBtn) {
      dom.remoteFullscreenBtn.classList.toggle("active", rState.immersive);
      dom.remoteFullscreenBtn.setAttribute("aria-pressed", rState.immersive ? "true" : "false");
    }

    if (rState.immersive) {
      const elFs = dom.remoteStageWrap;
      if (elFs && elFs.requestFullscreen && !/iPhone/i.test(navigator.userAgent || "")) {
        elFs.requestFullscreen().catch(() => {});
      }
    } else if (document.fullscreenElement && document.exitFullscreen) {
      document.exitFullscreen().catch(() => {});
    }
    setTimeout(fitCanvasLayout, 60);
  }

  function sendTextFromDrawer(viaPaste) {
    if (!dom.remoteTextInput) return;
    const val = dom.remoteTextInput.value;
    if (!val) return;
    sendWsJson({ t: "text", v: val, paste: Boolean(viaPaste) });
    dom.remoteTextInput.value = "";
    notifyToast(viaPaste ? "已写入远端剪贴板并粘贴" : "已发送文本到电脑");
  }

  // ==================== Mode / Tab Switching Integration ====================

  function setRemoteViewActive(active) {
    rState.active = Boolean(active);
    if (dom.modeWorkbenchBtn) {
      dom.modeWorkbenchBtn.classList.toggle("active", !rState.active);
      dom.modeWorkbenchBtn.setAttribute("aria-selected", !rState.active ? "true" : "false");
    }
    if (dom.modeRemoteBtn) {
      dom.modeRemoteBtn.classList.toggle("active", rState.active);
      dom.modeRemoteBtn.setAttribute("aria-selected", rState.active ? "true" : "false");
    }
    if (dom.tabRemote) {
      dom.tabRemote.classList.toggle("active", rState.active);
      dom.tabRemote.setAttribute("aria-selected", rState.active ? "true" : "false");
    }
    if (rState.active) {
      const tc = qs("tabClipboard");
      const tf = qs("tabFiles");
      if (tc) {
        tc.classList.remove("active");
        tc.setAttribute("aria-selected", "false");
      }
      if (tf) {
        tf.classList.remove("active");
        tf.setAttribute("aria-selected", "false");
      }
    } else {
      const tc = qs("tabClipboard");
      const cp = qs("clipboardPane");
      if (tc && cp && cp.getAttribute("data-mobile-hidden") !== "true") {
        tc.classList.add("active");
        tc.setAttribute("aria-selected", "true");
      }
    }

    if (dom.workbenchMain) {
      dom.workbenchMain.hidden = rState.active;
    }
    if (dom.remoteSection) {
      dom.remoteSection.hidden = !rState.active;
    }

    if (rState.active) {
      if (rState.wantConnected && !rState.connected && !rState.connecting) {
        scheduleAutoReconnect(true);
      } else if (!rState.connected && !rState.connecting) {
        refreshRemoteStatus({ quiet: true });
      } else {
        setTimeout(fitCanvasLayout, 30);
      }
    } else {
      stopGatePollLoop();
      if (rState.immersive) {
        setImmersiveFullscreen(false);
      }
    }
  }

  function bindControls() {
    if (dom.modeWorkbenchBtn) {
      dom.modeWorkbenchBtn.addEventListener("click", () => {
        setRemoteViewActive(false);
      });
    }
    if (dom.modeRemoteBtn) {
      dom.modeRemoteBtn.addEventListener("click", () => {
        setRemoteViewActive(true);
      });
    }

    const authForm = qs("remoteAuthForm");
    if (authForm) {
      authForm.addEventListener("submit", handleConnectSubmit);
    }

    dom.remoteQualityBtns.forEach((btn) => {
      btn.addEventListener("click", () => {
        const q = btn.getAttribute("data-remote-quality");
        if (!q) return;
        rState.userPickedQuality = true;
        rState.quality = q;
        syncQualityButtons();
        sendWsJson({ t: "cfg", quality: q });
      });
    });

    if (dom.remoteModeDirectBtn) {
      dom.remoteModeDirectBtn.addEventListener("click", () => {
        rState.pointerMode = "direct";
        syncPointerModeUI();
      });
    }
    if (dom.remoteModeTrackpadBtn) {
      dom.remoteModeTrackpadBtn.addEventListener("click", () => {
        rState.pointerMode = "trackpad";
        syncPointerModeUI();
      });
    }

    if (dom.remoteShortcutsToggleBtn && dom.remoteShortcutsBar) {
      dom.remoteShortcutsToggleBtn.addEventListener("click", () => {
        const nextHidden = !dom.remoteShortcutsBar.hidden;
        dom.remoteShortcutsBar.hidden = nextHidden;
        dom.remoteShortcutsToggleBtn.classList.toggle("active", !nextHidden);
        dom.remoteShortcutsToggleBtn.setAttribute("aria-expanded", !nextHidden ? "true" : "false");
        setTimeout(fitCanvasLayout, 20);
      });
    }

    function toggleKeyDrawer(forceOpen) {
      if (!dom.remoteKeyDrawer) return;
      const open = typeof forceOpen === "boolean" ? forceOpen : dom.remoteKeyDrawer.hidden;
      dom.remoteKeyDrawer.hidden = !open;
      if (dom.remoteKeyboardToggleBtn) {
        dom.remoteKeyboardToggleBtn.classList.toggle("active", open);
        dom.remoteKeyboardToggleBtn.setAttribute("aria-expanded", open ? "true" : "false");
      }
      if (dom.dockKeyboardBtn) {
        dom.dockKeyboardBtn.classList.toggle("active", open);
      }
      setTimeout(() => {
        fitCanvasLayout();
        if (open && dom.remoteTextInput) {
          dom.remoteTextInput.focus();
        }
      }, 30);
    }

    if (dom.remoteKeyboardToggleBtn) {
      dom.remoteKeyboardToggleBtn.addEventListener("click", () => toggleKeyDrawer());
    }
    if (dom.dockKeyboardBtn) {
      dom.dockKeyboardBtn.addEventListener("click", () => toggleKeyDrawer());
    }
    if (dom.remoteCloseKeyDrawerBtn) {
      dom.remoteCloseKeyDrawerBtn.addEventListener("click", () => toggleKeyDrawer(false));
    }

    if (dom.remoteFullscreenBtn) {
      dom.remoteFullscreenBtn.addEventListener("click", () => {
        setImmersiveFullscreen(!rState.immersive);
      });
    }
    if (dom.remoteExitImmersiveBtn) {
      dom.remoteExitImmersiveBtn.addEventListener("click", () => {
        setImmersiveFullscreen(false);
      });
    }
    document.addEventListener("fullscreenchange", () => {
      if (!document.fullscreenElement && rState.immersive && !/iPhone/i.test(navigator.userAgent || "")) {
        setImmersiveFullscreen(false);
      }
    });

    if (dom.remoteDisconnectBtn) {
      dom.remoteDisconnectBtn.addEventListener("click", () => disconnectRemote({ manual: true }));
    }

    // Zoom pill buttons (WCAG non-drag zoom alternative)
    if (dom.remoteZoomInBtn) {
      dom.remoteZoomInBtn.addEventListener("click", () => setZoom(rState.zoom + 0.35));
    }
    if (dom.remoteZoomOutBtn) {
      dom.remoteZoomOutBtn.addEventListener("click", () => setZoom(rState.zoom - 0.35));
    }
    if (dom.remoteZoomResetBtn) {
      dom.remoteZoomResetBtn.addEventListener("click", resetZoom);
    }

    // System Hotkey Buttons
    document.querySelectorAll("[data-remote-hotkey]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const hid = btn.getAttribute("data-remote-hotkey");
        if (hid) {
          sendWsJson({ t: "hotkey", id: hid });
          notifyToast(`已发送 ${btn.textContent.trim()}`);
        }
      });
    });

    // Special Key Buttons inside Keyboard Drawer
    document.querySelectorAll("[data-remote-key]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const k = btn.getAttribute("data-remote-key");
        if (k) {
          sendWsJson({ t: "key", a: "tap", k, mods: [] });
        }
      });
    });

    if (dom.remoteSendTextBtn) {
      dom.remoteSendTextBtn.addEventListener("click", () => sendTextFromDrawer(false));
    }
    if (dom.remotePasteTextBtn) {
      dom.remotePasteTextBtn.addEventListener("click", () => sendTextFromDrawer(true));
    }
    if (dom.remoteTextInput) {
      dom.remoteTextInput.addEventListener("keydown", (e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          sendTextFromDrawer(false);
        }
      });
    }

    // Mobile Tactile Dock Controls
    if (dom.dockLeftClickBtn) {
      dom.dockLeftClickBtn.addEventListener("click", () => {
        showTapRipple(rState.cursorX, rState.cursorY, false);
        sendWsJson({ t: "mouse", a: "click", x: rState.cursorX, y: rState.cursorY, b: "left" });
      });
    }
    if (dom.dockRightClickBtn) {
      dom.dockRightClickBtn.addEventListener("click", () => {
        if (rState.pointerMode === "trackpad") {
          showTapRipple(rState.cursorX, rState.cursorY, true);
          sendWsJson({ t: "mouse", a: "click", x: rState.cursorX, y: rState.cursorY, b: "right" });
        } else {
          setRightClickArmed(!rState.rightClickArmed);
          if (rState.rightClickArmed) {
            notifyToast("点击画面任意位置即可触发右键");
          }
        }
      });
    }
    if (dom.dockDragLockBtn) {
      dom.dockDragLockBtn.addEventListener("click", () => toggleDragLock());
    }
    if (dom.dockWheelUpBtn) {
      dom.dockWheelUpBtn.addEventListener("click", () => {
        sendWsJson({ t: "mouse", a: "wheel", x: rState.cursorX, y: rState.cursorY, dy: 240 });
      });
    }
    if (dom.dockWheelDownBtn) {
      dom.dockWheelDownBtn.addEventListener("click", () => {
        sendWsJson({ t: "mouse", a: "wheel", x: rState.cursorX, y: rState.cursorY, dy: -240 });
      });
    }

    window.addEventListener("resize", () => {
      if (rState.active && rState.connected) {
        fitCanvasLayout();
      }
    });
  }

  function handleMobileWakeOrHostAlive() {
    if (document.visibilityState === "hidden") return;
    if (rState.wantConnected) {
      if (!rState.connected && !rState.connecting) {
        scheduleAutoReconnect(true);
      } else if (rState.connected) {
        // Probe existing session immediately on iPad/iPhone wake-up; if socket froze while suspended, heal in 1.6s!
        const probeStarted = performance.now();
        sendWsJson({ t: "ping", ts: probeStarted });
        if (dom.remoteVideo && !dom.remoteVideo.hidden && dom.remoteVideo.paused) {
          dom.remoteVideo.play().catch(() => {});
        }
        setTimeout(() => {
          if (
            rState.connected &&
            rState.wantConnected &&
            document.visibilityState !== "hidden" &&
            rState.lastPongAt < probeStarted
          ) {
            handleUnexpectedDrop("设备唤醒 · 正在恢复画面...");
          }
        }, 1600);
      }
    } else if (rState.active && !rState.connected && !rState.connecting) {
      refreshRemoteStatus({ quiet: true });
    }
  }

  function bindLifecycleRecovery() {
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "visible") {
        handleMobileWakeOrHostAlive();
      }
    });
    window.addEventListener("pageshow", () => {
      handleMobileWakeOrHostAlive();
    });
    window.addEventListener("online", () => {
      handleMobileWakeOrHostAlive();
    });
  }

  function init() {
    initDom();
    if (!dom.remoteSection) return;
    bindControls();
    bindMouseAndTouchInput();
    bindPhysicalKeyboard();
    bindLifecycleRecovery();
    syncQualityButtons();
    syncPointerModeUI();
  }

  window.LanBridgeRemote = {
    setActive: setRemoteViewActive,
    isActive: () => rState.active,
    refreshStatus: refreshRemoteStatus,
    onHostAlive: handleMobileWakeOrHostAlive,
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
