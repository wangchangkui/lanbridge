(function () {
  "use strict";

  const state = {
    open: false,
    loaded: false,
    items: [],
    editing: null,
    deleting: null,
    busy: false,
    countdownTimer: null,
    runsCache: new Map(), // scheduleId -> runs[]
  };

  const dom = {};
  const qs = (id) => document.getElementById(id);

  function toast(msg) {
    if (window.LanBridgeToast) window.LanBridgeToast(msg);
  }

  function authHeaders(extra) {
    const h = Object.assign({}, extra || {});
    const tok =
      window.LanBridgeRemote && typeof window.LanBridgeRemote.getToken === "function"
        ? window.LanBridgeRemote.getToken()
        : "";
    if (tok) h["Authorization"] = "Bearer " + tok;
    return h;
  }

  async function apiJson(url, options) {
    const opts = Object.assign({}, options || {});
    opts.headers = authHeaders(opts.headers);
    const res = await fetch(url, opts);
    const data = await res.json().catch(() => ({}));
    if (!res.ok || data.ok === false) {
      throw new Error(data.error || `请求失败 (${res.status})`);
    }
    return data;
  }

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = text;
    return node;
  }

  function formatClock(epochSec) {
    if (!epochSec) return "";
    const d = new Date(epochSec * 1000);
    const now = new Date();
    const pad = (n) => String(n).padStart(2, "0");
    const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
    const sameDay =
      d.getFullYear() === now.getFullYear() &&
      d.getMonth() === now.getMonth() &&
      d.getDate() === now.getDate();
    if (sameDay) return hm;
    const tmr = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
    const isTomorrow =
      d.getFullYear() === tmr.getFullYear() &&
      d.getMonth() === tmr.getMonth() &&
      d.getDate() === tmr.getDate();
    if (isTomorrow) return `明天 ${hm}`;
    return `${d.getMonth() + 1}/${d.getDate()} ${hm}`;
  }

  function formatRelative(epochSec) {
    if (!epochSec) return "";
    const diffSec = Math.round(epochSec - Date.now() / 1000);
    if (diffSec <= 0) return "即将执行";
    if (diffSec < 60) return `${diffSec} 秒后`;
    const mins = Math.floor(diffSec / 60);
    if (mins < 60) return `${mins} 分钟后`;
    const hrs = Math.floor(mins / 60);
    const remM = mins % 60;
    if (hrs < 24) return remM ? `${hrs} 小时 ${remM} 分后` : `${hrs} 小时后`;
    const days = Math.floor(hrs / 24);
    const remH = hrs % 24;
    return remH ? `${days} 天 ${remH} 小时后` : `${days} 天后`;
  }

  function statusLabel(item) {
    if (item.is_running) return "执行中";
    if (item.is_queued) return "排队中";
    if (!item.enabled) return "已暂停";
    return "等待执行";
  }

  function lastStatusText(status) {
    if (status === "completed") return "成功";
    if (status === "error") return "失败";
    if (status === "stopped") return "已停止";
    if (status === "running") return "执行中";
    return "";
  }

  function updateBadge() {
    if (!dom.countBadge) return;
    const activeCount = state.items.filter((x) => x.enabled).length;
    dom.countBadge.hidden = state.items.length === 0;
    dom.countBadge.textContent = String(state.items.length);
    if (dom.meta) {
      dom.meta.textContent = state.items.length
        ? `共 ${state.items.length} 个 · ${activeCount} 个启用`
        : "用一句话创建 AI 定时任务";
    }
  }

  function updateCountdowns() {
    if (!state.open || !dom.list) return;
    for (const node of dom.list.querySelectorAll("[data-next-ts]")) {
      const ts = Number(node.dataset.nextTs);
      if (!ts) continue;
      node.textContent = `下次 ${formatClock(ts)}（${formatRelative(ts)}）`;
    }
  }

  function renderList() {
    if (!dom.list) return;
    updateBadge();
    dom.list.replaceChildren();
    if (dom.empty) dom.empty.hidden = state.items.length > 0;
    dom.list.hidden = state.items.length === 0;

    for (const item of state.items) {
      const card = el("article", "ai-sched-card");
      if (!item.enabled) card.classList.add("is-paused");
      if (item.is_running) card.classList.add("is-running");
      if (item.last_status === "error" && !item.is_running) card.classList.add("is-error");

      // Header row: status dot + AI title + switch
      const head = el("div", "ai-sched-card-head");
      const titleWrap = el("div", "ai-sched-title-wrap");
      const dot = el("span", "ai-sched-dot");
      dot.setAttribute("aria-hidden", "true");
      const title = el("strong", "ai-sched-title", item.title);
      titleWrap.append(dot, title);

      const toggleBtn = el("button", "ai-sched-switch");
      toggleBtn.type = "button";
      toggleBtn.setAttribute("role", "switch");
      toggleBtn.setAttribute("aria-checked", String(Boolean(item.enabled)));
      toggleBtn.setAttribute("aria-label", item.enabled ? `暂停 ${item.title}` : `启用 ${item.title}`);
      toggleBtn.append(el("span", "ai-sched-switch-thumb"));
      toggleBtn.onclick = () => toggleTask(item);
      head.append(titleWrap, toggleBtn);

      // Cron & next run line
      const scheduleRow = el("div", "ai-sched-meta-row");
      const chip = el("span", "ai-sched-chip", item.schedule_text || item.cron_expr);
      const cron = el("code", "ai-sched-cron", item.cron_expr);
      cron.title = "标准 5 段 Cron 表达式";
      scheduleRow.append(chip, cron);

      if (item.is_running || item.is_queued) {
        scheduleRow.append(el("span", "ai-sched-state-tag is-live", statusLabel(item)));
      } else if (item.enabled && item.next_run_at) {
        const nextEl = el("span", "ai-sched-next", `下次 ${formatClock(item.next_run_at)}（${formatRelative(item.next_run_at)}）`);
        nextEl.dataset.nextTs = String(item.next_run_at);
        scheduleRow.append(nextEl);
      } else {
        scheduleRow.append(el("span", "ai-sched-state-tag", "已暂停"));
      }

      // Instruction body
      const desc = el("p", "ai-sched-desc", item.instruction);

      // Last execution note (compact)
      let summaryNode = null;
      const lastLabel = lastStatusText(item.last_status);
      if (lastLabel && (item.last_summary || item.last_error || item.last_run_at)) {
        const noteCls =
          item.last_status === "error"
            ? "ai-sched-last is-error"
            : item.last_status === "completed"
            ? "ai-sched-last is-ok"
            : "ai-sched-last";
        summaryNode = el("div", noteCls);
        const prefix = `上次${lastLabel}${item.last_run_at ? " " + formatClock(item.last_run_at) : ""}`;
        const body = item.last_status === "error" ? item.last_error : item.last_summary;
        summaryNode.textContent = body ? `${prefix}：${body}` : prefix;
      }

      // Actions footer
      const actions = el("div", "ai-sched-actions");
      const editBtn = el("button", "ai-sched-act is-primary", "修改");
      editBtn.type = "button";
      editBtn.onclick = () => openEditDialog(item);

      const aiBusy = Boolean(window.LanBridgeAI?.isRunning?.());
      const anySchedRunning = state.items.some((x) => x.is_running);
      const busyElsewhere = !item.is_running && !item.is_queued && (aiBusy || anySchedRunning);
      const runLabel = item.is_running
        ? "运行中"
        : item.is_queued
        ? "排队中"
        : busyElsewhere
        ? "AI 执行中"
        : "立即执行";
      const runBtn = el("button", "ai-sched-act", runLabel);
      runBtn.type = "button";
      runBtn.disabled = Boolean(item.is_running || item.is_queued || busyElsewhere);
      runBtn.onclick = () => runNow(item);

      const runsBtn = el("button", "ai-sched-act", "记录");
      runsBtn.type = "button";
      runsBtn.onclick = () => openRunsDialog(item);

      const delBtn = el("button", "ai-sched-act is-danger", "删除");
      delBtn.type = "button";
      delBtn.onclick = () => openDeleteDialog(item);

      actions.append(editBtn, runBtn, runsBtn, delBtn);

      card.append(head, scheduleRow, desc);
      if (summaryNode) card.append(summaryNode);
      card.append(actions);
      dom.list.append(card);
    }
  }

  async function refresh() {
    if (!dom.pane) return;
    try {
      const data = await apiJson("/api/ai/schedules");
      state.items = Array.isArray(data.schedules) ? data.schedules : [];
      state.loaded = true;
      renderList();
    } catch (err) {
      if (state.open && dom.errorInline) {
        dom.errorInline.hidden = false;
        dom.errorInline.textContent = err.message || "加载定时任务失败";
      }
    }
  }

  function setError(target, msg) {
    if (!target) return;
    target.textContent = msg || "";
    target.hidden = !msg;
  }

  function openCreateDialog(prefill) {
    if (!dom.createDialog) return;
    setError(dom.createError, "");
    if (typeof prefill === "string") {
      dom.createInput.value = prefill;
    } else if (!dom.createInput.value.trim()) {
      dom.createInput.value = "";
    }
    dom.createSubmit.disabled = false;
    dom.createSubmit.textContent = "AI 创建任务";
    if (!dom.createDialog.open) dom.createDialog.showModal();
    setTimeout(() => dom.createInput.focus(), 20);
  }

  async function submitCreate(e) {
    e.preventDefault();
    if (state.busy) return;
    const prompt = dom.createInput.value.trim();
    if (!prompt) {
      setError(dom.createError, "请描述你想让 AI 定时执行的任务，例如：每30分钟看看微信V2交流群聊了什么");
      dom.createInput.focus();
      return;
    }
    state.busy = true;
    setError(dom.createError, "");
    dom.createSubmit.disabled = true;
    dom.createSubmit.textContent = "AI 解析中…";
    try {
      const monitorId =
        window.LanBridgeRemote && typeof window.LanBridgeRemote.getMonitor === "function"
          ? Number(window.LanBridgeRemote.getMonitor() || 0)
          : 0;
      const data = await apiJson("/api/ai/schedules/from-nl", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ prompt, monitor_id: monitorId }),
      });
      dom.createInput.value = "";
      dom.createDialog.close();
      await refresh();
      const s = data.schedule;
      toast(`已创建「${s.title}」· ${s.schedule_text}（下次 ${formatClock(s.next_run_at)}）`);
    } catch (err) {
      setError(dom.createError, err.message || "创建失败，请检查电脑端 AI 模型配置");
    } finally {
      state.busy = false;
      dom.createSubmit.disabled = false;
      dom.createSubmit.textContent = "AI 创建任务";
    }
  }

  function setEditMode(mode) {
    const manual = mode === "manual";
    if (dom.editTabNl) dom.editTabNl.setAttribute("aria-selected", String(!manual));
    if (dom.editTabManual) dom.editTabManual.setAttribute("aria-selected", String(manual));
    if (dom.editCurrentBox) dom.editCurrentBox.hidden = manual;
    if (dom.editForm) dom.editForm.hidden = manual;
    if (dom.editManualForm) dom.editManualForm.hidden = !manual;
    setError(dom.editError, "");
    setError(dom.manualError, "");
    setTimeout(() => {
      if (manual && dom.manualInstruction) dom.manualInstruction.focus();
      else if (!manual && dom.editInput) dom.editInput.focus();
    }, 15);
  }

  function openEditDialog(item) {
    if (!dom.editDialog) return;
    state.editing = item;
    setError(dom.editError, "");
    setError(dom.manualError, "");
    dom.editTaskTitle.textContent = item.title;
    dom.editTaskCurrent.textContent = `${item.schedule_text} · ${item.cron_expr}`;
    dom.editTaskNext.textContent = item.enabled && item.next_run_at
      ? `下次 ${formatClock(item.next_run_at)}（${formatRelative(item.next_run_at)}）`
      : "当前已暂停";
    dom.editTaskDesc.textContent = item.instruction;
    dom.editInput.value = "";
    dom.editSubmit.disabled = false;
    dom.editSubmit.textContent = "AI 更新任务";
    if (dom.manualTitle) dom.manualTitle.value = item.title || "";
    if (dom.manualInstruction) dom.manualInstruction.value = item.instruction || "";
    if (dom.manualCron) dom.manualCron.value = item.cron_expr || "";
    if (dom.manualSubmit) {
      dom.manualSubmit.disabled = false;
      dom.manualSubmit.textContent = "保存修改";
    }
    setEditMode("nl");
    if (!dom.editDialog.open) dom.editDialog.showModal();
  }

  async function submitEdit(e) {
    e.preventDefault();
    if (state.busy || !state.editing) return;
    const instruction = dom.editInput.value.trim();
    if (!instruction) {
      setError(dom.editError, "请输入修改要求，例如：改为每 1 小时一次，或改成只总结重要通知");
      dom.editInput.focus();
      return;
    }
    state.busy = true;
    setError(dom.editError, "");
    dom.editSubmit.disabled = true;
    dom.editSubmit.textContent = "AI 调整中…";
    try {
      const data = await apiJson(`/api/ai/schedules/${encodeURIComponent(state.editing.id)}/modify-nl`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ instruction }),
      });
      dom.editDialog.close();
      state.editing = null;
      await refresh();
      const s = data.schedule;
      toast(data.change_summary || `已更新「${s.title}」· ${s.schedule_text}`);
    } catch (err) {
      setError(dom.editError, err.message || "修改失败，请重试");
    } finally {
      state.busy = false;
      dom.editSubmit.disabled = false;
      dom.editSubmit.textContent = "AI 更新任务";
    }
  }

  async function submitManualEdit(e) {
    e.preventDefault();
    if (state.busy || !state.editing) return;
    const title = (dom.manualTitle?.value || "").trim();
    const instruction = (dom.manualInstruction?.value || "").trim();
    const cron_expr = (dom.manualCron?.value || "").trim();
    if (!title) {
      setError(dom.manualError, "请填写任务标题");
      dom.manualTitle?.focus();
      return;
    }
    if (!instruction) {
      setError(dom.manualError, "请填写任务执行内容");
      dom.manualInstruction?.focus();
      return;
    }
    if (!cron_expr) {
      setError(dom.manualError, "请填写 5 段 Cron 表达式（分 时 日 月 周）");
      dom.manualCron?.focus();
      return;
    }
    state.busy = true;
    setError(dom.manualError, "");
    dom.manualSubmit.disabled = true;
    dom.manualSubmit.textContent = "保存中…";
    try {
      const data = await apiJson(`/api/ai/schedules/${encodeURIComponent(state.editing.id)}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ title, instruction, cron_expr }),
      });
      dom.editDialog.close();
      state.editing = null;
      await refresh();
      const s = data.schedule;
      toast(`已保存「${s.title}」· ${s.schedule_text}`);
    } catch (err) {
      setError(dom.manualError, err.message || "保存失败，请检查 Cron 表达式格式");
    } finally {
      state.busy = false;
      dom.manualSubmit.disabled = false;
      dom.manualSubmit.textContent = "保存修改";
    }
  }

  async function toggleTask(item) {
    try {
      const data = await apiJson(`/api/ai/schedules/${encodeURIComponent(item.id)}/toggle`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ enabled: !item.enabled }),
      });
      await refresh();
      toast(data.schedule.enabled ? `已启用「${item.title}」` : `已暂停「${item.title}」`);
    } catch (err) {
      toast(err.message || "操作失败");
    }
  }

  async function runNow(item) {
    if (item.is_running || item.is_queued) return;
    item.is_running = true;
    renderList();
    try {
      await apiJson(`/api/ai/schedules/${encodeURIComponent(item.id)}/run-now`, {
        method: "POST",
      });
      await refresh();
      toast(`已开始执行：「${item.title}」`);
    } catch (err) {
      item.is_running = false;
      renderList();
      toast(err.message || "无法立即执行");
    }
  }

  function openDeleteDialog(item) {
    if (!dom.deleteDialog) {
      if (confirm(`确定删除定时任务「${item.title}」？`)) confirmDelete(item);
      return;
    }
    state.deleting = item;
    dom.deleteText.textContent = `删除「${item.title}」（${item.schedule_text}）后，它的执行记录也会一并清除。`;
    dom.deleteDialog.showModal();
  }

  async function confirmDelete(explicitItem) {
    const item = explicitItem || state.deleting;
    if (!item) return;
    if (dom.deleteDialog?.open) dom.deleteDialog.close();
    state.deleting = null;
    try {
      await apiJson(`/api/ai/schedules/${encodeURIComponent(item.id)}`, {
        method: "DELETE",
      });
      await refresh();
      toast(`已删除「${item.title}」`);
    } catch (err) {
      toast(err.message || "删除失败");
    }
  }

  async function openRunsDialog(item) {
    if (!dom.runsDialog) return;
    dom.runsTitle.textContent = `执行记录 · ${item.title}`;
    dom.runsList.replaceChildren();
    dom.runsEmpty.hidden = false;
    dom.runsEmpty.textContent = "正在加载执行记录…";
    dom.runsDialog.showModal();
    try {
      const data = await apiJson(`/api/ai/schedules/${encodeURIComponent(item.id)}/runs?limit=20`);
      const runs = Array.isArray(data.runs) ? data.runs : [];
      dom.runsList.replaceChildren();
      if (!runs.length) {
        dom.runsEmpty.textContent = "还没有执行过。到达下次时间或点击「立即执行」后会在这里记录 AI 总结。";
        dom.runsEmpty.hidden = false;
        return;
      }
      dom.runsEmpty.hidden = true;
      for (const r of runs) {
        const row = el("div", "ai-sched-run-row");
        const top = el("div", "ai-sched-run-top");
        const badge = el("span", `ai-sched-run-badge is-${r.status}`, lastStatusText(r.status) || r.status);
        const trig = el("span", "ai-sched-run-trig", r.trigger === "manual" ? "手动触发" : "定时触发");
        const timeEl = el("span", "ai-sched-run-time", formatClock(r.started_at));
        top.append(badge, trig, timeEl);
        row.append(top);
        const body = r.status === "error" ? r.error : r.summary;
        if (body) row.append(el("p", "ai-sched-run-body", body));
        dom.runsList.append(row);
      }
    } catch (err) {
      dom.runsEmpty.textContent = err.message || "加载记录失败";
      dom.runsEmpty.hidden = false;
    }
  }

  function setVisible(isOpen) {
    state.open = Boolean(isOpen);
    if (dom.pane) dom.pane.hidden = !state.open;
    if (dom.tabBtn) dom.tabBtn.setAttribute("aria-pressed", String(state.open));
    if (state.open) {
      setError(dom.errorInline, "");
      refresh();
      if (!state.countdownTimer) {
        state.countdownTimer = setInterval(updateCountdowns, 15000);
      }
    } else if (state.countdownTimer) {
      clearInterval(state.countdownTimer);
      state.countdownTimer = null;
    }
  }

  function initDom() {
    dom.tabBtn = qs("aiScheduleTab");
    dom.countBadge = qs("aiScheduleCount");
    dom.pane = qs("aiSchedulesPane");
    dom.meta = qs("aiSchedulesMeta");
    dom.newBtn = qs("aiScheduleNewBtn");
    dom.errorInline = qs("aiSchedulesError");
    dom.empty = qs("aiSchedulesEmpty");
    dom.list = qs("aiSchedulesList");

    dom.createDialog = qs("aiScheduleCreateDialog");
    dom.createForm = qs("aiScheduleCreateForm");
    dom.createInput = qs("aiScheduleCreateInput");
    dom.createClose = qs("aiScheduleCreateClose");
    dom.createCancel = qs("aiScheduleCreateCancel");
    dom.createSubmit = qs("aiScheduleCreateSubmit");
    dom.createError = qs("aiScheduleCreateError");

    dom.editDialog = qs("aiScheduleEditDialog");
    dom.editTabNl = qs("aiScheduleEditTabNl");
    dom.editTabManual = qs("aiScheduleEditTabManual");
    dom.editCurrentBox = qs("aiScheduleEditCurrentBox");
    dom.editForm = qs("aiScheduleEditForm");
    dom.editTaskTitle = qs("aiScheduleEditTaskTitle");
    dom.editTaskCurrent = qs("aiScheduleEditCurrent");
    dom.editTaskNext = qs("aiScheduleEditNext");
    dom.editTaskDesc = qs("aiScheduleEditDesc");
    dom.editInput = qs("aiScheduleEditInput");
    dom.editClose = qs("aiScheduleEditClose");
    dom.editCancel = qs("aiScheduleEditCancel");
    dom.editSubmit = qs("aiScheduleEditSubmit");
    dom.editError = qs("aiScheduleEditError");

    dom.editManualForm = qs("aiScheduleEditManualForm");
    dom.manualTitle = qs("aiScheduleManualTitle");
    dom.manualInstruction = qs("aiScheduleManualInstruction");
    dom.manualCron = qs("aiScheduleManualCron");
    dom.manualError = qs("aiScheduleManualError");
    dom.manualCancel = qs("aiScheduleManualCancel");
    dom.manualSubmit = qs("aiScheduleManualSubmit");

    dom.deleteDialog = qs("aiScheduleDeleteDialog");
    dom.deleteText = qs("aiScheduleDeleteText");
    dom.deleteCancel = qs("aiScheduleDeleteCancel");
    dom.deleteConfirm = qs("aiScheduleDeleteConfirm");

    dom.runsDialog = qs("aiScheduleRunsDialog");
    dom.runsTitle = qs("aiScheduleRunsTitle");
    dom.runsClose = qs("aiScheduleRunsClose");
    dom.runsList = qs("aiScheduleRunsList");
    dom.runsEmpty = qs("aiScheduleRunsEmpty");
  }

  function bindEvents() {
    if (dom.newBtn) dom.newBtn.onclick = () => openCreateDialog();
    if (dom.createClose) dom.createClose.onclick = () => dom.createDialog.close();
    if (dom.createCancel) dom.createCancel.onclick = () => dom.createDialog.close();
    if (dom.createForm) dom.createForm.onsubmit = submitCreate;

    if (dom.editClose) dom.editClose.onclick = () => dom.editDialog.close();
    if (dom.editCancel) dom.editCancel.onclick = () => dom.editDialog.close();
    if (dom.editForm) dom.editForm.onsubmit = submitEdit;
    if (dom.editTabNl) dom.editTabNl.onclick = () => setEditMode("nl");
    if (dom.editTabManual) dom.editTabManual.onclick = () => setEditMode("manual");
    if (dom.manualCancel) dom.manualCancel.onclick = () => dom.editDialog.close();
    if (dom.editManualForm) dom.editManualForm.onsubmit = submitManualEdit;

    for (const chip of document.querySelectorAll("[data-schedule-cron]")) {
      chip.addEventListener("click", () => {
        if (!dom.manualCron) return;
        dom.manualCron.value = chip.getAttribute("data-schedule-cron") || "";
        dom.manualCron.focus();
      });
    }

    if (dom.deleteCancel) dom.deleteCancel.onclick = () => dom.deleteDialog.close();
    if (dom.deleteConfirm) dom.deleteConfirm.onclick = () => confirmDelete();

    if (dom.runsClose) dom.runsClose.onclick = () => dom.runsDialog.close();

    for (const chip of document.querySelectorAll("[data-schedule-example]")) {
      chip.addEventListener("click", () => {
        const text = chip.getAttribute("data-schedule-example") || "";
        if (dom.createDialog?.open) {
          dom.createInput.value = text;
          dom.createInput.focus();
        } else {
          openCreateDialog(text);
        }
      });
    }

    for (const chip of document.querySelectorAll("[data-schedule-tweak]")) {
      chip.addEventListener("click", () => {
        if (!dom.editInput) return;
        dom.editInput.value = chip.getAttribute("data-schedule-tweak") || "";
        dom.editInput.focus();
      });
    }

    document.addEventListener("keydown", (e) => {
      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
        if (dom.createDialog?.open && document.activeElement === dom.createInput) {
          e.preventDefault();
          dom.createForm.requestSubmit();
        } else if (dom.editDialog?.open && document.activeElement === dom.editInput) {
          e.preventDefault();
          dom.editForm.requestSubmit();
        } else if (dom.editDialog?.open && dom.editManualForm && !dom.editManualForm.hidden &&
                   dom.editManualForm.contains(document.activeElement)) {
          e.preventDefault();
          dom.editManualForm.requestSubmit();
        }
      }
    });
  }

  function closeDialogs() {
    for (const d of [dom.createDialog, dom.editDialog, dom.deleteDialog, dom.runsDialog]) {
      if (d?.open) d.close();
    }
  }

  function init() {
    initDom();
    if (!dom.pane) return;
    bindEvents();
  }

  window.LanBridgeSchedules = {
    setVisible,
    refresh,
    closeDialogs,
    onRemoteConnected: () => refresh(),
    onUpdated: () => {
      if (window.LanBridgeRemote?.isConnected?.() || state.open) refresh();
    },
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
