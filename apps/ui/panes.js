(() => {
  "use strict";
  const mounts = new WeakMap(), mime = "application/x-nf-local-pane";
  const identity = s => s?.selected === true && s.cleanup === null && Number.isSafeInteger(s.authEpoch) && s.authEpoch > 0 && s.loginState === 'verified' && typeof s.userId === 'string' && s.userId.trim() !== '';
  const usable = p => p.ready === true && !p.failed;
  const validRatio = n => Number.isInteger(n) && n >= 20 && n <= 80;

  function mount(ctx) {
    if (!ctx.current()) return null;
    const { root, t } = ctx;
    function el(tag, cls, text) {
      const e = root.ownerDocument.createElement(tag);
      if (cls) e.className = cls;
      if (text !== undefined) e.textContent = text;
      return e;
    }
    function icon(name) { const i = el("img", "icon"); i.src = "icons/" + name + ".svg"; i.alt = ""; i.draggable = false; return i; }
    const body = el("div"), old = mounts.get(root), alert = el("p", "status-note error");
    if (old?.parentNode === root) old.remove();
    mounts.set(root, body); root.append(body);
    alert.hidden = true; alert.setAttribute("role", "alert");
    const current = () => ctx.current() && mounts.get(root) === body && body.parentNode === root;
    const controls = new Map(); let busy = false;
    function sync() { for (const [e, allowed] of controls) { e.disabled = !allowed(); e.setAttribute("aria-disabled", String(e.disabled || busy)); } }
    function button(label, pic, action, compact = false, allowed = () => true, hint = label) {
      const b = el("button", compact ? "icon-btn" : "btn"); b.type = "button"; b.title = hint; b.setAttribute("aria-label", hint);
      if (pic) b.append(icon(pic)); if (!compact) b.append(el("span", "", label));
      controls.set(b, allowed); b.disabled = !allowed();
      b.addEventListener("click", () => { if (current() && body.contains(b) && !busy && allowed()) return action(); });
      return b;
    }
    function section(label, pic) {
      const box = el("section", "section"), head = el("div", "section-head"), title = el("h2", "section-title");
      title.append(icon(pic), el("span", "", label)); head.append(title); box.append(head); body.append(box); return [box, head];
    }
    async function run(job, feedback = body) {
      if (!ctx.native || !current() || busy) return;
      busy = true; sync(); body.setAttribute("aria-busy", "true"); alert.hidden = true; alert.textContent = "";
      try { await job(); }
      catch (e) { if (current()) { feedback.append(alert); alert.hidden = false; alert.textContent = ctx.error(e); } }
      finally { busy = false; if (current()) { body.setAttribute("aria-busy", "false"); sync(); } }
    }
    return { ctx, t, el, icon, button, section, current, run, sync, lockDuringRequest:e => controls.set(e, () => !busy), busy: () => busy, ratio: validRatio(ctx.ratio) ? ctx.ratio : null };
  }
  function drawMap(p, inLayout) {
    const { ctx, t, el, icon, button } = p, known = ctx.native && Array.isArray(ctx.panes);
    const rows = known ? ctx.panes : [], servers = new Map((ctx.servers || []).map(s => [s.id, s]));
    const byId = new Map(rows.map(row => [row.paneId, row])), slots = new Map(), elements = new Map(); let drag = null;
    const owner = pane => { const s = servers.get(pane.serverId); return ctx.model.paneMatchesServer(pane, s) ? s : null; };
    const [box, head] = p.section(t("窗格分布", "Pane map"), "panels-top-left");
    if (!inLayout) head.append(button(t("管理布局", "Manage layout"), "sliders-horizontal", ctx.goLayout));
    if (!known) box.append(el("p", "subtle", ctx.native ? t("窗格状态未知，请刷新。", "Pane status is unknown. Refresh to check.") : t("结构预览：未连接原生宿主。", "Structure preview: no native host is connected.")));
    else if (Number.isInteger(ctx.maxPanes)) head.append(el("span", "tag", t(`已打开 ${rows.length} / ${ctx.maxPanes}`, `${rows.length} / ${ctx.maxPanes} panes open`)));
    const grid = el("div", "slot-map"); box.append(grid);
    const names = { main:t("主窗口标签", "Main window tabs"), left: t("A 左栏", "A Left group"), right: t("B 右栏", "B Right group"), detached: t("分离窗口", "Detached windows") };
    const place = pane => pane.mainTab ? "main" : pane.detached ? "detached" : pane.slot;

    function command(paneId, op, extra = {}) {
      if (!byId.has(paneId) || !owner(byId.get(paneId))) return;
      return p.run(async () => {
        await ctx.call(op, { paneId, ...extra });
        if (!p.current()) return;
        if (op === "focusPane") ctx.focusPaneId(paneId);
        if (p.current()) await ctx.refresh(); // Only the native list determines what closed or moved.
      }, elements.get(paneId));
    }
    function move(pane, dest) {
      if (!pane || !usable(pane) || place(pane) === dest) return;
      return dest === "main" ? command(pane.paneId, "attachTab") : dest === "detached" ? command(pane.paneId, "detachPane") : command(pane.paneId, "movePane", { slot: dest });
    }
    function clearDrag() { drag = null; for (const slot of slots.values()) slot.removeAttribute("data-drop"); }
    function rowFor(pane) {
      const s = owner(pane), name = s?.name || t("未知服务器", "Unknown server"), row = el("div", "pane-row");
      elements.set(pane.paneId, row); row.setAttribute("role", "listitem"); row.draggable = !!s && usable(pane) && !!globalThis.crypto?.randomUUID;
      const title = el("div", "pane-title"), mark = pane.failed ? t("窗格加载失败", "Pane failed") : pane.ready ? t("窗格就绪", "Pane ready") : t("窗格未就绪", "Pane not ready");
      title.append(icon("grip-vertical"), el("strong", "", name), el("span", pane.failed ? "tag pending" : "tag", mark));
      if (pane.paneId === ctx.focusedPane) title.append(el("span", "tag selected", t("上次聚焦", "Last focused")));
      row.append(title, el("div", "pane-meta", t("身份：", "Identity: ") + (identity(s) ? s.userId : t("未核验", "Not verified"))),
        el("div", "pane-meta", t("挂载：", "Mount: ") + (s?.url || t("未知", "Unknown"))));
      if (s && pane.downloadFailed) row.append(el("p", "status-note error", pane.downloadReason === 'DOWNLOAD_ADAPTER_UNAVAILABLE' ?
        t("下载适配初始化失败。请重新打开来源页后重试。", "The download adapter could not initialize. Reopen the source page and retry.") : pane.downloadReason === 'DOWNLOAD_UNVERIFIED_SOURCE' ?
        t("无法确认下载的顶层来源页面，已拒绝保存。", "The top-level source page could not be verified. Saving was refused.") :
        t("下载未保存。原页面仍保持打开，请重新发起下载并检查保存位置。", "The download was not saved. The page remains open; retry and check the destination.")));
      const actions = el("div", "actions");
      const add = (label, pic, fn, allowed = usable(pane)) => actions.append(button(label, pic, fn, true, () => !!s && allowed, label + t("：", ": ") + name));
      add(t("聚焦窗格", "Focus pane"), "monitor", () => command(pane.paneId, "focusPane"));
      add(t("返回上一页", "Go back"), "arrow-left", () => command(pane.paneId, "back"));
      for (const dest of Object.keys(names).filter(d => d !== place(pane))) {
        const label = dest === "main" ? t("移入主窗口标签", "Attach as main tab") : dest === "detached" ? t("分离为独立窗口", "Detach to window") : dest === "left" ? t("移入左栏", "Move to left group") : t("移入右栏", "Move to right group");
        add(label, dest === "main" ? "layers" : dest === "detached" ? "external-link" : dest === "left" ? "panel-left" : "between-horizontal-start", () => move(pane, dest));
      }
      add(t("请求关闭窗格", "Request to close pane"), "x", () => command(pane.paneId, "closePane"), true); row.append(actions);
      row.addEventListener("dragstart", e => {
        if (!p.current() || p.busy() || !row.draggable || e.target !== row || !e.dataTransfer) { e.preventDefault(); return; }
        clearDrag(); const token = globalThis.crypto.randomUUID(); e.dataTransfer.setData(mime, token);
        e.dataTransfer.effectAllowed = "move"; drag = { id:pane.paneId, token };
      });
      row.addEventListener("dragend", clearDrag); return row;
    }
    for (const dest of Object.keys(names)) {
      const slot = el("section", "slot " + dest), bar = el("div", "slot-heading"), title = el("h3"); slots.set(dest, slot);
      title.append(dest === "main" ? icon("layers") : dest === "detached" ? icon("external-link") : el("span", "slot-key"), el("span", "", names[dest])); bar.append(title); slot.append(bar);
      const members = rows.filter(r => place(r) === dest);
      if (known) bar.append(el("span", "tag", String(members.length)));
      if (members.length) { const list = el("div"); list.setAttribute("role", "list"); list.setAttribute("aria-label", names[dest]); list.append(...members.map(rowFor)); slot.append(list); }
      else {
        const empty = el("div", "slot-empty"), label = !known ? t("原生窗格位置", "Native pane position") : dest === "main" ? t("暂无业务标签", "No NF tabs") : dest === "detached" ? t("暂无分离窗口", "No detached windows") : t("空标签组", "Empty tab group");
        empty.append(icon(dest === "detached" ? "square" : "panels-top-left"), el("span", "", label)); slot.append(empty);
      }
      const local = e => p.current() && !p.busy() && byId.has(drag?.id) && place(byId.get(drag.id)) !== dest && e.dataTransfer?.types?.includes(mime);
      slot.addEventListener("dragover", e => { if (local(e)) { e.preventDefault(); e.dataTransfer.dropEffect = "move"; slot.setAttribute("data-drop", "on"); } });
      slot.addEventListener("dragleave", e => { if (!slot.contains(e.relatedTarget)) slot.removeAttribute("data-drop"); });
      slot.addEventListener("drop", e => {
        e.preventDefault(); const pane = local(e) && e.dataTransfer.getData(mime) === drag.token ? byId.get(drag.id) : null;
        clearDrag(); if (pane) return move(pane, dest);
      });
      if (dest === "detached" || dest === "main") { const separate = el("div", "section"); separate.append(slot); box.append(separate); } else grid.append(slot);
    }
  }

  function geometry(p) {
    const { ctx, t, el } = p, [box] = p.section(t("分栏比例", "Split ratio"), "columns-2");
    if (!ctx.native) { box.append(el("p", "subtle", t("预览中无法读取分栏比例。", "Split ratio unavailable in preview."))); return; }
    const line = el("div", "ratio-box"), input = el("input"), output = el("output");
    const label = t("左栏宽度", "Left group width"); input.type = "range"; input.min = "20"; input.max = "80"; input.step = "1"; input.title = label; input.setAttribute("aria-label", label);
    function display(n) { input.value = String(n ?? 50); output.textContent = n === null ? t("比例未知", "Ratio unknown") : `${n}% : ${100 - n}%`; input.setAttribute("aria-valuetext", output.textContent); }
    p.confirmRatio = n => { p.ratio = n; display(n); ctx.setRatio(n); };
    function apply(n) {
      if (!validRatio(n) || p.busy()) { display(p.ratio); return; }
      return p.run(async () => {
        try { await ctx.call("tile", { ratio: n }); if (p.current()) p.confirmRatio(n); }
        finally { if (p.current()) display(p.ratio); }
      }, box);
    }
    display(p.ratio); line.append(el("span", "", label), input, output);
    input.addEventListener("input", () => { if (p.current()) display(p.busy() ? p.ratio : Number(input.value)); });
    input.addEventListener("change", () => { if (p.current()) return apply(Number(input.value)); });
    for (const [label, n] of [["1:1", 50], ["1:2", 33], ["2:1", 67]]) line.append(p.button(label, null, () => apply(n), false, undefined, t("应用分栏比例 ", "Apply split ratio ") + label));
    box.append(line);
  }
  async function savedLayout(p) {
    const { ctx, t, el, current } = p, [box, head] = p.section(t("已保存布局", "Saved layout"), "layers");
    const note = el("p", "subtle"); note.setAttribute("role", "status"); box.append(note);
    if (!ctx.native) { note.textContent = t("预览无法读取本机布局。", "Saved layouts are not available in this preview."); return; }
    const actions = el("div", "actions"); let state = null;
    const known = ctx.registryKnown !== false && Array.isArray(ctx.panes) && Array.isArray(ctx.servers);
    const records = new Map((ctx.servers || []).map(s => [s.id,s]));
    const reconciled = known && ctx.panes.every(row => ctx.model.paneMatchesServer(row,records.get(row.serverId)));
    const accounts = new Set((ctx.servers || []).filter(identity).map(s => s.id));
    const savable = reconciled && ctx.panes.length > 0 && ctx.panes.every(row => usable(row) && accounts.has(row.serverId));
    function inspect(data) {
      if (!Number.isSafeInteger(data?.revision) || data.revision < 0 || typeof data.withheld !== "boolean") throw ctx.model.fail("invalidCoreReply");
      if (!reconciled) return { revision: data.revision, blocked:true, unmatched:true };
      if (data.withheld) return { revision: data.revision, blocked: true };
      const count = ctx.model.countSaved(data.layout);
      const verified = n => n.type === "split" ? verified(n.first) && verified(n.second) : n.tabs.every(tab => accounts.has(tab?.serverId));
      if (!data.layout.windows.every(w => verified(w.root))) return { revision: data.revision, blocked: true };
      const main = data.layout.windows.find(w => w.id === 1)?.root;
      return { revision: data.revision, count, ratio: main?.type === "split" ? main.ratioBp / 100 : 50, blocked: false };
    }
    function show(s) {
      state = s; p.sync();
      note.className = s?.blocked ? "status-note warning" : "subtle";
      if (!s) { note.textContent = t("已保存布局的状态未知。", "Saved layout status is unknown."); return; }
      if (s.unmatched) { note.textContent = t("原生窗格与服务器清单暂不一致。刷新后再更改或恢复布局。", "Native panes and the server directory do not match. Refresh before changing or restoring the layout."); return; }
      if (s.blocked) { note.textContent = t("有布局因身份未核验而隐藏。重新验证账号后才能更改或恢复布局。", "Some layout information is withheld. Verify the accounts before changing or restoring it."); return; }
      const notes = [s.count ? t(`已保存 ${s.count} 个窗格。`, `${s.count} saved ${s.count === 1 ? "pane" : "panes"}.`) : t("尚无已保存布局。", "No saved layout.")];
      if (known && ctx.panes.length && !savable) notes.push(t("当前窗格尚未就绪或身份未核验，不能保存。", "Saving requires ready panes with verified identities."));
      if (s.count > ctx.maxPanes) notes.push(t("已保存布局超过本机窗格上限。", "The saved layout exceeds the device pane limit."));
      else if (s.count && known && ctx.panes.length) notes.push(t("恢复需要空工作区。请先保存草稿并关闭窗格。", "Restore needs an empty workspace. Save any drafts and close the open panes first."));
      note.textContent = notes.join(" ");
    }
    async function read() {
      show(null); note.textContent = t("正在读取本机布局…", "Reading saved layout…");
      try { const data = await ctx.call("layout.get"); if (current()) show(inspect(data)); }
      catch (e) { if (current()) show(null); throw e; }
    }
    async function readVersion(revision) {
      await read(); if (!current() || !state || state.blocked) return false;
      if (revision !== state.revision) throw ctx.model.fail("layout_revision_conflict");
      return true;
    }
    const can = op => state && !state.blocked && (op === "layout.save" ? savable && validRatio(p.ratio) : state.count > 0 && (op === "layout.reset" ||
      (known && !ctx.panes.length && state.count <= ctx.maxPanes)));
    function execute(op) { return p.run(async () => {
      const revision = state.revision;
      if (op === "layout.reset" && (!await ctx.confirm("清除已保存布局？已打开的窗格不会关闭。", "Clear the saved layout? Open panes will stay open.") || !current())) return;
      // Visibility can change without a revision bump while a confirmation is open.
      if (!await readVersion(revision) || !current() || !can(op)) return;
      const args = { revision };
      if (op === "layout.save") args.layout = ctx.model.layoutFromPanes(ctx.panes, ctx.servers, p.ratio, ctx.focusedPane);
      try {
        const reply = await ctx.call(op, args); if (!current()) return;
        if (op === "restoreLayout") {
          if (reply?.revision !== revision || reply.restored !== state.count) throw ctx.model.fail("invalidCoreReply");
          const ratio = reply.ratio ?? state.ratio;
          if (validRatio(ratio)) p.confirmRatio(ratio);
        } else {
          const next = inspect(reply), saving = op === "layout.save";
          if (next.revision < revision || (!next.blocked && next.count !== (saving ? ctx.panes.length : 0))) throw ctx.model.fail("invalidCoreReply");
          show(next); if (!next.blocked) ctx.notify(...(saving ? ["已保存布局。", "Layout saved."] : ["已清除保存的布局。", "Saved layout cleared."]));
        }
        if (current()) await ctx.refresh();
      } catch (e) { if (current()) show(null); throw e; }
    }, box); }
    head.append(p.button(t("重新读取布局", "Reload saved layout"), "refresh-cw", () => p.run(read, box), true));
    const add = (op, pic, label) => actions.append(p.button(label, pic, () => execute(op), false, () => Boolean(can(op))));
    add("layout.save", "save", t("保存当前布局", "Save current layout")); add("restoreLayout", "archive-restore", t("恢复布局", "Restore layout")); add("layout.reset", "rotate-ccw", t("清除已保存布局", "Clear saved layout"));
    box.append(actions, el("p", "subtle", t("只保存窗格排列；恢复时打开实例挂载首页，不包含当前页面和草稿。", "Only the pane arrangement is saved. Restore opens mount home pages, without page history or drafts.")));

    const [presets, presetHead] = p.section(t("布局预设", "Layout presets"), "folder-closed");
    const choice = el("select"), label = t("预设编号", "Preset number"), field = el("label", "ratio-box");
    choice.title = label; choice.setAttribute("aria-label", label);
    for (let i = 0; i <= 8; i++) { const option = el("option", "", i ? String(i) : t("选择编号", "Choose a number")); option.value = i ? String(i) : ""; choice.append(option); }
    choice.value = ""; p.lockDuringRequest(choice); field.append(el("span", "", label), choice); presetHead.append(field);
    const selectedSlot = () => /^[1-8]$/.test(choice.value) ? Number(choice.value) : null;
    const unknown = t("编号不表示已有预设。", "A slot number does not indicate a stored preset.");
    const status = el("p", "subtle", unknown), tools = el("div", "actions"); status.setAttribute("role", "status"); presets.append(status, tools);
    choice.addEventListener("change", () => { if (current()) { status.textContent = unknown; p.sync(); } });
    function preset(op, pic, caption, question, receipt) {
      const capture = op === "layout.savePreset", load = op === "layout.restorePreset";
      const allowed = () => Boolean(state && !state.blocked && selectedSlot() && (!capture || state.count > 0));
      const action = () => p.run(async () => {
        const slot = selectedSlot(), revision = state.revision;
        if (!await ctx.confirm(...question(slot)) || !current() || slot !== selectedSlot()) return;
        if (!await readVersion(revision) || !current() || !allowed() || slot !== selectedSlot()) return;
        const before = state.count;
        try {
          const reply = await ctx.call(op, { revision, slot }); if (!current()) return;
          const next = inspect(reply);
          if (next.revision < revision || (!next.blocked && (load ? next.count < 1 : next.count !== before))) throw ctx.model.fail("invalidCoreReply");
          show(next); status.textContent = unknown; if (!next.blocked) ctx.notify(...receipt(slot));
          if (current()) await ctx.refresh();
        } catch (e) {
          if (current() && e?.code === "layout_target_not_found" && load) { status.textContent = t(`未找到 ${slot} 号预设。已保存布局未改变。`, `No preset was found in slot ${slot}. The saved layout is unchanged.`); return; }
          if (current()) show(null); throw e;
        }
      }, presets);
      tools.append(p.button(caption, pic, action, false, allowed));
    }
    preset("layout.savePreset", "save", t("将已保存布局存到预设", "Store saved layout in preset"),
      n => [`将已保存布局存入 ${n} 号预设？如果该编号已有内容，将被覆盖。`, `Store the saved layout in preset ${n}? This replaces any layout already in that slot.`],
      n => [`已将保存的布局存入 ${n} 号预设。`, `Saved layout stored in preset ${n}.`]);
    preset("layout.restorePreset", "archive-restore", t("从预设替换已保存布局", "Replace saved layout from preset"),
      n => [`用 ${n} 号预设替换已保存布局？已打开的窗格不会改变。`, `Replace the saved layout with preset ${n}? Open panes will not change.`],
      n => [`已用 ${n} 号预设更新保存的布局。`, `Saved layout updated from preset ${n}.`]);
    preset("layout.removePreset", "trash-2", t("清除预设", "Clear preset"),
      n => [`清除 ${n} 号预设？已保存布局和已打开的窗格都不会改变。`, `Clear preset ${n}? The saved layout and open panes will not change.`],
      n => [`${n} 号预设的清除操作已完成。`, `Clear completed for preset ${n}.`]);
    await p.run(read, box);
  }

  function renderMap(ctx) { const p = mount(ctx); if (p) drawMap(p, false); }
  async function renderLayout(ctx) { const p = mount(ctx); if (p) { drawMap(p, true); geometry(p); await savedLayout(p); } }
  globalThis.NFPanes = Object.freeze({ renderMap, renderLayout });
})();
