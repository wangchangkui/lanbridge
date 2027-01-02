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
  let editingProfileId = null;
  let aiDraftProfile = null;
  let pendingDeleteId = null;
  let pendingDeleteTimer = null;
  let aiFormInitialized = false;
  let aiSysPromptInitialized = false;

  const TAB_TITLES = {
    overview: "概览",
    remote: "远程桌面",
    ai: "AI 操控",
    settings: "偏好设置",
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
    $("pageTitle").textContent = TAB_TITLES[tab] || TAB_TITLES.overview;
    document.querySelectorAll(".nav-item").forEach((btn) => {
      const on = btn.dataset.tab === tab;
      btn.classList.toggle("active", on);
      btn.setAttribute("aria-pressed", String(on));
    });
    $("paneOverview").hidden = tab !== "overview";
    $("paneRemote").hidden = tab !== "remote";
    $("paneAi").hidden = tab !== "ai";
    $("paneSettings").hidden = tab !== "settings";
    if (tab === "ai") {
      syncGuidesSilently();
    }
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
    if (data.platform === "win32") {
      $("privBadgeWrap").hidden = false;
      if (data.is_elevated) {
        $("privBadgeText").textContent = "管理员运行";
        $("privBadgeText").className = "pill pill-ok";
        $("privWarnWrap").hidden = true;
      } else {
        $("privBadgeText").textContent = "普通权限";
        $("privBadgeText").className = "pill pill-neutral";
        $("privWarnWrap").hidden = false;
      }
    } else {
      $("privBadgeWrap").hidden = true;
    }
    if (data.primary_https_url) {
      $("httpsPill").hidden = false;
      $("httpsPill").textContent = `HTTPS ${data.https_port}`;
    } else {
      $("httpsPill").hidden = true;
    }
    const webPwOn = !!data.web_password_enabled;
    if ($("webPwOverviewPill")) {
      $("webPwOverviewPill").hidden = !webPwOn;
    }
    if ($("webPwBadge")) {
      $("webPwBadge").textContent = webPwOn ? "已启用" : "未启用";
      $("webPwBadge").className = webPwOn ? "pill pill-ok" : "pill pill-neutral";
    }
    if ($("inputWebPassword")) {
      $("inputWebPassword").placeholder = webPwOn
        ? "已开启密码保护；输入新密码可修改"
        : "输入新访问密码（至少 4 位）";
    }
    if ($("btnSaveWebPassword")) {
      $("btnSaveWebPassword").textContent = webPwOn ? "更新密码" : "保存并启用";
    }
    if ($("webPwActiveActions")) {
      $("webPwActiveActions").hidden = !webPwOn;
    }

    // Remote desktop overview + tab
    const rmOn = !!rm.enabled;
    $("remoteNavDot").classList.toggle("off", !rmOn);
    $("rmEnabledToggle").checked = rmOn;
    $("ovRemoteBadge").textContent = rmOn ? (rm.webrtc_available ? "WebRTC 就绪" : "启动中") : "已关闭";
    $("ovRemoteBadge").className = rmOn && rm.webrtc_available ? "pill pill-ok" : "pill pill-warn";
    if (mons.length > 0) {
      const m0 = mons[0];
      const suffix = mons.length > 1 ? `（${mons.length} 屏）` : "";
      $("ovRemoteMeta").textContent = `${m0.w}×${m0.h} ${m0.hz}Hz${suffix}`;
    } else {
      $("ovRemoteMeta").textContent = rmOn ? "等待显示器" : "已关闭";
    }
    $("rmMonCount").textContent = `${mons.length} 屏`;
    $("rmMonList").innerHTML = mons
      .map(
        (m) => `
      <div class="mon-item">
        <div>
          <div class="mon-name">${m.name || `显示器 ${m.id + 1}`}</div>
          <div class="mon-spec">${m.w}×${m.h} ${m.hz}Hz · (${m.x}, ${m.y})</div>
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
      $("hotkeyStatusHint").hidden = false;
    } else {
      $("hotkeyStatusHint").textContent = "";
      $("hotkeyStatusHint").hidden = true;
    }

    // AI
    const aiLabel = data.ai_active_label || "未配置模型";
    $("ovAiLabel").textContent = aiLabel;
    const profiles = getSavedProfiles();
    if (!aiFormInitialized) {
      const activeId = (data.ai_config && data.ai_config.active_profile_id) || "";
      const initial = profiles.find((p) => p.id === activeId) || profiles[0] || null;
      if (initial) {
        editingProfileId = initial.id;
        loadAiFormFromProfile(initial);
      }
      aiFormInitialized = true;
    } else if (aiDraftProfile && editingProfileId === aiDraftProfile.id) {
      renderCodexAccounts(getCodexAccounts(), $("aiCodexAccount").value || "");
    } else if (!profiles.some((p) => p.id === editingProfileId)) {
      const fallback = profiles[0] || null;
      if (fallback) {
        editingProfileId = fallback.id;
        loadAiFormFromProfile(fallback);
      }
    }
    renderAiProfiles();
    if (!aiSysPromptInitialized) {
      $("aiSystemPrompt").value = (data.ai_config && typeof data.ai_config.system_prompt === "string")
        ? data.ai_config.system_prompt
        : "";
      aiSysPromptInitialized = true;
    }
    syncSysPromptBadge();
    renderAiGuides(data.ai_config && data.ai_config.guides);
    renderAiMcp(data.ai_config && data.ai_config.mcp);
    renderAiMemory(data.ai_config && data.ai_config.memory);
    const versionEl = $("versionLabel");
    if (versionEl) versionEl.textContent = `LanBridge ${data.version}`;
  }

  const INLINE_SKILL_PREVIEW_LIMIT = 4;
  const SKILL_LIST_PAGE_CHUNK = 60;
  let allGuidesCache = [];
  let skillDetailCache = new Map();
  let skillsModalFilter = "all";
  let skillsModalQuery = "";
  let skillsFilteredList = [];
  let skillsRenderedCount = 0;
  let selectedSkillId = "";
  let skillsModalOpener = null;
  let pendingDeleteLearnedId = "";
  let pendingDeleteLearnedTimer = null;

  function classifyGuideItem(item) {
    if (item && item.learned) return "learned";
    if (item && item.is_skill_bundle) return "bundle";
    return "manual";
  }

  function createGuideTypeSvg(kind, size = 13) {
    const svgNs = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(svgNs, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("width", String(size));
    svg.setAttribute("height", String(size));
    svg.setAttribute("fill", "none");
    svg.setAttribute("stroke", "currentColor");
    svg.setAttribute("stroke-width", "2");
    svg.setAttribute("stroke-linecap", "round");
    svg.setAttribute("stroke-linejoin", "round");
    svg.setAttribute("aria-hidden", "true");
    if (kind === "bundle") {
      const p = document.createElementNS(svgNs, "path");
      p.setAttribute("d", "M21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16z");
      const pl = document.createElementNS(svgNs, "polyline");
      pl.setAttribute("points", "3.27 6.96 12 12.01 20.73 6.96");
      const ln = document.createElementNS(svgNs, "line");
      ln.setAttribute("x1", "12");
      ln.setAttribute("y1", "22.08");
      ln.setAttribute("x2", "12");
      ln.setAttribute("y2", "12");
      svg.append(p, pl, ln);
    } else if (kind === "learned") {
      const p = document.createElementNS(svgNs, "path");
      p.setAttribute("d", "M12 3l2.2 6.6L21 12l-6.8 2.4L12 21l-2.2-6.6L3 12l6.8-2.4z");
      svg.appendChild(p);
    } else {
      const p1 = document.createElementNS(svgNs, "path");
      p1.setAttribute("d", "M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z");
      const p2 = document.createElementNS(svgNs, "polyline");
      p2.setAttribute("points", "14 2 14 8 20 8");
      svg.append(p1, p2);
    }
    return svg;
  }

  function renderAiGuides(guides) {
    const countEl = $("aiGuidesCount");
    const listEl = $("aiGuidesList");
    const emptyEl = $("aiGuidesEmpty");
    const openBtn = $("btnOpenGuidesDir");
    if (!countEl || !listEl) return;
    const g = guides || { dir: "", count: 0, items: [] };
    const items = Array.isArray(g.items) ? g.items : [];
    allGuidesCache = items;

    const count = typeof g.count === "number" ? g.count : items.length;
    let bundleCnt = 0;
    let learnedCnt = 0;
    let manualCnt = 0;
    for (const it of items) {
      const cat = classifyGuideItem(it);
      if (cat === "bundle") bundleCnt++;
      else if (cat === "learned") learnedCnt++;
      else manualCnt++;
    }

    countEl.textContent = `${count} 份`;
    countEl.className = count > 0 ? "pill pill-ok" : "pill pill-neutral";
    if ($("catCountBundle")) $("catCountBundle").textContent = `${bundleCnt} 份`;
    if ($("catCountManual")) $("catCountManual").textContent = `${manualCnt} 份`;
    if ($("catCountLearned")) $("catCountLearned").textContent = `${learnedCnt} 份`;
    if (openBtn) {
      openBtn.title = g.dir ? `打开目录：${g.dir}` : "在资源管理器中打开提示词目录";
    }

    listEl.textContent = "";
    if (!items.length) {
      listEl.hidden = true;
      if (emptyEl) emptyEl.hidden = false;
      if ($("skillsModal") && !$("skillsModal").hidden) refreshSkillsModalView(false);
      return;
    }
    if (emptyEl) emptyEl.hidden = true;
    listEl.hidden = false;

    const previewItems = items.slice(0, INLINE_SKILL_PREVIEW_LIMIT);
    for (const item of previewItems) {
      const kind = classifyGuideItem(item);
      const chip = document.createElement("button");
      chip.type = "button";
      chip.className = kind === "learned"
        ? "guide-chip guide-chip-learned"
        : (kind === "bundle" ? "guide-chip guide-chip-bundle" : "guide-chip");

      const rawName = (item.name || item.id || "").replace(/（默认示例）$/, "");
      const label = document.createElement("span");
      label.textContent = rawName || item.id || "";
      chip.title = `${rawName || item.id} — 点击查看全文详情`;
      chip.onclick = () => openSkillsModal({ filter: "all", selectId: item.id, opener: chip });

      chip.append(createGuideTypeSvg(kind, 13), label);
      listEl.appendChild(chip);
    }

    const hiddenRemain = items.length - previewItems.length;
    if (hiddenRemain > 0) {
      const moreBtn = document.createElement("button");
      moreBtn.type = "button";
      moreBtn.className = "guide-chip guide-chip-more";
      moreBtn.textContent = `+${hiddenRemain} 查看全部`;
      moreBtn.setAttribute("aria-label", `还有 ${hiddenRemain} 份技能与提示词，点击打开检索库查看全部`);
      moreBtn.onclick = () => openSkillsModal({ filter: "all", opener: moreBtn });
      listEl.appendChild(moreBtn);
    }

    if ($("skillsModal") && !$("skillsModal").hidden) {
      refreshSkillsModalView(true);
    }
  }

  function clearPendingLearnedDelete() {
    pendingDeleteLearnedId = "";
    clearTimeout(pendingDeleteLearnedTimer);
    pendingDeleteLearnedTimer = null;
    if ($("btnDeleteLearnedSkill")) {
      $("btnDeleteLearnedSkill").textContent = "删除此自学习";
      $("btnDeleteLearnedSkill").className = "btn-outline btn-xs btn-danger-hover";
    }
  }

  function openSkillsModal(opts = {}) {
    const modal = $("skillsModal");
    if (!modal) return;
    skillsModalOpener = opts.opener || document.activeElement;
    skillsModalFilter = opts.filter || "all";
    skillsModalQuery = "";
    if ($("skillsSearchInput")) $("skillsSearchInput").value = "";
    if ($("btnClearSkillsSearch")) $("btnClearSkillsSearch").hidden = true;
    if (opts.selectId) selectedSkillId = opts.selectId;
    clearPendingLearnedDelete();
    modal.hidden = false;
    refreshSkillsModalView(Boolean(opts.selectId));
    setTimeout(() => {
      if ($("skillsSearchInput")) $("skillsSearchInput").focus();
    }, 20);
  }

  function closeSkillsModal() {
    const modal = $("skillsModal");
    if (!modal || modal.hidden) return;
    modal.hidden = true;
    clearPendingLearnedDelete();
    if (skillsModalOpener && typeof skillsModalOpener.focus === "function") {
      skillsModalOpener.focus();
    }
    skillsModalOpener = null;
  }

  function refreshSkillsModalView(preserveSelection) {
    const items = allGuidesCache || [];
    let bundleCnt = 0;
    let manualCnt = 0;
    let learnedCnt = 0;
    for (const it of items) {
      const cat = classifyGuideItem(it);
      if (cat === "bundle") bundleCnt++;
      else if (cat === "learned") learnedCnt++;
      else manualCnt++;
    }
    if ($("skillsModalTotalBadge")) {
      $("skillsModalTotalBadge").textContent = `共 ${items.length} 份`;
      $("skillsModalTotalBadge").className = items.length ? "pill pill-ok" : "pill pill-neutral";
    }
    if ($("tabCntAll")) $("tabCntAll").textContent = String(items.length);
    if ($("tabCntBundle")) $("tabCntBundle").textContent = String(bundleCnt);
    if ($("tabCntManual")) $("tabCntManual").textContent = String(manualCnt);
    if ($("tabCntLearned")) $("tabCntLearned").textContent = String(learnedCnt);

    document.querySelectorAll("#skillsFilterTabs .skills-filter-tab").forEach((tab) => {
      const active = tab.dataset.cat === skillsModalFilter;
      tab.classList.toggle("active", active);
      tab.setAttribute("aria-selected", String(active));
    });

    const q = (skillsModalQuery || "").trim().toLowerCase();
    skillsFilteredList = items.filter((it) => {
      const cat = classifyGuideItem(it);
      if (skillsModalFilter !== "all" && cat !== skillsModalFilter) return false;
      if (!q) return true;
      const hay = [
        it.name || "",
        it.id || "",
        it.relative_path || "",
        it.description || "",
        Array.isArray(it.match) ? it.match.join(" ") : "",
      ].join(" ").toLowerCase();
      return hay.includes(q);
    });

    const listEl = $("skillsMasterList");
    if (!listEl) return;
    listEl.innerHTML = "";
    skillsRenderedCount = 0;

    if (!skillsFilteredList.length) {
      const empty = document.createElement("div");
      empty.className = "skills-list-empty";
      empty.textContent = q ? "未找到匹配的技能或提示词，请换个关键词试试。" : "该分类下暂无条目。";
      listEl.appendChild(empty);
      if ($("skillsMasterFoot")) $("skillsMasterFoot").textContent = "0 项匹配";
      selectedSkillId = "";
      renderSkillInspectorEmpty();
      return;
    }

    if (!preserveSelection || !skillsFilteredList.some((x) => x.id === selectedSkillId)) {
      selectedSkillId = skillsFilteredList[0].id;
    }
    appendSkillsListChunk();
    if ($("skillsMasterFoot")) {
      $("skillsMasterFoot").textContent = q || skillsModalFilter !== "all"
        ? `匹配 ${skillsFilteredList.length} / ${items.length} 份`
        : `共 ${items.length} 份`;
    }
    selectSkillInModal(selectedSkillId, false);
  }

  function appendSkillsListChunk() {
    const listEl = $("skillsMasterList");
    if (!listEl || skillsRenderedCount >= skillsFilteredList.length) return;
    const frag = document.createDocumentFragment();
    const end = Math.min(skillsRenderedCount + SKILL_LIST_PAGE_CHUNK, skillsFilteredList.length);
    for (let i = skillsRenderedCount; i < end; i++) {
      const item = skillsFilteredList[i];
      const kind = classifyGuideItem(item);
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "skill-list-item";
      btn.dataset.skillId = item.id;
      btn.setAttribute("role", "option");
      const isSel = item.id === selectedSkillId;
      if (isSel) btn.classList.add("is-selected");
      btn.setAttribute("aria-selected", String(isSel));

      const iconWrap = document.createElement("span");
      iconWrap.className = `skill-list-icon ${kind === "bundle" ? "is-bundle" : (kind === "learned" ? "is-learned" : "")}`;
      iconWrap.appendChild(createGuideTypeSvg(kind, 14));

      const txt = document.createElement("div");
      txt.className = "skill-list-text";
      const nm = document.createElement("div");
      nm.className = "skill-list-name";
      nm.textContent = (item.name || item.id || "").replace(/（默认示例）$/, "");
      const sub = document.createElement("div");
      sub.className = "skill-list-sub";
      if (Array.isArray(item.match) && item.match.length) {
        sub.textContent = item.match.slice(0, 4).join(" · ");
      } else {
        sub.textContent = item.relative_path || item.id || "";
      }
      txt.append(nm, sub);
      btn.append(iconWrap, txt);
      btn.onclick = () => selectSkillInModal(item.id, true);
      frag.appendChild(btn);
    }
    listEl.appendChild(frag);
    skillsRenderedCount = end;
  }

  function renderSkillInspectorEmpty() {
    if ($("skillsDetailEmpty")) $("skillsDetailEmpty").hidden = false;
    if ($("skillsDetailContent")) $("skillsDetailContent").hidden = true;
  }

  async function selectSkillInModal(id, scrollIntoViewIfNeeded) {
    selectedSkillId = id;
    clearPendingLearnedDelete();
    const listEl = $("skillsMasterList");
    if (listEl) {
      // Ensure target index is rendered if selected programmatically beyond initial chunk
      const targetIdx = skillsFilteredList.findIndex((x) => x.id === id);
      while (targetIdx >= skillsRenderedCount && skillsRenderedCount < skillsFilteredList.length) {
        appendSkillsListChunk();
      }
      listEl.querySelectorAll(".skill-list-item").forEach((el) => {
        const match = el.dataset.skillId === id;
        el.classList.toggle("is-selected", match);
        el.setAttribute("aria-selected", String(match));
        if (match && scrollIntoViewIfNeeded) {
          el.scrollIntoView({ block: "nearest" });
        }
      });
    }

    const meta = allGuidesCache.find((x) => x.id === id);
    if (!meta) {
      renderSkillInspectorEmpty();
      return;
    }
    if ($("skillsDetailEmpty")) $("skillsDetailEmpty").hidden = true;
    if ($("skillsDetailContent")) $("skillsDetailContent").hidden = false;

    const kind = classifyGuideItem(meta);
    $("skillDetailTitle").textContent = meta.name || meta.id;
    const pill = $("skillDetailTypePill");
    if (kind === "bundle") {
      pill.textContent = "标准 Skill 包";
      pill.className = "pill pill-warn";
    } else if (kind === "learned") {
      pill.textContent = "AI 自学习";
      pill.className = "pill pill-ok";
    } else {
      pill.textContent = "手写提示词";
      pill.className = "pill pill-neutral";
    }
    $("skillDetailPath").textContent = meta.relative_path || `${meta.id}.md`;

    const descEl = $("skillDetailDesc");
    if (meta.description) {
      descEl.textContent = meta.description;
      descEl.hidden = false;
    } else {
      descEl.textContent = "";
      descEl.hidden = true;
    }

    const tagsEl = $("skillDetailTags");
    tagsEl.innerHTML = "";
    const terms = Array.isArray(meta.match) ? meta.match : [];
    const scripts = Array.isArray(meta.scripts) ? meta.scripts : [];
    const resources = Array.isArray(meta.resources) ? meta.resources : [];
    for (const sc of scripts) {
      const t = document.createElement("span");
      t.className = "skill-meta-tag skill-meta-tag-accent";
      t.textContent = `脚本: ${sc}`;
      tagsEl.appendChild(t);
    }
    for (const rs of resources) {
      const t = document.createElement("span");
      t.className = "skill-meta-tag skill-meta-tag-accent";
      t.textContent = `参考: ${rs}`;
      tagsEl.appendChild(t);
    }
    for (const kw of terms) {
      const t = document.createElement("span");
      t.className = "skill-meta-tag";
      t.textContent = kw;
      tagsEl.appendChild(t);
    }
    tagsEl.hidden = tagsEl.childElementCount === 0;

    if ($("btnDeleteLearnedSkill")) {
      $("btnDeleteLearnedSkill").hidden = !meta.learned;
    }

    const bodyEl = $("skillDetailBody");
    if (skillDetailCache.has(id)) {
      bodyEl.textContent = skillDetailCache.get(id);
      return;
    }
    bodyEl.textContent = "正在读取正文…";
    try {
      const detail = await invoke("read_ai_guide_detail", { id });
      const txt = (detail && detail.body) || "（文件正文为空）";
      skillDetailCache.set(id, txt);
      if (selectedSkillId === id) {
        bodyEl.textContent = txt;
      }
    } catch (e) {
      if (selectedSkillId === id) {
        bodyEl.textContent = `读取失败：${e}`;
      }
    }
  }

  function renderAiMcp(mcp) {
    const badge = $("aiMcpStateBadge");
    const listEl = $("aiMcpServerList");
    if (!badge || !listEl) return;
    const m = mcp || { server_count: 0, enabled_count: 0, connected_count: 0, total_tools: 0, servers: [] };
    const servers = Array.isArray(m.servers) ? m.servers : [];
    if ($("btnOpenMcpDir") && m.dir) {
      $("btnOpenMcpDir").title = `打开目录：${m.dir}`;
    }
    if (!servers.length) {
      badge.textContent = "未配置";
      badge.className = "pill pill-neutral";
      listEl.innerHTML = "";
      listEl.hidden = true;
      return;
    }
    if (m.connected_count > 0) {
      badge.textContent = `已连接 ${m.connected_count} 服务 · ${m.total_tools || 0} 工具`;
      badge.className = "pill pill-ok";
    } else if (m.enabled_count > 0) {
      const hasErr = servers.some((s) => s.enabled && s.error);
      badge.textContent = hasErr ? "连接异常" : `已配置 ${m.enabled_count} 服务（待连接）`;
      badge.className = hasErr ? "pill pill-warn" : "pill pill-neutral";
    } else {
      badge.textContent = `已禁用 (${servers.length})`;
      badge.className = "pill pill-neutral";
    }

    listEl.innerHTML = "";
    listEl.hidden = false;
    for (const srv of servers) {
      const row = document.createElement("div");
      row.className = "mcp-srv-row";

      const left = document.createElement("div");
      left.className = "mcp-srv-info";

      const title = document.createElement("div");
      title.className = "mcp-srv-title";
      const nameEl = document.createElement("span");
      nameEl.className = "mcp-srv-name";
      nameEl.textContent = srv.name || "server";
      const kindEl = document.createElement("span");
      kindEl.className = "pill pill-neutral";
      kindEl.textContent = (srv.transport || "stdio").toUpperCase();
      title.appendChild(nameEl);
      title.appendChild(kindEl);

      const sub = document.createElement("div");
      sub.className = srv.error ? "mcp-srv-sub mcp-srv-err" : "mcp-srv-sub";
      sub.textContent = srv.error
        ? srv.error
        : (Array.isArray(srv.tools) && srv.tools.length
          ? `工具：${srv.tools.slice(0, 6).join(", ")}${srv.tools.length > 6 ? " …" : ""}`
          : (srv.target || ""));
      sub.title = srv.error || srv.target || "";

      left.appendChild(title);
      left.appendChild(sub);

      const statusPill = document.createElement("span");
      if (!srv.enabled) {
        statusPill.className = "pill pill-neutral";
        statusPill.textContent = "已禁用";
      } else if (srv.connected) {
        statusPill.className = "pill pill-ok";
        statusPill.textContent = `${srv.tool_count || 0} 工具`;
      } else if (srv.error) {
        statusPill.className = "pill pill-warn";
        statusPill.textContent = "失败";
      } else {
        statusPill.className = "pill pill-neutral";
        statusPill.textContent = "待刷新";
      }

      row.appendChild(left);
      row.appendChild(statusPill);
      listEl.appendChild(row);
    }
  }

  function normalizeEffort(val) {
    const s = String(val || "").toLowerCase();
    if (s === "off" || s === "low" || s === "medium" || s === "high") return s;
    return "auto";
  }

  function effortShortLabel(val) {
    const e = normalizeEffort(val);
    if (e === "off") return "思考:关";
    if (e === "low") return "思考:低";
    if (e === "medium") return "思考:中";
    if (e === "high") return "思考:高";
    return "思考:自动";
  }

  function renderAiMemory(mem) {
    const m = mem || {};
    const memOn = m.memory_enabled !== false;
    const learnOn = m.auto_learn_enabled !== false;
    if ($("chkAiMemory")) $("chkAiMemory").checked = memOn;
    if ($("chkAiAutoLearn")) {
      $("chkAiAutoLearn").checked = learnOn;
      $("chkAiAutoLearn").disabled = !memOn;
    }
    const badge = $("aiMemStateBadge");
    if (badge) {
      if (!memOn) {
        badge.textContent = "已关闭";
        badge.className = "pill pill-neutral";
      } else if (learnOn) {
        badge.textContent = "记忆 + 自学习";
        badge.className = "pill pill-ok";
      } else {
        badge.textContent = "仅记忆";
        badge.className = "pill pill-neutral";
      }
    }
    if ($("memContactsVal")) {
      $("memContactsVal").textContent = `${m.contacts_chars || 0} / ${m.contacts_max_chars || 2500} 字`;
    }
    if ($("memUserVal")) {
      $("memUserVal").textContent = `${m.user_chars || 0} / ${m.user_max_chars || 1500} 字`;
    }
    if ($("memEnvVal")) {
      $("memEnvVal").textContent = `${m.memory_chars || 0} / ${m.memory_max_chars || 2000} 字`;
    }
    if ($("memLearnedVal")) {
      $("memLearnedVal").textContent = `${m.learned_guides_count || 0} 份`;
    }
    if ($("memEpisodesVal")) {
      $("memEpisodesVal").textContent = `${m.episodes_count || 0} 条`;
    }
    if ($("btnOpenMemoryDir") && m.dir) {
      $("btnOpenMemoryDir").title = `打开目录：${m.dir}`;
    }
  }

  function syncSysPromptBadge() {
    const cfg = (data && data.ai_config) || {};
    const cur = ($("aiSystemPrompt").value || "").trim();
    const def = (cfg.default_system_prompt || "").trim();
    const badge = $("aiSysPromptState");
    if (!cur) {
      badge.textContent = "已清空";
      badge.className = "pill pill-warn";
    } else if (def && cur === def) {
      badge.textContent = "默认";
      badge.className = "pill pill-neutral";
    } else {
      badge.textContent = "已自定义";
      badge.className = "pill pill-ok";
    }
  }

  async function saveSystemPrompt(text, okMsg) {
    try {
      const updatedCfg = await invoke("save_ai_config", {
        payload: { system_prompt: text },
      });
      if (data) data.ai_config = updatedCfg;
      $("aiSystemPrompt").value = updatedCfg.system_prompt || "";
      syncSysPromptBadge();
      $("aiSysPromptFeedback").textContent = okMsg;
      toast(okMsg);
    } catch (e) {
      $("aiSysPromptFeedback").textContent = String(e);
    }
  }

  function getSavedProfiles() {
    return (data && data.ai_config && Array.isArray(data.ai_config.profiles))
      ? data.ai_config.profiles
      : [];
  }

  function getCodexAccounts() {
    return (data && data.ai_config && Array.isArray(data.ai_config.codex_accounts))
      ? data.ai_config.codex_accounts
      : [];
  }

  function normalizeProto(proto) {
    if (proto === "anthropic") return "anthropic";
    if (proto === "openai_codex") return "openai_codex";
    return "openai_chat";
  }

  function shortHost(url) {
    const raw = (url || "").trim();
    if (!raw) return "";
    try {
      return new URL(raw).host;
    } catch (_) {
      return raw.replace(/^https?:\/\//i, "").split("/")[0];
    }
  }

  function genProfileId() {
    const hex = Array.from({ length: 8 }, () => Math.floor(Math.random() * 16).toString(16)).join("");
    return `prof_${hex}`;
  }

  function loadAiFormFromProfile(prof) {
    const p = prof || {};
    const proto = normalizeProto(p.protocol);
    $("aiProfileName").value = p.name || "";
    $("aiProto").value = proto;
    $("aiBaseUrl").value = p.base_url || (proto === "openai_chat" ? "https://api.openai.com/v1" : "");
    $("aiModel").value = p.model || "";
    $("aiKey").value = p.api_key_masked || "";
    $("aiKey").placeholder = p.has_key
      ? "留空保留已存密钥；输入新密钥可覆盖"
      : "可选，本地模型留空";
    if ($("aiReasoningEffort")) {
      $("aiReasoningEffort").value = normalizeEffort(p.reasoning_effort);
    }
    $("aiModelSelect").hidden = true;
    renderCodexAccounts(getCodexAccounts(), p.codex_account || "");
    syncAiProtoVisibility();
    syncAiEditorButtons();
  }

  function syncAiEditorButtons() {
    const activeId = (data && data.ai_config && data.ai_config.active_profile_id) || "";
    const isDraft = !!(aiDraftProfile && editingProfileId === aiDraftProfile.id);
    const isActive = !isDraft && editingProfileId === activeId;
    $("aiEditorTitle").textContent = isDraft ? "新建配置" : (isActive ? "编辑配置（当前启用）" : "编辑配置");
    $("btnSaveAi").className = isActive ? "btn-primary" : "btn-outline";
    $("btnSaveAndEnableAi").hidden = isActive;
  }

  function clearPendingDelete() {
    pendingDeleteId = null;
    clearTimeout(pendingDeleteTimer);
    pendingDeleteTimer = null;
  }

  function renderAiProfiles() {
    const listEl = $("aiProfileList");
    const saved = getSavedProfiles();
    const activeId = (data && data.ai_config && data.ai_config.active_profile_id) || "";
    const all = aiDraftProfile ? [...saved, aiDraftProfile] : saved;
    $("aiProfileCount").textContent = `${saved.length} 个`;
    listEl.innerHTML = "";

    all.forEach((p) => {
      const isDraft = !!(aiDraftProfile && p.id === aiDraftProfile.id);
      const isActive = !isDraft && p.id === activeId;
      const isSelected = p.id === editingProfileId;

      const row = document.createElement("div");
      row.className = "profile-row";
      if (isSelected) row.classList.add("is-selected");
      if (isActive) row.classList.add("is-active");
      row.onclick = () => {
        if (editingProfileId === p.id) return;
        clearPendingDelete();
        editingProfileId = p.id;
        loadAiFormFromProfile(p);
        $("aiFeedback").textContent = "";
        renderAiProfiles();
      };

      const info = document.createElement("div");
      info.className = "profile-info";

      const titleRow = document.createElement("div");
      titleRow.className = "profile-title-row";

      const name = document.createElement("span");
      name.className = "profile-name";
      name.textContent = (p.name || "").trim() || (isDraft ? "未命名新配置" : (p.model || protoDisplayName(normalizeProto(p.protocol))));
      titleRow.appendChild(name);

      if (isActive) {
        const badge = document.createElement("span");
        badge.className = "pill pill-ok";
        badge.textContent = "当前启用";
        titleRow.appendChild(badge);
      } else if (isDraft) {
        const badge = document.createElement("span");
        badge.className = "pill pill-warn";
        badge.textContent = "未保存";
        titleRow.appendChild(badge);
      }

      const meta = document.createElement("div");
      meta.className = "profile-meta";
      const proto = normalizeProto(p.protocol);
      const parts = [protoDisplayName(proto)];
      parts.push(p.model || "未设模型");
      parts.push(effortShortLabel(p.reasoning_effort));
      if (proto !== "openai_codex") {
        const host = shortHost(p.base_url);
        if (host) parts.push(host);
      } else if (p.codex_account) {
        parts.push("OAuth");
      }
      meta.textContent = parts.join(" · ");

      info.appendChild(titleRow);
      info.appendChild(meta);
      row.appendChild(info);

      const actions = document.createElement("div");
      actions.className = "profile-actions";

      if (!isDraft && !isActive) {
        const actBtn = document.createElement("button");
        actBtn.type = "button";
        actBtn.className = "btn-outline btn-xs";
        actBtn.textContent = "启用";
        actBtn.onclick = async (e) => {
          e.stopPropagation();
          await activateAiProfile(p.id, p.name || p.model || "该配置");
        };
        actions.appendChild(actBtn);
      }

      if (isDraft) {
        const cancelBtn = document.createElement("button");
        cancelBtn.type = "button";
        cancelBtn.className = "btn-outline btn-xs";
        cancelBtn.textContent = "取消";
        cancelBtn.onclick = (e) => {
          e.stopPropagation();
          aiDraftProfile = null;
          const fallback = saved.find((x) => x.id === activeId) || saved[0] || null;
          editingProfileId = fallback ? fallback.id : null;
          if (fallback) loadAiFormFromProfile(fallback);
          $("aiFeedback").textContent = "";
          renderAiProfiles();
        };
        actions.appendChild(cancelBtn);
      } else if (saved.length > 1) {
        const delBtn = document.createElement("button");
        delBtn.type = "button";
        const confirming = pendingDeleteId === p.id;
        delBtn.className = confirming ? "btn-danger-xs" : "btn-outline btn-xs btn-danger-hover";
        delBtn.textContent = confirming ? "确认删除" : "删除";
        delBtn.onclick = async (e) => {
          e.stopPropagation();
          if (pendingDeleteId !== p.id) {
            clearPendingDelete();
            pendingDeleteId = p.id;
            pendingDeleteTimer = setTimeout(() => {
              clearPendingDelete();
              renderAiProfiles();
            }, 3000);
            renderAiProfiles();
            return;
          }
          clearPendingDelete();
          await deleteAiProfile(p.id);
        };
        actions.appendChild(delBtn);
      }

      row.appendChild(actions);
      listEl.appendChild(row);
    });

    syncAiEditorButtons();
  }

  function toPayloadProfile(p) {
    return {
      id: p.id,
      name: p.name || "",
      protocol: normalizeProto(p.protocol),
      base_url: p.base_url || "",
      model: p.model || "",
      api_key: p.api_key_masked || "",
      codex_account: p.codex_account || "",
      coord_mode: p.coord_mode || "auto",
      reasoning_effort: normalizeEffort(p.reasoning_effort),
    };
  }

  async function activateAiProfile(profileId, label) {
    try {
      await invoke("save_ai_config", {
        payload: { active_profile_id: profileId },
      });
      data = await invoke("get_dashboard");
      render();
      $("aiFeedback").textContent = `已启用配置：${label}`;
      toast(`已启用：${label}`);
    } catch (e) {
      $("aiFeedback").textContent = String(e);
    }
  }

  async function deleteAiProfile(profileId) {
    const saved = getSavedProfiles();
    if (saved.length <= 1) {
      toast("至少保留一个配置");
      return;
    }
    const remaining = saved.filter((p) => p.id !== profileId);
    const activeId = (data && data.ai_config && data.ai_config.active_profile_id) || "";
    const nextActiveId = activeId === profileId ? remaining[0].id : activeId;
    try {
      await invoke("save_ai_config", {
        payload: {
          active_profile_id: nextActiveId,
          profiles: remaining.map(toPayloadProfile),
        },
      });
      data = await invoke("get_dashboard");
      if (editingProfileId === profileId) {
        const nextEdit = getSavedProfiles().find((p) => p.id === nextActiveId) || getSavedProfiles()[0];
        editingProfileId = nextEdit ? nextEdit.id : null;
        if (nextEdit) loadAiFormFromProfile(nextEdit);
      }
      render();
      $("aiFeedback").textContent = "已删除配置";
      toast("已删除配置");
    } catch (e) {
      $("aiFeedback").textContent = String(e);
    }
  }

  async function saveCurrentAiProfile(activate) {
    const proto = normalizeProto($("aiProto").value);
    const modelName = $("aiModel").value.trim();
    const baseUrl = $("aiBaseUrl").value.trim();
    const nameInput = $("aiProfileName").value.trim();
    const finalName = nameInput || modelName || protoDisplayName(proto);
    const saved = getSavedProfiles();
    const pid = editingProfileId || genProfileId();
    const edited = {
      id: pid,
      name: finalName,
      protocol: proto,
      base_url: baseUrl,
      model: modelName,
      api_key: $("aiKey").value.trim(),
      codex_account: $("aiCodexAccount").value || "",
      coord_mode: (saved.find((p) => p.id === pid) || {}).coord_mode || "auto",
      reasoning_effort: $("aiReasoningEffort") ? normalizeEffort($("aiReasoningEffort").value) : "auto",
    };

    const list = saved.map(toPayloadProfile);
    const idx = list.findIndex((p) => p.id === pid);
    if (idx >= 0) {
      list[idx] = edited;
    } else {
      list.push(edited);
    }
    const prevActive = (data && data.ai_config && data.ai_config.active_profile_id) || "";
    const nextActive = activate || !prevActive ? pid : prevActive;

    try {
      await invoke("save_ai_config", {
        payload: {
          active_profile_id: nextActive,
          profiles: list,
        },
      });
      aiDraftProfile = null;
      editingProfileId = pid;
      data = await invoke("get_dashboard");
      const updated = getSavedProfiles().find((p) => p.id === pid) || getSavedProfiles()[0];
      if (updated) loadAiFormFromProfile(updated);
      render();
      const msg = activate ? `已保存并启用：${finalName}` : `已保存配置：${finalName}`;
      $("aiFeedback").textContent = msg;
      toast(msg);
    } catch (e) {
      $("aiFeedback").textContent = String(e);
    }
  }

  function protoDisplayName(proto) {
    if (proto === "anthropic") return "Anthropic";
    if (proto === "openai_codex") return "OpenAI Codex";
    return "OpenAI Compatible";
  }

  function syncAiProtoVisibility() {
    const proto = $("aiProto").value;
    const isCodex = proto === "openai_codex";
    $("aiTabProtoPill").textContent = protoDisplayName(proto);
    $("aiApiKeyFields").hidden = isCodex;
    $("aiCodexBox").hidden = !isCodex;
  }

  function renderCodexAccounts(accounts, selectedId) {
    const sel = $("aiCodexAccount");
    sel.innerHTML = "";
    if (!accounts || !accounts.length) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "尚未登录，请点击右侧「登录」";
      sel.appendChild(opt);
      $("btnCodexLogout").disabled = true;
      return;
    }
    accounts.forEach((a) => {
      const opt = document.createElement("option");
      opt.value = a.id;
      opt.textContent = `${a.label}${a.plan ? ` (${a.plan})` : ""}`;
      sel.appendChild(opt);
    });
    if (selectedId && accounts.some((a) => a.id === selectedId)) {
      sel.value = selectedId;
    } else {
      sel.value = accounts[0].id;
    }
    $("btnCodexLogout").disabled = false;
  }

  function populateModelDropdown(list) {
    const sel = $("aiModelSelect");
    const cur = $("aiModel").value.trim();
    sel.innerHTML = "";
    if (!list || !list.length) {
      sel.hidden = true;
      return;
    }
    const placeholder = document.createElement("option");
    placeholder.value = "";
    placeholder.textContent = `— 请选择模型（共 ${list.length} 个）—`;
    sel.appendChild(placeholder);
    list.forEach((id) => {
      const opt = document.createElement("option");
      opt.value = id;
      opt.textContent = id;
      sel.appendChild(opt);
    });
    if (cur && list.includes(cur)) {
      sel.value = cur;
    } else {
      sel.value = list[0];
      $("aiModel").value = list[0];
    }
    sel.hidden = false;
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
  $("btnSaveSettings").onclick = () => {
    const prevPort = data && data.settings ? Number(data.settings.server_port || data.port) : Number(data && data.port);
    const nextPort = Number($("inputPort").value) || 8787;
    const msg = prevPort && nextPort !== prevPort ? "设置已保存，端口重启后生效" : "设置已保存";
    savePartialSettings(
      {
        save_dir: $("inputSaveDir").value.trim(),
        server_port: nextPort,
      },
      msg
    );
  };

  // Web access password configuration (local SQLite salted hash only)
  $("btnSaveWebPassword").onclick = async () => {
    const pw = $("inputWebPassword").value || "";
    if (pw.length < 4) {
      $("webPwFeedback").textContent = "请输入至少 4 位访问密码";
      $("inputWebPassword").focus();
      return;
    }
    try {
      await invoke("set_web_password", { password: pw });
      if (data) data.web_password_enabled = true;
      $("inputWebPassword").value = "";
      $("webPwFeedback").textContent = "网页访问密码已生效，旧登录会话已自动失效";
      render();
      toast("已开启网页密码保护");
    } catch (e) {
      $("webPwFeedback").textContent = String(e);
    }
  };
  $("inputWebPassword").onkeydown = (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      $("btnSaveWebPassword").click();
    }
  };
  $("btnRevokeWebSessions").onclick = async () => {
    try {
      await invoke("revoke_web_sessions");
      $("webPwFeedback").textContent = "已踢出所有已登录浏览器，下次访问需重新输入密码";
      toast("已踢出所有已登录设备");
    } catch (e) {
      $("webPwFeedback").textContent = String(e);
    }
  };
  $("btnClearWebPassword").onclick = async () => {
    try {
      await invoke("clear_web_password");
      if (data) data.web_password_enabled = false;
      $("inputWebPassword").value = "";
      $("webPwFeedback").textContent = "已关闭网页访问密码保护";
      render();
      toast("已关闭网页密码保护");
    } catch (e) {
      $("webPwFeedback").textContent = String(e);
    }
  };

  // AI form
  $("btnNewAiProfile").onclick = () => {
    clearPendingDelete();
    const id = genProfileId();
    aiDraftProfile = {
      id,
      name: "",
      protocol: "openai_chat",
      base_url: "https://api.openai.com/v1",
      model: "",
      api_key_masked: "",
      has_key: false,
      codex_account: "",
      coord_mode: "auto",
      reasoning_effort: "auto",
    };
    editingProfileId = id;
    loadAiFormFromProfile(aiDraftProfile);
    $("aiFeedback").textContent = "填写新配置后点击「保存配置」或「保存并启用」";
    renderAiProfiles();
    $("aiProfileName").focus();
  };
  $("aiProto").onchange = () => {
    syncAiProtoVisibility();
    $("aiModelSelect").hidden = true;
    $("aiFeedback").textContent = "";
  };
  $("aiModelSelect").onchange = () => {
    const val = $("aiModelSelect").value;
    if (val) {
      $("aiModel").value = val;
      $("aiFeedback").textContent = `已选择模型：${val}`;
    }
  };
  $("btnCodexLogin").onclick = async () => {
    $("btnCodexLogin").disabled = true;
    $("btnCodexCancel").hidden = false;
    $("aiCodexHint").textContent = "已打开浏览器，请在页面中完成 OpenAI / ChatGPT 授权…";
    $("aiFeedback").textContent = "等待浏览器完成 Codex 登录…";
    try {
      const res = await invoke("codex_auth_login");
      const accounts = res.accounts || [];
      const newId = (res.account && res.account.id) || "";
      if (data && data.ai_config) data.ai_config.codex_accounts = accounts;
      renderCodexAccounts(accounts, newId);
      $("aiCodexHint").textContent = `已登录：${(res.account && res.account.label) || "Codex 账号"}`;
      $("aiFeedback").textContent = "Codex 登录成功，正在拉取可用模型…";
      try {
        const models = await invoke("fetch_ai_models", {
          payload: { protocol: "openai_codex", codex_account: newId },
        });
        if (models && models.length) {
          populateModelDropdown(models);
          $("aiFeedback").textContent = `Codex 登录成功，已拉取 ${models.length} 个模型`;
        }
      } catch (me) {
        $("aiFeedback").textContent = `登录成功，但拉取模型失败：${me}`;
      }
      toast("Codex 登录成功");
    } catch (e) {
      $("aiCodexHint").textContent = String(e);
      $("aiFeedback").textContent = String(e);
    } finally {
      $("btnCodexLogin").disabled = false;
      $("btnCodexCancel").hidden = true;
    }
  };
  $("btnCodexCancel").onclick = async () => {
    await invoke("codex_auth_cancel").catch(() => {});
    $("aiCodexHint").textContent = "正在取消登录…";
  };
  $("btnCodexLogout").onclick = async () => {
    const id = $("aiCodexAccount").value;
    if (!id) return;
    try {
      const res = await invoke("codex_auth_logout", { id });
      const accounts = res.accounts || [];
      if (data && data.ai_config) data.ai_config.codex_accounts = accounts;
      renderCodexAccounts(accounts, "");
      $("aiModelSelect").hidden = true;
      $("aiCodexHint").textContent = "已退出该 Codex 账号。";
      $("aiFeedback").textContent = "已退出 Codex 账号";
    } catch (e) {
      $("aiFeedback").textContent = String(e);
    }
  };
  $("btnFetchModels").onclick = async () => {
    $("aiFeedback").textContent = "正在拉取模型列表…";
    try {
      const proto = $("aiProto").value;
      const list = await invoke("fetch_ai_models", {
        payload: {
          id: editingProfileId || "",
          protocol: proto,
          base_url: $("aiBaseUrl").value.trim(),
          api_key: $("aiKey").value.trim(),
          codex_account: $("aiCodexAccount").value || "",
        },
      });
      if (list && list.length) {
        populateModelDropdown(list);
        $("aiFeedback").textContent = `已拉取 ${list.length} 个模型，请在下方下拉框选择（当前：${$("aiModel").value}）`;
      } else {
        $("aiModelSelect").hidden = true;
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
          id: editingProfileId || "",
          protocol: $("aiProto").value,
          base_url: $("aiBaseUrl").value.trim(),
          model: $("aiModel").value.trim(),
          api_key: $("aiKey").value.trim(),
          codex_account: $("aiCodexAccount").value || "",
        },
      });
      $("aiFeedback").textContent = `连接成功（${res.latency_ms} ms）`;
    } catch (e) {
      $("aiFeedback").textContent = String(e);
    }
  };
  $("btnSaveAi").onclick = () => saveCurrentAiProfile(false);
  $("btnSaveAndEnableAi").onclick = () => saveCurrentAiProfile(true);
  $("aiSystemPrompt").oninput = () => {
    syncSysPromptBadge();
    $("aiSysPromptFeedback").textContent = "";
  };
  $("btnResetSysPrompt").onclick = () => {
    const def = (data && data.ai_config && data.ai_config.default_system_prompt) || "";
    saveSystemPrompt(def, "已恢复默认系统提示词");
  };
  $("btnSaveSysPrompt").onclick = () => {
    saveSystemPrompt($("aiSystemPrompt").value || "", "系统提示词已保存");
  };

  let pendingClearMemConfirm = false;
  let pendingClearMemTimer = null;
  if ($("chkAiMemory")) {
    $("chkAiMemory").onchange = async () => {
      try {
        const updated = await invoke("save_ai_config", {
          payload: { memory_enabled: $("chkAiMemory").checked },
        });
        if (data) data.ai_config = updated;
        renderAiMemory(updated.memory);
        toast($("chkAiMemory").checked ? "已开启跨任务记忆" : "已关闭跨任务记忆");
      } catch (e) {
        toast(String(e));
      }
    };
  }
  if ($("chkAiAutoLearn")) {
    $("chkAiAutoLearn").onchange = async () => {
      try {
        const updated = await invoke("save_ai_config", {
          payload: { auto_learn_enabled: $("chkAiAutoLearn").checked },
        });
        if (data) data.ai_config = updated;
        renderAiMemory(updated.memory);
        toast($("chkAiAutoLearn").checked ? "已开启任务后自学习" : "已关闭任务后自学习");
      } catch (e) {
        toast(String(e));
      }
    };
  }
  if ($("btnOpenMemoryDir")) {
    $("btnOpenMemoryDir").onclick = async () => {
      try {
        await invoke("open_ai_memory_dir");
      } catch (e) {
        toast(String(e));
      }
    };
  }
  if ($("btnClearLearnedMemory")) {
    $("btnClearLearnedMemory").onclick = async () => {
      if (!pendingClearMemConfirm) {
        pendingClearMemConfirm = true;
        $("btnClearLearnedMemory").textContent = "再次点击确认清空";
        $("aiMemFeedback").textContent = "将清空 CONTACTS.md / USER.md / MEMORY.md、自学习技能与历史情景库（保留手写提示词）";
        clearTimeout(pendingClearMemTimer);
        pendingClearMemTimer = setTimeout(() => {
          pendingClearMemConfirm = false;
          $("btnClearLearnedMemory").textContent = "清空自学习数据";
          $("aiMemFeedback").textContent = "";
        }, 4000);
        return;
      }
      pendingClearMemConfirm = false;
      clearTimeout(pendingClearMemTimer);
      $("btnClearLearnedMemory").textContent = "清空自学习数据";
      try {
        const res = await invoke("clear_ai_learned_memory");
        const guides = await invoke("refresh_ai_guides").catch(() => null);
        if (data && data.ai_config) {
          if (res && res.summary) data.ai_config.memory = res.summary;
          if (guides) data.ai_config.guides = guides;
        }
        renderAiMemory(res && res.summary);
        if (guides) renderAiGuides(guides);
        $("aiMemFeedback").textContent = "已清空全部自学习记忆与技能数据";
        toast("已清空自学习数据");
      } catch (e) {
        $("aiMemFeedback").textContent = String(e);
      }
    };
  }
  const GUIDE_SAMPLE_TEMPLATE = [
    "---",
    "name: 软件或页面名称",
    "match: 中文名, 英文名, 进程名.exe",
    "description: 一句话说明这份提示词适用的操作场景",
    "---",
    "",
    "1. 打开/唤醒方式（例如优先查看任务栏或托盘图标）。",
    "2. 常用快捷键或关键操作顺序。",
    "3. 容易踩坑的弹窗、加载等待或提交前核对事项。",
  ].join("\n");

  function setGuidesMenuOpen(open) {
    const dd = $("aiGuidesDropdown");
    const btn = $("btnGuidesMenuToggle");
    if (!dd || !btn) return;
    dd.hidden = !open;
    btn.setAttribute("aria-expanded", String(open));
  }

  async function openGuidesExplorer() {
    setGuidesMenuOpen(false);
    try {
      await invoke("open_ai_guides_dir");
    } catch (e) {
      toast(String(e));
    }
  }

  async function openSkillsExplorer() {
    setGuidesMenuOpen(false);
    try {
      await invoke("open_ai_skills_dir");
    } catch (e) {
      toast(String(e));
    }
  }

  let guidesSyncInFlight = false;
  let lastGuidesSyncAt = 0;

  async function syncGuidesSilently() {
    if (guidesSyncInFlight) return;
    const now = Date.now();
    if (now - lastGuidesSyncAt < 400) return;
    guidesSyncInFlight = true;
    lastGuidesSyncAt = now;
    try {
      const [guides, mem] = await Promise.all([
        invoke("refresh_ai_guides"),
        invoke("refresh_ai_memory").catch(() => null),
      ]);
      if (data && data.ai_config) {
        data.ai_config.guides = guides;
        if (mem) data.ai_config.memory = mem;
      }
      skillDetailCache.clear();
      renderAiGuides(guides);
      if (mem) renderAiMemory(mem);
    } catch (_) {
      // Ignore silent background sync errors
    } finally {
      guidesSyncInFlight = false;
    }
  }

  async function refreshGuidesList() {
    setGuidesMenuOpen(false);
    try {
      const guides = await invoke("refresh_ai_guides");
      if (data && data.ai_config) data.ai_config.guides = guides;
      skillDetailCache.clear();
      renderAiGuides(guides);
      toast(`已刷新（${guides.count || 0} 份）`);
    } catch (e) {
      toast(String(e));
    }
  }

  if ($("btnBrowseSkills")) {
    $("btnBrowseSkills").onclick = () => openSkillsModal({ filter: "all", opener: $("btnBrowseSkills") });
  }
  document.querySelectorAll("#skillsCatStrip .skills-cat-tile").forEach((tile) => {
    tile.onclick = () => openSkillsModal({ filter: tile.dataset.filter || "all", opener: tile });
  });
  if ($("btnCloseSkillsModal")) {
    $("btnCloseSkillsModal").onclick = closeSkillsModal;
  }
  if ($("skillsModal")) {
    $("skillsModal").onclick = (e) => {
      if (e.target === $("skillsModal")) closeSkillsModal();
    };
  }
  if ($("btnModalRefreshSkills")) {
    $("btnModalRefreshSkills").onclick = refreshGuidesList;
  }
  if ($("skillsSearchInput")) {
    $("skillsSearchInput").oninput = () => {
      skillsModalQuery = $("skillsSearchInput").value || "";
      if ($("btnClearSkillsSearch")) $("btnClearSkillsSearch").hidden = !skillsModalQuery;
      refreshSkillsModalView(true);
    };
    $("skillsSearchInput").onkeydown = (e) => {
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        if (!skillsFilteredList.length) return;
        e.preventDefault();
        const idx = skillsFilteredList.findIndex((x) => x.id === selectedSkillId);
        const delta = e.key === "ArrowDown" ? 1 : -1;
        const nextIdx = Math.max(0, Math.min(skillsFilteredList.length - 1, (idx < 0 ? 0 : idx) + delta));
        selectSkillInModal(skillsFilteredList[nextIdx].id, true);
      }
    };
  }
  if ($("btnClearSkillsSearch")) {
    $("btnClearSkillsSearch").onclick = () => {
      skillsModalQuery = "";
      if ($("skillsSearchInput")) {
        $("skillsSearchInput").value = "";
        $("skillsSearchInput").focus();
      }
      $("btnClearSkillsSearch").hidden = true;
      refreshSkillsModalView(true);
    };
  }
  document.querySelectorAll("#skillsFilterTabs .skills-filter-tab").forEach((tab) => {
    tab.onclick = () => {
      skillsModalFilter = tab.dataset.cat || "all";
      refreshSkillsModalView(true);
    };
  });
  if ($("skillsMasterList")) {
    $("skillsMasterList").onscroll = () => {
      const el = $("skillsMasterList");
      if (el.scrollHeight - el.scrollTop - el.clientHeight < 100) {
        appendSkillsListChunk();
      }
    };
  }
  if ($("btnCopySkillBody")) {
    $("btnCopySkillBody").onclick = async () => {
      const txt = ($("skillDetailBody") && $("skillDetailBody").textContent) || "";
      if (!txt.trim()) return;
      await copyValue(txt, "技能正文");
    };
  }
  if ($("btnOpenSkillFolder")) {
    $("btnOpenSkillFolder").onclick = () => {
      const meta = allGuidesCache.find((x) => x.id === selectedSkillId);
      const inSkills = meta && String(meta.relative_path || "").startsWith("ai-skills/");
      if (inSkills) openSkillsExplorer();
      else openGuidesExplorer();
    };
  }
  if ($("btnDeleteLearnedSkill")) {
    $("btnDeleteLearnedSkill").onclick = async () => {
      if (!selectedSkillId) return;
      if (pendingDeleteLearnedId !== selectedSkillId) {
        clearPendingLearnedDelete();
        pendingDeleteLearnedId = selectedSkillId;
        $("btnDeleteLearnedSkill").textContent = "确认删除";
        $("btnDeleteLearnedSkill").className = "btn-danger-xs";
        pendingDeleteLearnedTimer = setTimeout(clearPendingLearnedDelete, 3200);
        return;
      }
      const targetId = selectedSkillId;
      clearPendingLearnedDelete();
      try {
        const res = await invoke("delete_ai_learned_guide", { id: targetId });
        skillDetailCache.delete(targetId);
        if (data && data.ai_config) {
          if (res && res.guides) data.ai_config.guides = res.guides;
          if (res && res.memory) data.ai_config.memory = res.memory;
        }
        if (res && res.guides) renderAiGuides(res.guides);
        if (res && res.memory) renderAiMemory(res.memory);
        toast("已删除该自学习条目");
      } catch (e) {
        toast(String(e));
      }
    };
  }

  $("btnOpenGuidesDir").onclick = openGuidesExplorer;
  $("btnGuidesMenuToggle").onclick = (e) => {
    e.stopPropagation();
    setGuidesMenuOpen($("aiGuidesDropdown").hidden);
  };
  if ($("menuOpenSkillsExplorer")) {
    $("menuOpenSkillsExplorer").onclick = openSkillsExplorer;
  }
  $("menuOpenGuidesExplorer").onclick = openGuidesExplorer;

  // MCP controls
  if ($("btnToggleMcpEditor")) {
    $("btnToggleMcpEditor").onclick = async () => {
      const wrap = $("aiMcpEditorWrap");
      if (!wrap) return;
      if (wrap.hidden) {
        try {
          const raw = await invoke("get_mcp_config_raw");
          $("aiMcpJsonInput").value = raw || '{\n  "mcpServers": {}\n}\n';
          wrap.hidden = false;
          $("aiMcpJsonInput").focus();
        } catch (e) {
          $("aiMcpFeedback").textContent = String(e);
        }
      } else {
        wrap.hidden = true;
      }
    };
  }
  if ($("btnCancelMcpEditor")) {
    $("btnCancelMcpEditor").onclick = () => {
      if ($("aiMcpEditorWrap")) $("aiMcpEditorWrap").hidden = true;
    };
  }
  if ($("btnSaveMcpJson")) {
    $("btnSaveMcpJson").onclick = async () => {
      const raw = $("aiMcpJsonInput").value || "";
      $("aiMcpFeedback").textContent = "正在校验配置并连接 MCP 服务…";
      $("btnSaveMcpJson").disabled = true;
      try {
        const mcp = await invoke("save_mcp_config_raw", { rawJson: raw });
        if (data && data.ai_config) data.ai_config.mcp = mcp;
        renderAiMcp(mcp);
        $("aiMcpEditorWrap").hidden = true;
        $("aiMcpFeedback").textContent = `已更新（连接 ${mcp.connected_count || 0} 个服务，发现 ${mcp.total_tools || 0} 个工具）`;
        toast("MCP 配置已生效");
      } catch (e) {
        $("aiMcpFeedback").textContent = String(e);
      } finally {
        $("btnSaveMcpJson").disabled = false;
      }
    };
  }
  if ($("btnReloadMcp")) {
    $("btnReloadMcp").onclick = async () => {
      $("aiMcpFeedback").textContent = "正在测试连接并刷新 MCP 工具列表…";
      $("btnReloadMcp").disabled = true;
      try {
        const mcp = await invoke("reload_ai_mcp");
        if (data && data.ai_config) data.ai_config.mcp = mcp;
        renderAiMcp(mcp);
        $("aiMcpFeedback").textContent = `刷新完成：已连接 ${mcp.connected_count || 0}/${mcp.enabled_count || 0} 个启用服务，共 ${mcp.total_tools || 0} 个工具`;
        toast(`已刷新 MCP（${mcp.total_tools || 0} 个工具）`);
      } catch (e) {
        $("aiMcpFeedback").textContent = String(e);
      } finally {
        $("btnReloadMcp").disabled = false;
      }
    };
  }
  if ($("btnOpenMcpDir")) {
    $("btnOpenMcpDir").onclick = async () => {
      try {
        await invoke("open_ai_mcp_dir");
      } catch (e) {
        toast(String(e));
      }
    };
  }
  $("menuRefreshGuides").onclick = refreshGuidesList;
  $("menuCopyGuideTemplate").onclick = async () => {
    setGuidesMenuOpen(false);
    try {
      await invoke("copy_text", { text: GUIDE_SAMPLE_TEMPLATE });
      toast("已复制新建模板");
    } catch (e) {
      toast(String(e));
    }
  };
  document.addEventListener("click", (e) => {
    const wrap = $("aiGuidesMenuWrap");
    if (wrap && !wrap.contains(e.target)) {
      setGuidesMenuOpen(false);
    }
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      if ($("skillsModal") && !$("skillsModal").hidden) {
        e.preventDefault();
        closeSkillsModal();
        return;
      }
      setGuidesMenuOpen(false);
    }
  });
  window.addEventListener("focus", syncGuidesSilently);
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) syncGuidesSilently();
  });

  // OCR Preview Modal
  function updateOcrMeta() {
    const len = ($("ocrTextArea").value || "").length;
    $("ocrMeta").textContent = `${len} 字符`;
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
