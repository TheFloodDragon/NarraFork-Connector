/* The local manager owns this surface. Only the native reader grants a window. */
(() => {
  "use strict";

  const mounts = new WeakMap();
  const whole = n => Number.isSafeInteger(n) && n >= 0;
  const handle = n => whole(n) && n > 0;
  const narratorId = s => typeof s === "string" && /^[A-Za-z0-9_-]{1,128}$/.test(s);
  const objectId = s => typeof s === "string" && /^[A-Za-z0-9_.:~-]{1,128}$/.test(s) && s !== "." && s !== "..";
  const readable = s => s === "offline" || s === "syncing" || s === "online";
  const fault = () => Object.assign(new Error("invalidCoreReply"), {code: "invalidCoreReply"});

  function node(doc, tag, className, text) {
    const el = doc.createElement(tag);
    if (className) el.className = className;
    if (text !== undefined) el.textContent = text;
    return el;
  }

  function button(doc, label, icon, action, primary = false) {
    const el = node(doc, "button", primary ? "btn primary" : "btn");
    el.type = "button";
    el.title = label;
    if (icon) {
      const img = node(doc, "img", "icon");
      img.src = "icons/" + icon + ".svg";
      img.alt = "";
      img.width = img.height = 16;
      el.append(img);
    }
    el.append(node(doc, "span", "", label));
    if (action) el.addEventListener("click", action);
    return el;
  }

  function surface(ctx) {
    if (!ctx.current()) return null;
    const root = ctx.root, doc = root.ownerDocument, source = ctx.server;
    const keys = ["id", "authEpoch", "userId", "selected", "cleanup", "loginMode", "loginState"];
    const scope = source ? Object.fromEntries(keys.map(k => [k, source[k]])) : null;
    const frame = node(doc, "section", "stack");
    const same = () => !scope ? !ctx.server : !!ctx.server &&
      keys.every(k => scope[k] === ctx.server[k]);
    let closed = false, cleanup = null;
    function dispose() {
      if (closed) return;
      closed = true;
      if (cleanup) cleanup();
      frame.replaceChildren();
      frame.remove();
      if (mounts.get(root) === dispose) mounts.delete(root);
    }
    function live() {
      if (!closed && ctx.current() && same() && frame.parentNode === root && !doc.hidden) return true;
      dispose();
      return false;
    }
    mounts.get(root)?.();
    mounts.set(root, dispose);
    root.append(frame);
    ctx.onDispose?.(dispose);
    if (!live()) return null;
    return {doc, frame, scope, live, dispose, onClose(fn) { cleanup = fn; }};
  }

  function blockReason(ctx, view) {
    const {t} = ctx, s = view.scope;
    if (!ctx.native) return t("浏览器预览未连接本机服务。", "The browser preview is not connected to the native service.");
    if (!s) return t("请先选择一个 NF 服务器。", "Choose an NF server first.");
    if (s.cleanup) return t("此 NF 正在清理，暂时不能访问。", "This server is being cleared and cannot be accessed.");
    return "";
  }

  // One authorization window may contain child streams. Their sequence numbers are independent.
  function project(data, now) {
    if (!data || typeof data !== "object" || Array.isArray(data)) throw fault();
    const status = data.status;
    if (["locked", "firstSync", "unavailable", "lostAccess"].includes(status)) return {status};
    if (!readable(status)) throw fault();
    const confirmed = data.confirmedAt;
    if (!whole(confirmed) || !confirmed || confirmed > Math.floor(now / 1000)) return {status: "locked"};
    // The native grant owns the deadline; missing evidence must never mint a display lease.
    const end = data.expiresAt;
    if (!whole(end)) return {status: "locked"};
    const expires = Math.min(end, confirmed + 900) * 1000;
    if (expires <= now) return {status: "locked"};
    if (!Array.isArray(data.rows) || data.rows.length > 512 || typeof data.anchorLost !== "boolean" ||
        !(data.beforeSeq === null || (whole(data.beforeSeq) && data.beforeSeq > 0))) throw fault();
    let atoms = 0, length = 0;
    const rows = new Map();
    for (const r of data.rows) {
      if (!r || !objectId(r.id) || !objectId(r.stream) || !whole(r.seq) || typeof r.role !== "string" || !Array.isArray(r.blocks)) throw fault();
      atoms += r.blocks.length;
      if (atoms > 8192) throw fault();
      const blocks = r.blocks.map(b => {
        if (b?.kind === "text" && typeof b.text === "string") {
          length += b.text.length;
          if (b.text.length > 65536 || length > 524288) throw fault();
          return {kind: "text", text: b.text};
        }
        return {kind: b?.kind === "tool" ? "tool" : "unknown"};
      });
      const key = JSON.stringify([r.stream, r.id]);
      rows.set(key, {stream: r.stream, role: r.role, time: Number.isSafeInteger(r.time) ? r.time : null, blocks});
    }
    const source = status === "offline" ? "cache" : data.source === "online" || data.source === "cache" ? data.source : null;
    const liveMessages = status !== "offline" && source !== "cache" && data.tracking === "messages" && data.gap === false;
    return {status, source, liveMessages, confirmed, expires, before: data.beforeSeq, lost: data.anchorLost, rows};
  }

  const states = {
    idle: ["尚未选择叙述者", "No narrator selected"],
    pending: ["正在核验阅读权限", "Checking read access"],
    firstSync: ["首次同步：尚无缓存", "First sync: no cache yet"],
    syncing: ["缓存 · 同步中", "Cached · syncing"],
    offline: ["缓存 · 离线", "Cached · offline"],
    online: ["只读快照 · 已确认", "Read-only snapshot · verified"],
    live: ["已确认 · 正文实时跟踪", "Verified · live message tracking"],
    locked: ["已锁定：无可展示的授权内容", "Locked: no authorized content"],
    lostAccess: ["已失去访问权限", "Access revoked"],
    unavailable: ["服务端未提供此阅读能力", "Reading is unavailable on this server"],
    failed: ["未取得授权窗口", "No authorized window available"]
  };

  function recentViews(ctx, v, choose) {
    const {doc, frame, scope, live} = v, {t} = ctx;
    const section = node(doc, "section", "stack surface-card"), list = node(doc, "ul", "reader-recent");
    const note = node(doc, "p", "subtle");
    note.setAttribute("role", "status");
    const clear = button(doc, t("清空最近查看", "Clear recent views"), "trash-2", e => {
      if (e.isTrusted) return forget();
    });
    const actions = node(doc, "div", "actions");
    const reload = button(doc, t("刷新最近查看", "Refresh recent views"), "refresh-cw", e => {
      if (e.isTrusted) return load();
    });
    actions.append(clear, reload);
    const ready = node(doc, "section", "stack surface-card"), shortcuts = node(doc,"div","actions");
    ready.hidden = true;
    ready.append(node(doc,"h3","section-title",t("已完成未读", "Completed unread")),
      node(doc,"p","subtle",t("已准备好最近消息，预取不改变未读状态。", "Recent messages are ready. Prefetching does not mark them read.")), shortcuts);
    frame.append(ready);
    section.append(node(doc, "h3", "section-title", t("最近查看", "Recent views")), note, list, actions);
    frame.append(section);
    let items = [], revision = 0, busy = false;
    let prepared = [];
    const format = new Intl.DateTimeFormat(t("zh-CN", "en-US"), {dateStyle: "medium", timeStyle: "short"});
    function draw() {
      clear.disabled = busy || !items.length;
      reload.disabled = busy;
      list.replaceChildren();
      shortcuts.replaceChildren();
      ready.hidden = prepared.length === 0;
      for (const id of prepared) {
        const link = button(doc, id, "book-open", event => {
          if (event.isTrusted && link.parentNode === shortcuts && live()) return choose(id);
        });
        link.disabled = busy;
        shortcuts.append(link);
      }
      for (const {narratorId: id, lastViewedAt, trackingUntil} of items) {
        const row = node(doc, "li", "reader-recent-row setting-row"), info = node(doc, "div", "setting-info");
        const open = button(doc, id, "book-open", e => { if (e.isTrusted && row.parentNode === list) return choose(id); });
        info.append(open, node(doc, "div", "subtle", t("查看于：", "Viewed: ") + format.format(lastViewedAt * 1000)),
          node(doc, "div", "subtle", t("最近查看跟踪截至：", "Recent-view tracking until: ") + format.format(trackingUntil * 1000)));
        const remove = button(doc, t("忘记此记录", "Forget this view"), "trash-2", e => {
          if (e.isTrusted && row.parentNode === list) return forget(id);
        });
        remove.setAttribute("aria-label", t(`忘记 ${id} 的查看记录`, `Forget view of ${id}`));
        remove.disabled = busy;
        row.append(info, remove); list.append(row);
      }
      list.hidden = !items.length;
    }
    async function load() {
      if (!live() || busy) return;
      const ticket = ++revision;
      try {
        const data = await ctx.call("reader.recent", {serverId: scope.id});
        if (!live() || ticket !== revision) return;
        const stamp = n => whole(n) && n <= 253402300799;
        if (!Array.isArray(data?.items) || data.items.length > 256) throw fault();
        const unread = data.preparedUnread ?? [];
        if (!Array.isArray(unread) || unread.length > 50 || !unread.every(narratorId)) throw fault();
        prepared = Array.from(new Set(unread));
        items = data.items.map(item => {
          if (!narratorId(item?.narratorId) || !stamp(item.lastViewedAt) || !stamp(item.trackingUntil)) throw fault();
          return {narratorId: item.narratorId, lastViewedAt: item.lastViewedAt, trackingUntil: item.trackingUntil};
        });
        if (new Set(items.map(item => item.narratorId)).size !== items.length) throw fault();
        note.textContent = items.length ? "" : t("尚无最近查看。", "No recent views.");
      } catch (e) {
        if (!live() || ticket !== revision) return;
        items = []; prepared = []; note.textContent = ctx.error(e);
      }
      draw();
    }
    async function forget(id) {
      if (!live() || busy) return;
      busy = true; ++revision; draw();
      let reload = false;
      try {
        if (id === undefined && (await ctx.confirm("清空此 NF 的最近查看记录？不会删除缓存正文。", "Clear all recent views for this server? Cached message bodies will not be deleted.")) !== true) return;
        if (!live()) return;
        await ctx.call("reader.forget", {serverId: scope.id, ...(id === undefined ? {} : {narratorId: id})});
        reload = true;
      } catch (e) { if (live()) note.textContent = ctx.error(e); }
      finally { if (live()) { busy = false; draw(); if (reload) await load(); } }
    }
    draw();
    return load;
  }

  function legacyConsent(ctx, v, stopLiveLabel) {
    const {doc, frame, scope, live} = v, {t} = ctx;
    const section = node(doc, "section", "stack surface-card"), summary = node(doc, "p", "subtle");
    const warning = node(doc, "p", "status-note warning", t(
      "旧版 WebSocket 会把登录凭据放进 URL 查询参数。即使使用 HTTPS，服务器或代理日志仍可能记录它；HTTP 不加密。只为你信任的 NF 启用。",
      "Legacy WebSocket puts a sign-in credential in the URL query. Server or proxy logs can retain it even with HTTPS; HTTP is unencrypted. Enable it only for a server you trust."));
    summary.setAttribute("role", "status");
    const actions = node(doc, "div", "actions");
    const change = button(doc, t("允许旧版实时连接", "Allow legacy streaming"), "radio-tower", e => {
      if (e.isTrusted) return run(!allowed);
    });
    const retry = button(doc, t("刷新实时连接状态", "Refresh streaming status"), "refresh-cw", e => {
      if (e.isTrusted) return run();
    });
    actions.append(change, retry);
    section.append(node(doc, "h3", "section-title", t("旧版实时连接", "Legacy streaming")), warning, summary, actions);
    frame.append(section);
    let verified = false, allowed = null, busy = false;
    function draw() {
      const label = allowed === true ? t("撤销旧版实时连接同意", "Revoke legacy streaming consent") : t("允许旧版实时连接", "Allow legacy streaming");
      change.lastChild.textContent = change.title = label;
      change.disabled = busy || !verified || allowed === null;
      retry.disabled = busy;
    }
    async function run(allow) {
      if (!live() || busy || (allow !== undefined && (!verified || allowed === null))) return;
      busy = true; draw();
      try {
        if (allow !== undefined) {
          const result = await ctx.call("reader.streaming", {serverId: scope.id, allow});
          if (!live()) return;
          if (result?.allowed !== allow) throw fault();
          if (!allow) stopLiveLabel();
        }
        const data = await ctx.call("service.status", {serverId: scope.id});
        if (!live()) return;
        if (handle(data?.authEpoch) && data.authEpoch !== scope.authEpoch) { v.dispose(); return; }
        if (data?.authEpoch !== scope.authEpoch || typeof data.verified !== "boolean" || typeof data.legacySocketConsent !== "boolean") throw fault();
        if (!data.verified || (allowed === true && !data.legacySocketConsent)) stopLiveLabel();
        verified = data.verified && data.loginMode === 'native' && data.loginState === 'verified';
        allowed = data.legacySocketConsent;
        summary.textContent = !verified ? t("只可为当前已核验的账号更改同意。", "Only a currently verified account can change consent.") :
          allowed ? t("已同意；只有获准且已追平的读页会实时跟踪。", "Allowed; only an authorized, caught-up reader can track messages live.") : t("未同意。仍可使用普通只读快照。", "Not allowed. Ordinary read-only snapshots are still available.");
      } catch (e) {
        if (!live() || e?.code === "cancelled") return;
        verified = false; allowed = null; summary.textContent = ctx.error(e);
      } finally { if (live()) { busy = false; draw(); } }
    }
    draw();
    return run;
  }

  function anchor(list, nodes) {
    const area = list.getBoundingClientRect(), top = list.scrollTop;
    for (const [key, item] of nodes) {
      const r = item.getBoundingClientRect();
      if (r.bottom > area.top && r.top < area.bottom) return {key, offset: r.top - area.top, top};
    }
    return {top};
  }

  function restore(list, nodes, mark) {
    const item = nodes.get(mark.key);
    if (item) list.scrollTop += item.getBoundingClientRect().top - list.getBoundingClientRect().top - mark.offset;
    else list.scrollTop = mark.top;
    return !!item;
  }

  async function renderReader(ctx) {
    const v = surface(ctx);
    if (!v) return;
    const {doc, frame, scope, live} = v, {t} = ctx;
    const reason = blockReason(ctx, v);
    if (reason || !scope.selected) {
      frame.append(node(doc, "p", "empty-state", reason || t("此 NF 尚未连接。", "This NF server is not connected.")));
      return;
    }
    const original = button(doc, t("打开在线原页", "Open original site"), "external-link", async () => {
      if (!live() || original.disabled) return;
      original.disabled = true;
      try { await ctx.openOriginal(); }
      catch (e) { if (live()) { const error = ctx.error(e); ctx.notify(error, error); } }
      finally { if (live()) original.disabled = false; }
    });
    if (!scope.userId || !whole(scope.authEpoch) || !scope.authEpoch || scope.loginMode !== 'native' || !['verified','offline'].includes(scope.loginState)) {
      frame.append(node(doc, "p", "empty-state", scope.loginMode === 'web' ? t("网页登录状态待核验，请在原页查看。", "Web sign-in is unverified. Check the original site.") : t("当前身份未核验，不能读取历史。", "The current account is not verified. History is locked.")), original);
      return;
    }

    const title = node(doc, "div", "setting-row");
    const tag = node(doc, "span", "tag");
    title.append(node(doc, "h2", "section-title", t("叙述者历史", "Narrator history")), tag);
    const form = node(doc, "form", "stack");
    form.autocomplete = "off";
    const field = node(doc, "label", "field");
    const input = node(doc, "input");
    input.type = "text";
    input.maxLength = 128;
    input.autocomplete = "off";
    input.spellcheck = false;
    input.setAttribute("autocapitalize", "none");
    field.append(node(doc, "span", "", t("叙述者 ID", "Narrator ID")), input);
    const actions = node(doc, "div", "actions");
    const latest = button(doc, t("读取最新页", "Read latest page"), "book-open", e => {
      if (e.isTrusted) return read(input.value.trim(), "latest");
    }, true);
    latest.type = "submit";
    const cached = button(doc, t("预览本地缓存", "Preview local cache"), "hard-drive", e => {
      if (e.isTrusted) return read(input.value.trim(), "cache");
    });
    const older = button(doc, t("读取更早一页", "Read earlier page"), "archive-restore", e => {
      if (e.isTrusted) return read(input.value.trim(), "older");
    });
    actions.append(latest, cached, older, original);
    form.append(field, actions);
    const note = node(doc, "p", "status-note");
    note.setAttribute("role", "status");
    const hint = node(doc, "p", "subtle");
    const list = node(doc, "ol", "reader-list");
    list.setAttribute("aria-label", t("已授权的只读正文，可选择复制", "Authorized read-only text, selectable for copying"));
    list.tabIndex = 0;
    frame.append(title, form, note, hint, list);

    // At most three adjacent windows in native preorder. A different status never inherits rows.
    let panes = [], nodes = new Map(), before = null;
    let sequence = 0, busy = false, source = "", owned = null, deadline = 0, clock = null;
    const format = new Intl.DateTimeFormat(t("zh-CN", "en-US"), {dateStyle: "medium", timeStyle: "short"});
    function message(text) { hint.textContent = text; hint.hidden = !text; }
    function status(value, seconds = null) {
      const label = t(...states[value]);
      const stamp = seconds === null ? "" : t("；上次确认：", "; last verified: ") + format.format(seconds * 1000);
      tag.textContent = label + stamp;
      note.textContent = t("账号：", "Account: ") + scope.userId + (source ? t("；叙述者：", "; narrator: ") + source : "") + " / " + label + stamp;
    }
    function controls() {
      latest.disabled = cached.disabled = busy || !narratorId(input.value.trim());
      older.disabled = busy || !owned || before === null || input.value.trim() !== source;
      list.hidden = !nodes.size;
      list.setAttribute("aria-busy", String(busy));
    }
    function clearRows() {
      clearTimeout(clock); clock = null; deadline = 0; before = null;
      panes = []; nodes.clear(); list.replaceChildren(); list.hidden = true;
    }
    const argsFor = pane => ({serverId: scope.id, narratorId: pane.id, paneHandle: pane.handle});
    function free(pane) {
      if (!pane) return;
      // The core releases exactly this handle. Never let a late reply close a new pane for the same narrator.
      try { void Promise.resolve(ctx.call("reader.release", argsFor(pane))).catch(() => {}); }
      catch { /* Teardown still erases the projection if the bridge is gone. */ }
    }
    function release() {
      const pane = owned; owned = null; free(pane);
    }
    function conceal(value) {
      ctx.onReaderTarget?.(null);
      sequence++; busy = false; clearRows(); release();
      status(value); message(""); controls();
    }
    function validLease() {
      if (!live() || !deadline) return false;
      const now = Date.now();
      if (now >= deadline || panes.some(p => now < p.confirmed * 1000)) { conceal("locked"); return false; }
      return true;
    }
    function stopLiveLabel() {
      if (validLease()) status(panes[0].label, Math.min(...panes.map(p => p.confirmed)));
    }
    function arm() {
      clearTimeout(clock);
      deadline = Math.min(...panes.map(p => p.expires));
      // Only conceal at expiry. Never poll, renew a grant, or hand off to a document on a timer.
      clock = setTimeout(() => { if (validLease()) arm(); }, Math.max(0, deadline - Date.now()));
    }
    function rowElement(r) {
      const li = node(doc, "li", "reader-row"), meta = node(doc, "div", "reader-meta");
      li.setAttribute('data-role', r.role === 'user' ? 'user' : 'response');
      const labels = {user: ["用户", "User"], assistant: ["助手", "Assistant"], system: ["系统", "System"]};
      const role = Object.hasOwn(labels, r.role) ? labels[r.role] : ["其他角色", "Other role"];
      meta.append(node(doc, "strong", "", t(...role)));
      if (r.stream !== source) meta.append(node(doc, "span", "subtle", " / " + t("子流：", "Child stream: ") + r.stream));
      if (r.time !== null && Math.abs(r.time) <= 8640000000000000) {
        const when = node(doc, "time", "subtle", " / " + format.format(r.time));
        when.dateTime = new Date(r.time).toISOString();
        meta.append(when);
      }
      li.append(meta);
      for (const b of r.blocks) {
        if (b.kind === "text") li.append(node(doc, "p", "reader-text", b.text));
        else li.append(node(doc, "p", "subtle", b.kind === "tool" ? t("工具活动（未包含输出）", "Tool activity (output omitted)") : t("未支持的消息块", "Unsupported block")));
      }
      return li;
    }
    function display(p, edge, mark) {
      if (!readable(p.status)) { clearRows(); status(p.status); message(""); controls(); return; }
      const label = p.source === "online" ? "online" : p.source === "cache" && p.status === "online" ? "syncing" : p.status;
      const key = [p.status, p.source].join(":");
      const sameStatus = edge !== null && panes[0]?.key === key;
      const page = {key, label, items: new Map(), expires: p.expires, confirmed: p.confirmed};
      for (const [key, r] of p.rows) page.items.set(key, rowElement(r));
      const trimmed = sameStatus && panes.length === 3;
      panes = [page, ...(sameStatus ? panes.slice(0, 2) : [])];
      nodes = new Map();
      for (const pane of panes) for (const [key, el] of pane.items) if (!nodes.has(key)) nodes.set(key, el);
      const progressed = edge === null || p.before === null || p.before < edge;
      before = progressed ? p.before : null;
      list.replaceChildren(...nodes.values()); list.hidden = !nodes.size;
      status(owned && edge === null && p.liveMessages ? "live" : label, Math.min(...panes.map(prior => prior.confirmed)));
      const lost = mark && !restore(list, nodes, mark) && mark.key !== undefined;
      const notes = [];
      if (p.lost || lost) notes.push(t("原阅读位置已失效。", "The previous reading position is no longer available."));
      if (!progressed) notes.push(t("分页位置未前进，请重新读取最新页。", "The page cursor did not advance. Read the latest page again."));
      if (trimmed) notes.push(t("已收起较新的页面；可重新读取最新页。", "Newer pages were closed. Use Read latest page to return."));
      if (!nodes.size) notes.push(t("本次授权窗口未返回可显示的正文。", "This authorized window returned no displayable text."));
      message(notes.join(" ")); controls(); arm();
    }
    async function read(id, mode) {
      const earlier = mode === "older", localOnly = mode === "cache";
      if (!live() || busy || !narratorId(id) || (earlier && (!owned || before === null || id !== source || !validLease()))) return;
      // Every entry point is a real selection, but refreshing the same target (even after
      // expiry) doesn't re-record it or extend the recent-view tracking lease.
      const manual = source !== id && mode !== 'resume';
      const edge = earlier ? before : null, seq = ++sequence;
      const current = () => live() && sequence === seq && input.value.trim() === id;
      if (source !== id) { release(); clearRows(); }
      source = id; busy = true;
      if (!panes.length) status("pending");
      message(earlier ? t("正在读取更早一页…", "Reading an earlier page…") : "");
      controls();
      let recentLoaded = false;
      try {
        if (!owned) {
          const opened = await ctx.call("reader.open", {serverId: scope.id, narratorId: id, manual});
          const token = opened?.paneHandle;
          if (token !== null && !handle(token)) throw fault();
          const pane = token === null ? null : {id, handle: token};
          if (!current()) { free(pane); return; }
          owned = pane;
          const preview = project(opened.preview, Date.now());
          display(preview, null, null);
          if (readable(preview.status)) ctx.onReaderTarget?.(localOnly ? null : id);
          if (manual && (localOnly || readable(preview.status))) { recentLoaded = true; void loadRecent(); }
          if (preview.status === "lostAccess" || preview.status === "unavailable") { release(); return; }
          if (!owned || localOnly) return;
        }
        const pane = owned, args = argsFor(pane);
        if (earlier) args.beforeSeq = edge;
        const data = await ctx.call(earlier ? "reader.page" : localOnly ? "reader.preview" : "reader.view", args);
        if (!current() || owned !== pane || (earlier && !validLease())) return;
        // Capture on delivery: the user may have scrolled while a page was loading.
        const p = project(data, Date.now());
        display(p, edge, nodes.size ? anchor(list, nodes) : null);
        if (!earlier) ctx.onReaderTarget?.(!localOnly && readable(p.status) ? id : null);
        if (!readable(p.status) && (!localOnly || p.status === "lostAccess" || p.status === "unavailable")) release();
      } catch (e) {
        if (!current()) return;
        conceal("failed"); message(ctx.error(e));
      } finally {
        if (current()) {
          busy = false; controls();
          if (manual && !recentLoaded) void loadRecent();
        }
      }
    }
    function inputChanged() {
      if (!live()) return;
      const id = input.value.trim();
      if (source && source !== id) { source = ""; conceal("idle"); }
      message(id && !narratorId(id) ? t("请输入叙述者 ID，不要输入网址。", "Enter a narrator ID, not a URL.") : "");
      controls();
    }
    function choose(id) {
      if (!live()) return;
      input.value = id; inputChanged();
      return read(id, "latest");
    }
    input.addEventListener("input", inputChanged);
    form.addEventListener("submit", e => e.preventDefault());
    list.addEventListener("copy", e => { if (!validLease()) e.preventDefault(); });
    v.onClose(() => { sequence++; input.value = ""; source = ""; clearRows(); release(); });
    status("idle"); message(""); controls();
    const loadRecent = recentViews(ctx, v, choose);
    const loadStreaming = legacyConsent(ctx, v, stopLiveLabel);
    const notice = ctx.noticeNarrator;
    // Reopening a same-identity reader is not a new manual view. Use a fresh
    // native handle, never retained plaintext, and keep manual tracking unchanged.
    const resume = ctx.resumeNarrator;
    if (!narratorId(notice) && narratorId(resume)) {
      // Restoring an existing native session cannot fall back to saved passwords.
      // A toast may already be revalidating the same scope. Join it without retrying the write.
      const serverId = scope.id;
      const valid = value => value?.authEpoch === scope.authEpoch && typeof value.verified === 'boolean';
      try {
        const first = await ctx.call('service.status', {serverId});
        if (!live() || sequence !== 0) return;
        if (valid(first) && !first.verified) {
          try {
            await ctx.call('nativeRestore', {serverId});
          } catch (e) {
            if (e?.code === 'busy') {
              for (let i = 0; i < 12 && live() && sequence === 0; i++) {
                await new Promise(done => setTimeout(done, 150));
                if (!live() || sequence !== 0) return;
                const current = await ctx.call('service.status', {serverId});
                if (!valid(current) || current.verified) break;
              }
            }
          }
        }
        if (!valid(first)) { v.dispose(); return; }
      } catch { /* The core still enforces display leases, including when offline. */ }
      if (!live() || sequence !== 0) return;
      if (!input.value) input.value = resume;
      if (input.value === resume) await Promise.all([loadRecent(), loadStreaming(), read(resume, 'resume')]);
      else await Promise.all([loadRecent(), loadStreaming()]);
      return;
    }
    await Promise.all([loadRecent(), loadStreaming(), narratorId(notice) ? choose(notice) : null]);
  }

  function usage(data, id) {
    if (!data || data.serverId !== id || typeof data.enabled !== "boolean" || data.nativeReplacement !== false ||
        !(data.current === null || (typeof data.current === "string" && data.current.length > 0)) ||
        typeof data.coverage !== "string" || ![data.items, data.bytes, data.pins, data.globalBlobBytes].every(whole)) throw fault();
    const {enabled, items, bytes, pins, globalBlobBytes} = data;
    const coverage = ["none", "first-screen"].includes(data.coverage) ? data.coverage : "unknown";
    const current = data.current === null ? null : /^[0-9a-f]{64}$/i.test(data.current) ? data.current.slice(0, 12) : true;
    return {enabled, items, bytes, pins, globalBlobBytes, current, coverage, rebuildPending: data.rebuildPending === true};
  }

  function size(n) {
    if (n < 1024) return n + " B";
    const power = Math.min(3, Math.floor(Math.log2(n) / 10));
    return Number((n / (1024 ** power)).toFixed(1)) + " " + ["B", "KiB", "MiB", "GiB"][power];
  }

  async function renderAssets(ctx) {
    const v = surface(ctx);
    if (!v) return;
    const {doc, frame, scope, live} = v, {t} = ctx;
    const reason = blockReason(ctx, v);
    if (reason) { frame.append(node(doc, "p", "empty-state", reason)); return; }
    const title = node(doc, "div", "setting-row"), tag = node(doc, "span", "tag");
    title.append(node(doc, "h2", "section-title", t("公共资源索引", "Public asset index")), tag);
    const facts = node(doc, "dl", "stack"), note = node(doc, "p", "status-note"), actions = node(doc, "div", "actions");
    note.setAttribute("role", "status");
    let data = null, busy = false;
    const refresh = button(doc, t("刷新占用", "Refresh usage"), "refresh-cw", () => run("usage"));
    const clear = button(doc, t("清除此 NF 的公共索引", "Clear this server index"), "trash-2", () => run("clear"));
    const gc = button(doc, t("回收未引用资源", "Reclaim unused assets"), "hard-drive", () => run("gc"));
    actions.append(refresh, clear, gc);
    frame.append(title, facts, node(doc, "p", "subtle", t("公共资源与原站浏览器数据分开保存。清理不会删除登录状态、站点数据或私有消息。", "Public assets are separate from the site profile. Clearing them keeps logins, site data and private messages.")), actions, note);
    function controls() {
      refresh.disabled = busy; gc.disabled = busy || !data;
      clear.disabled = busy || !data || (!data.current && !data.rebuildPending);
      facts.setAttribute("aria-busy", String(busy));
    }
    function fact(label, value) {
      const pair = node(doc, "div", "setting-row");
      pair.append(node(doc, "dt", "setting-info", label), node(doc, "dd", "", value));
      return pair;
    }
    function draw(d) {
      data = d;
      tag.textContent = d.enabled ? t("索引已启用", "Index enabled") : t("索引已停用", "Index disabled");
      const current = d.current === null ? t("尚无已发布版本", "No published version") :
        (d.current === true ? t("已有已发布版本", "Published version present") : d.current);
      const cover = d.coverage === "first-screen" && d.current ? t("仅首屏；其他路由未确认覆盖", "First screen only; other routes not verified") :
        d.coverage === "none" ? t("未覆盖", "No coverage") : t("覆盖范围未确认", "Coverage unverified");
      facts.replaceChildren(
        fact(t("当前版本", "Current version"), current),
        fact(t("本实例当前索引", "Current server index"), t(d.items + " 项，", d.items + " items, ") + size(d.bytes)),
        fact(t("窗格引用", "Pane references"), String(d.pins)),
        fact(t("全局共享占用（去重后）", "Shared storage across servers (deduplicated)"), size(d.globalBlobBytes)),
        fact(t("路由覆盖", "Route coverage"), cover),
        fact(t("原生资源替换", "Native asset replacement"), t("未启用；原站仍提供资源", "Not enabled; the original site serves its assets"))
      );
      if (d.rebuildPending === true) facts.append(fact(t("旧版重建记录", "Legacy rebuild record"), t("未执行，可清理", "Not executed; can be cleared")));
    }
    async function run(action) {
      if (!live() || busy || (action !== "usage" && !data)) return;
      busy = true; controls();
      const args = {serverId: scope.id};
      try {
        if (action === "clear" || action === "gc") {
          const answer = action === "clear" ? await ctx.confirm("清除此 NF 的公共资源索引？已有窗格引用的版本会保留，登录和私有消息不变。", "Clear this server’s public index? Versions held by panes, logins and private messages stay intact.") :
            await ctx.confirm("回收全机未被任何实例或窗格引用的公共资源？各站点数据与登录保持不变。", "Reclaim public assets unused by any server or pane? Site data and logins stay intact.");
          if (!live() || answer !== true) return;
        }
        note.className = "status-note";
        note.textContent = action === "usage" ? t("正在读取占用…", "Reading usage…") : t("正在处理…", "Working…");
        let result = await ctx.call("assets." + action, args);
        if (!live()) return;
        // The real GC returns counts for the shared store, not per-server usage.
        if (action === "gc" && result?.serverId === undefined) {
          if (!result || typeof result.more !== "boolean" || ![result.deletedEntries, result.deletedBlobs, result.reclaimedBytes].every(whole)) throw fault();
          result = await ctx.call("assets.usage", args);
          if (!live()) return;
        }
        draw(usage(result, scope.id));
        const success = {usage: ["", ""], clear: ["已清除此 NF 的公共索引。", "This server’s public index was cleared."],
          gc: ["本轮回收已结束。仍被引用的资源保留。", "This collection pass finished. Referenced assets were retained."]};
        note.textContent = t(...success[action]);
      } catch (e) {
        if (!live()) return;
        data = null; facts.replaceChildren(); tag.textContent = t("未确认", "Unverified");
        note.className = "error"; note.textContent = ctx.error(e);
      } finally { if (live()) { busy = false; controls(); } }
    }
    await run("usage");
  }

  // Reader and asset bodies are mounted by the same manager navigation.
  globalThis.NFReader = Object.freeze({renderReader, renderAssets});
})();
