"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
require("../policy.js");
const { renderSettings, renderInbox } = globalThis.NFPolicy;

// Text-only DOM with parentage, focus and async event dispatch; no renderer package or native host.
class Element {
  constructor(doc, tag) {
    this.ownerDocument = doc;
    this.tagName = tag.toUpperCase();
    this.parentNode = null;
    this.children = [];
    this.listeners = new Map();
    this.attributes = new Map();
    this.text = this.value = "";
    this.open = this.disabled = false;
  }
  set innerHTML(_) { assert.fail("markup injection is not a rendering API"); }
  set style(_) { assert.fail("no inline style"); }
  set textContent(text) { this.replaceChildren(); this.text = String(text); }
  get textContent() { return this.text + this.children.map(c => c.textContent).join(""); }
  append(...children) {
    for (const c of children) { c.remove(); c.parentNode = this; this.children.push(c); }
  }
  replaceChildren(...children) {
    for (const c of this.children) c.parentNode = null;
    this.children = [];
    this.text = "";
    this.append(...children);
  }
  remove() {
    if (this.parentNode) this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1);
    this.parentNode = null;
  }
  contains(el) { return this === el || this.children.some(c => c.contains(el)); }
  setAttribute(k, v) { this.attributes.set(k, String(v)); }
  getAttribute(k) { return this.attributes.get(k); }
  addEventListener(type, fn) { this.listeners.set(type, [...(this.listeners.get(type) || []), fn]); }
  focus() { this.ownerDocument.activeElement = this; }
  async fire(type) {
    if (type === "click" && this.disabled) return;
    await Promise.all((this.listeners.get(type) || []).map(fn => fn({ target: this })));
  }
}
const all = root => [root, ...root.children.flatMap(all)];
function element(root, tag, label) {
  const result = all(root).find(el => el.tagName === tag && (label === undefined || el.textContent === label || el.getAttribute("aria-label") === label));
  assert.ok(result, `missing ${tag} ${label ?? ""}`);
  return result;
}
async function edit(h, label) {
  let b=btns(h.root).find(node=>node.getAttribute('aria-label')===`Edit ${label}`);
  if (!b) {
    for (const category of btns(h.root).filter(node=>node.getAttribute('data-setting-category'))) {
      await btns(h.root).find(node=>node.getAttribute('data-setting-category')===category.getAttribute('data-setting-category')).fire('click');
      b=btns(h.root).find(node=>node.getAttribute('aria-label')===`Edit ${label}`);
      if (b) break;
    }
  }
  assert.ok(b,`missing setting ${label}`);
  let parent=b.parentNode;
  while (parent&&parent.tagName!=="DETAILS") parent=parent.parentNode;
  if (parent) parent.open=true;
  await b.fire("click");
  return element(h.root,"SELECT",label);
}
async function option(h, label, value) {
  const select = await edit(h, label);
  select.value = value;
  await select.fire("change");
}
async function save(h) { await element(h.root, "BUTTON", "Save").fire("click"); }
const btns = root => all(root).filter(el => el.tagName === "BUTTON");
const pending = () => { let resolve; const promise = new Promise(r => { resolve = r; }); return { resolve, promise }; };
const a = { id: "a".repeat(32), name: "Work NF", url: "https://host.invalid/office/", userId: "owner", authEpoch: 4 };
const b = { id: "b".repeat(32), name: "Home NF", url: "https://host.invalid/home/", userId: "reader", authEpoch: 6 };
const sid = s => ({ scope: "server", serverId: s.id });
const globalScope = { scope: "global" };
const row = (value, rest = {}) => ({ value, parentValue: value, override: null, source: "builtin", scope: "both", active: true, blockedReasons: [], type: "boolean", ...rest });
const deviceRow = (v, rest = {}) => row(v, { scope: "globalOnly", ...rest });
const choice = (v, options, rest = {}) => deviceRow(v, { type: "choice", choices: options, ...rest });
const integer = (v, min, max, rest = {}) => deviceRow(v, { type: "integer", min, max, ...rest });
const model = (s, revision, settings, blockedReasons = []) => ({ scope: s ? "server" : "global", serverId: s?.id ?? null, revision, settings, blockedReasons });
const themes = ["system", "light", "dark"];
const deviceRows = () => ({ language: choice("system", ["system", "zh-CN", "en"]), theme: choice("system", themes), reduceMotion: deviceRow(false), shortcutMode: choice("standard", ["standard", "disabled"]), restoreLayout: deviceRow(true), maxPanes: integer(6, 1, 6) });
function fixture(responses = [], props = {}) {
  const doc = { createElement(tag) { return new Element(this, tag); } };
  const root = doc.createElement("main");
  const title = doc.createElement("h1");
  title.textContent = "Manager header";
  root.append(title);
  const calls = [], notifications = [], appearance = [], confirmations = [], opens = [];
  const ctx = { root, native: true, server: a, t: (_, en) => en, current: () => true,
    call: async (op, args) => {
      calls.push([op, structuredClone(args)]);
      assert.ok(responses.length, `unexpected ${op}`);
      const response = responses.shift();
      if (response instanceof Error) throw response;
      return response;
    },
    notify: (...v) => notifications.push(v), onAppearance: v => appearance.push(v),
    confirm: async (...v) => { confirmations.push(v); return true; },
    openOriginal: async (...v) => { opens.push(v); },
    error: e => e?.code === "invalidCoreReply" ? "Invalid native response" : "Host unavailable", ...props };
  return { ctx, root, calls, notifications, appearance, confirmations, opens };
}

test("classic script exports only the views; no native host means no IPC or invented state", async () => {
  assert.deepEqual(Object.keys(globalThis.NFPolicy).sort(), ["renderInbox", "renderSettings"]);
  const h = fixture([], { native: false, server: null, t: zh => zh });
  await renderSettings(h.ctx);
  assert.match(h.root.textContent, /未连接原生宿主/);
  await renderInbox(h.ctx);
  assert.equal(h.root.children.length, 2);
  assert.equal(h.root.children[0].textContent, "Manager header");
  assert.doesNotMatch(h.root.textContent, /尚无已确认|已锁定/);
  assert.equal(btns(h.root).length, 0);
  assert.deepEqual(h.calls, []);
});

test('the desktop catalogue places every current native policy key in exactly one category', async () => {
  const {readFileSync}=require('node:fs'), path=require('node:path');
  const rust=readFileSync(path.resolve(__dirname,'../../../crates/policy/src/settings.rs'),'utf8');
  const defs=rust.match(/const DEFS: &\[Def\] = &\[([\s\S]+?)\];/)[1];
  const keys=[...defs.matchAll(/\b(global|both|cap)\(\s*"([A-Za-z]+)"/g)];
  const rows=Object.fromEntries(keys.map(([,scope,key])=>[key,row(false,{scope:scope==='global'?'globalOnly':'both'})]));
  const h=fixture([model(null,1,rows)],{server:null});
  await renderSettings(h.ctx);
  const categories=btns(h.root).map(n=>n.getAttribute('data-setting-category')).filter(Boolean);
  assert.deepEqual(categories,['appearance','network','workspace','webLoading','sync','notifications','storage','account','about']);
  const placed=[];
  for(const category of categories) {
    await btns(h.root).find(n=>n.getAttribute('data-setting-category')===category).fire('click');
    placed.push(...all(h.root).map(n=>n.getAttribute('data-setting-key')).filter(Boolean));
  }
  assert.deepEqual(placed.sort(),Object.keys(rows).sort());
});

test('search stays in the selected scope and proxy is read only on entering its category', async () => {
  const previous=globalThis.NFNetwork, reads=[];
  globalThis.NFNetwork={renderNetwork:async ctx=>{ reads.push(ctx); }};
  try {
    const h=fixture([model(null,1,{theme:choice('system',themes),background:row(false)})],{server:null});
    await renderSettings(h.ctx);
    const search=all(h.root).find(n=>n.type==='search');
    search.value='SOCKS5';await search.fire('input');
    assert.equal(reads.length,0);
    const matches=btns(h.root).filter(n=>n.getAttribute('data-setting-category'));
    assert.deepEqual(matches.map(n=>n.getAttribute('data-setting-category')),['network']);
    await matches[0].fire('click');
    assert.equal(reads.length,1);
    search.value='background';await search.fire('input');
    assert.equal(reads[0].current(),false);
    const single=fixture([model(a,1,{theme:choice('system',themes),background:row(false),restoreSelected:deviceRow(false)})]);
    await renderSettings(single.ctx);
    const searchOne=all(single.root).find(n=>n.type==='search');
    searchOne.value='SOCKS5';await searchOne.fire('input');
    assert.ok(!btns(single.root).some(n=>n.getAttribute('data-setting-category')));
    assert.equal(reads.length,1);
  } finally { globalThis.NFNetwork=previous; }
});

test("an explicit false differs from inheritance even when the effective value is already false", async () => {
  const initial = row(false, { source: "global", active: false, blockedReasons: ["backgroundOff"] });
  const rows = { messages: initial, theme: deviceRow("dark"), allowApprove: row(false) };
  const h = fixture([model(a, 6, rows, ["backgroundOff"]), model(a, 7, { ...rows, messages: { ...initial, override: false, source: "server" } }), model(a, 8, rows)]);
  await renderSettings(h.ctx);
  assert.match(h.root.textContent, /Device default/);
  assert.match(h.root.textContent, /Background sync is off/);
  assert.doesNotMatch(h.root.textContent, /Theme/);
  await option(h, "Narrator messages", "false");
  await save(h);
  assert.match(h.root.textContent, /Server override/);
  const select = await edit(h, "Narrator messages");
  assert.equal(select.value, "false");
  assert.match(select.textContent, /Inherit device value: Off/);
  select.value = "";
  await select.fire("change");
  await save(h);
  assert.deepEqual(h.calls, [["policy.get", sid(a)], ["policy.set", { ...sid(a), expectedRevision: 6, patch: { messages: false } }], ["policy.set", { ...sid(a), expectedRevision: 7, patch: { messages: null } }]]);
  assert.deepEqual(h.appearance, []);
  assert.equal(h.confirmations.length, 0);
});

test("automatic narrator discovery is editable separately from disabled background and message sync", async () => {
  const rows={background:row(false),messages:row(false),autoFollowActive:row(true)};
  const changed={...rows,autoFollowActive:row(false,{parentValue:true,override:false,source:"server"})};
  const h=fixture([model(a,3,rows),model(a,4,changed)]);
  await renderSettings(h.ctx);
  assert.match(h.root.textContent,/Controls automatic discovery of active narrators/);
  const control=await edit(h,"Automatically follow active narrators");
  assert.match(control.textContent,/Inherit device value: On/);
  control.value="false";await control.fire("change");await save(h);
  assert.deepEqual(h.calls,[["policy.get",sid(a)],["policy.set",{...sid(a),expectedRevision:3,patch:{autoFollowActive:false}}]]);
});

test("scope quotas distinguish the saved and effective limits and send zero as an integer", async () => {
  const q = row(8, { parentValue: 8, override: 16, source: "server", blockedReasons: ["globalCeiling"], type: "integer", min: 0, max: 8 });
  const h = fixture([model(a, 0, { messageBudgetMiB: q }), model(a, 1, { messageBudgetMiB: { ...q, value: 0, override: 0, blockedReasons: [] } })]);
  await renderSettings(h.ctx);
  assert.match(h.root.textContent, /Saved override: 16/);
  assert.match(h.root.textContent, /Limited by the device ceiling/);
  await edit(h, "Message limit per server (MiB)");
  const input = all(h.root).find(n=>n.tagName==="INPUT"&&n.type!=="search");
  assert.equal(input.max, "8");
  for (const bad of ["", "-1", "7.5", "1e0", "9", "Infinity"]) {
    input.value = bad;
    await input.fire("input");
    assert.equal(element(h.root, "BUTTON", "Save").disabled, true);
  }
  input.value = "0";
  await input.fire("input");
  await save(h);
  assert.deepEqual(h.calls[1], ["policy.set", { ...sid(a), expectedRevision: 0, patch: { messageBudgetMiB: 0 } }]);
});

test("global success delivers the actual six appearance values, omitting serverId and defaults on write", async () => {
  const next = { ...deviceRows(), theme: choice("dark", themes, { override: "dark", source: "global", parentValue: "system" }) };
  const h = fixture([model(null, 0, deviceRows()), model(null, 1, next)], { server: null });
  await renderSettings(h.ctx);
  assert.deepEqual(h.appearance, []);
  await option(h, "Theme", "dark");
  assert.deepEqual(h.appearance, []);
  await save(h);
  assert.deepEqual(h.calls, [["policy.get", globalScope], ["policy.set", { scope: "global", expectedRevision: 0, patch: { theme: "dark" } }]]);
  assert.deepEqual(h.appearance, [{ theme: "dark", language: "system", reduceMotion: false, restoreLayout: true, maxPanes: 6, shortcutMode: "standard" }]);
  assert.equal(h.notifications.length, 1);
});

test("web page loading edits and defaults are device-only and independent of alerts", async () => {
  const modes = ["off", "current", "all"];
  const rows = { preloadWebPage: deviceRow(false), backgroundWebRendering: choice("off", modes), sound: row(true) };
  const preloaded = { ...rows, preloadWebPage: deviceRow(true, { override: true, source: "global", parentValue: false }) };
  const rendering = { ...preloaded, backgroundWebRendering: choice("current", modes, { override: "current", source: "global", parentValue: "off" }) };
  const h = fixture([model(null, 0, rows), model(null, 1, preloaded), model(null, 2, rendering)], { server: null });
  await renderSettings(h.ctx);
  const category = btns(h.root).find(el => el.getAttribute("data-setting-category") === "webLoading");
  assert.ok(category);
  await category.fire("click");
  const group = element(h.root, "H2", "Web page loading").parentNode;
  assert.match(group.textContent, /without enabling notifications or audio/);
  assert.equal(all(group).filter(el => el.textContent === "Effective value: Off").length, 2);
  await option(h, "Preload web pages", "true");
  await save(h);
  const select = await edit(h, "Background rendering");
  assert.deepEqual(select.children.map(el => [el.value, el.textContent]), [
    ["", "Use built-in value: Off"], ["off", "Off"], ["current", "Current page only"], ["all", "All open pages"]
  ]);
  select.value = "current";
  await select.fire("change");
  await save(h);
  assert.deepEqual(h.calls, [
    ["policy.get", globalScope],
    ["policy.set", { ...globalScope, expectedRevision: 0, patch: { preloadWebPage: true } }],
    ["policy.set", { ...globalScope, expectedRevision: 1, patch: { backgroundWebRendering: "current" } }]
  ]);
  const server = fixture([model(a, 2, rows)]);
  await renderSettings(server.ctx);
  assert.doesNotMatch(server.root.textContent, /Web page loading|Preload web pages|Background rendering/);
  assert.match(server.root.textContent, /Notification sound/);
});
test("platform pane cap and quiet-hours minute conversion follow the native values", async () => {
  const rows = { maxPanes: integer(2, 1, 2), quietStart: integer(1320, 0, 1439) };
  const h = fixture([model(null, 0, rows), model(null, 1, { ...rows, quietStart: integer(10, 0, 1439, { parentValue: 1320, override: 10, source: "global" }) })], { server: null });
  await renderSettings(h.ctx);
  await edit(h, "Live pane limit");
  assert.equal(all(h.root).find(n=>n.tagName==="INPUT"&&n.type!=="search").max, "2");
  await element(h.root, "BUTTON", "Cancel").fire("click");
  await option(h, "Quiet hours start", "custom");
  const input = all(h.root).find(n=>n.tagName==="INPUT"&&n.type!=="search");
  assert.equal(input.type, "time");
  assert.equal(input.value, "22:00");
  input.value = "00:10";
  await input.fire("input");
  await save(h);
  assert.deepEqual(h.calls[1], ["policy.set", { scope: "global", expectedRevision: 0, patch: { quietStart: 10 } }]);
});

test("stale revision blocks all further writes; reload is an explicit read only", async () => {
  const conflict = Object.assign(new Error("untrusted wording"), { code: "revisionConflict" });
  const h = fixture([model(a, 3, { background: row(false) }), conflict, model(a, 12, { background: row(true, { source: "global" }) })]);
  await renderSettings(h.ctx);
  await option(h, "Allow background sync", "true");
  const oldSave = element(h.root, "BUTTON", "Save");
  await oldSave.fire("click");
  await oldSave.fire("click");
  assert.match(h.root.textContent, /Settings changed elsewhere/);
  assert.doesNotMatch(h.root.textContent, /untrusted wording/);
  assert.deepEqual(h.calls.map(x => x[0]), ["policy.get", "policy.set"]);
  await element(h.root, "BUTTON", "Reload settings").fire("click");
  assert.deepEqual(h.calls.map(x => x[0]), ["policy.get", "policy.set", "policy.get"]);
  assert.match(h.root.textContent, /Device default/);
  assert.match(h.root.textContent, /Unsaved: On/);
  assert.ok(element(h.root,'BUTTON','Apply this draft'));
  assert.equal(h.notifications.length, 0);
});

test("reset names just this scope and its affected overrides; cancel never writes", async () => {
  const rows = { messages: row(false, { override: false, source: "server" }), git: row(false) };
  const h = fixture([model(a, 9, rows), model(a, 10, { ...rows, messages: row(false) })]);
  await renderSettings(h.ctx);
  const reset = element(h.root, "BUTTON", "Reset server overrides");
  h.ctx.confirm = async (...args) => { h.confirmations.push(args); return false; };
  await reset.fire("click");
  assert.equal(h.calls.length, 1);
  assert.match(h.confirmations[0][1], /Work NF/);
  assert.match(h.confirmations[0][1], /Narrator messages/);
  assert.match(h.confirmations[0][1], /Credentials, site data, caches/);
  assert.doesNotMatch(h.confirmations[0][1], /Git summaries|Home NF/);
  h.ctx.confirm = async () => true;
  await reset.fire("click"); // A replaced control cannot dispatch a settings write.
  assert.equal(h.calls.length, 1);
  await element(h.root, "BUTTON", "Reset server overrides").fire("click");
  assert.deepEqual(h.calls[1], ["policy.reset", { ...sid(a), expectedRevision: 9 }]);
  assert.equal(element(h.root, "BUTTON", "Reset server overrides").disabled, true);
});

test("a late read from A cannot replace B; a stale reset dialog cannot write", async () => {
  const late = pending();
  const h = fixture([late.promise, model(b, 2, { messages: row(false, { source: "server", override: false }) })]);
  const first = renderSettings(h.ctx);
  const dialog = pending();
  const cb = { ...h.ctx, server: b, confirm: () => dialog.promise };
  await renderSettings(cb);
  late.resolve(model(a, 1, { messages: row(true) }));
  await first;
  assert.match(h.root.textContent, /Home NF/);
  assert.doesNotMatch(h.root.textContent, /Work NF/);
  const waiting = element(h.root, "BUTTON", "Reset server overrides").fire("click");
  await renderInbox({ ...cb, server: null });
  dialog.resolve(true);
  await waiting;
  assert.deepEqual(h.calls, [["policy.get", sid(a)], ["policy.get", sid(b)]]);
});

test("a global write that completes after navigation cannot announce or change appearance", async () => {
  const late = pending();
  let current = true;
  const h = fixture([model(null, 5, deviceRows()), late.promise], { server: null, current: () => current });
  await renderSettings(h.ctx);
  await option(h, "Theme", "dark");
  const write = save(h);
  current = false;
  late.resolve(model(null, 6, deviceRows()));
  await write;
  assert.deepEqual(h.appearance, []);
  assert.deepEqual(h.notifications, []);
});

test("mismatched and malformed snapshots cannot be edited; unrecognized fields cannot be reset", async () => {
  for (const invalid of [model(b, 2, { messages: row(true) }), model(a, 1.5, { messages: row(true) }), model(a, 2, { messages: row("secret-marker") })]) {
    const h = fixture([invalid]);
    await renderSettings(h.ctx);
    assert.match(h.root.textContent, /Invalid native response/);
    assert.doesNotMatch(h.root.textContent, /secret-marker/);
    assert.equal(btns(h.root).some(n => n.textContent === "Edit"), false);
  }
  const h = fixture([model(a, 2, { mystery: "sensitive-ignored", messages: row(false, { override: false, source: "server" }) })]);
  await renderSettings(h.ctx);
  assert.doesNotMatch(h.root.textContent, /sensitive-ignored/);
  assert.equal(element(h.root, "BUTTON", "Reset server overrides").disabled, true);
});

const aid = "1".repeat(32), other = "2".repeat(32);
const entry = { kind: "waiting", actionId: aid, read: false, resolved: false };
const list = (...items) => ({ items, locked: false, truncated: false });
const verified = { actionId: aid, serverId: a.id, authEpoch: a.authEpoch, kind: "waiting", status: "revalidate" };

test("preference off is not a hardware restriction; no native type or range means no editing", async () => {
  const ok = fixture([model(null, 3, { reduceMotion: deviceRow(false, { active: false }), theme: choice("system", ["system", "light"]) })], { server: null });
  await renderSettings(ok.ctx);
  assert.doesNotMatch(ok.root.textContent, /Restricted/);
  const select = await edit(ok, "Theme");
  assert.deepEqual(select.children.map(o => o.value), ["", "system", "light"]);
  for (const invalid of [row(true, { type: undefined }), integer(1, 0, undefined), integer(2, 4, 1)]) {
    const h = fixture([model(null, 9, { maxPanes: invalid })], { server: null });
    await renderSettings(h.ctx);
    assert.match(h.root.textContent, /Invalid native response/);
    assert.ok(element(h.root,"BUTTON","Reload settings"));
    assert.ok(btns(h.root).every(n=>!n.getAttribute('aria-label')?.startsWith('Edit ')));
  }
});

test("an unlocked list cannot display private entries if local server identity is absent", async () => {
  for (const missing of [{ userId: null }, { authEpoch: 0 }, { selected: false }]) {
    const h = fixture([list(entry)], { server: { ...a, ...missing } });
    await renderInbox(h.ctx);
    assert.match(h.root.textContent, /identity could not be matched/);
    assert.doesNotMatch(h.root.textContent, /Waiting alert|Unread/);
    assert.equal(h.calls.length, 1);
  }
});

test("a locked or malformed inbox never renders rows or an empty-success message", async () => {
  for (const result of [{ items: [entry] }, { locked: true, items: [entry] }, list({ ...entry, actionId: "https://bad.invalid/private" }), list(entry, entry)]) {
    const h = fixture([result]);
    await renderInbox(h.ctx);
    assert.doesNotMatch(h.root.textContent, /Waiting alert|No confirmed alerts|bad.invalid/);
    assert.match(h.root.textContent, /Inbox locked|Invalid native response/);
    assert.deepEqual(h.calls, [["inbox.list", { serverId: a.id }]]);
  }
  const empty = fixture([list()]);
  await renderInbox(empty.ctx);
  assert.match(empty.root.textContent, /No confirmed alerts/);
});

test("view requests only a local action ID; it cannot mark read, approve, claim delivery or open a target", async () => {
  const summary = { ...list({ ...entry, presentationClaimed: true, writeState: "uncertain", secret: "private-body" }, { ...entry, kind: "chat", actionId: other, read: false, resolved: true }), truncated: true };
  const h = fixture([summary, { ...verified, challengeId: "challenge-do-not-display", token: "credential-do-not-send", targetUrl: "https://wrong.invalid/" }]);
  await renderInbox(h.ctx);
  assert.match(h.root.textContent, /Not marked resolved/);
  assert.match(h.root.textContent, /Resolved history/);
  assert.match(h.root.textContent, /receipt is unconfirmed/);
  assert.match(h.root.textContent, /older entries are not listed/);
  assert.match(h.root.textContent, /Unread/);
  assert.doesNotMatch(h.root.textContent, /private-body|delivered|1{32}/i);
  await element(h.root, "BUTTON", "View Waiting alert").fire("click");
  assert.deepEqual(h.opens, []);
  assert.match(h.root.textContent, /still needs an online check/);
  assert.doesNotMatch(h.root.textContent, /challenge-do-not-display|credential-do-not-send|wrong.invalid|Approve|Mark read|Denied/);
  await element(h.root, "BUTTON", "Open original site").fire("click");
  assert.deepEqual(h.opens, [[]]);
  assert.deepEqual(h.calls, [["inbox.list", { serverId: a.id }], ["inbox.view", { actionId: aid }]]);
  assert.deepEqual(h.confirmations, []);
});

test("disabled, unexpected, mismatched and stale actions all fail closed without retry", async () => {
  for (const response of [{ status: "disabled", refresh: true }, { ...verified, status: "open" }, { ...verified, actionId: undefined }, { ...verified, kind: undefined }, { ...verified, authEpoch: a.authEpoch + 1 }, { ...verified, serverId: b.id }, { ...verified, kind: "chat" }, { ...verified, actionId: other }]) {
    const h = fixture([list(entry), response]);
    await renderInbox(h.ctx);
    await element(h.root, "BUTTON", "View Waiting alert").fire("click");
    assert.doesNotMatch(h.root.textContent, /Open original site|Waiting alert/);
    assert.deepEqual(h.opens, []);
    assert.equal(h.calls.length, 2);
  }
});

test("a late view or detached click cannot disclose an old identity or invoke the host", async () => {
  const late = pending();
  const h = fixture([list(entry), late.promise]);
  await renderInbox(h.ctx);
  const check = element(h.root, "BUTTON", "View Waiting alert");
  const wait = check.fire("click");
  await renderInbox({ ...h.ctx, native: false, server: b });
  late.resolve(verified);
  await wait;
  await check.fire("click");
  assert.doesNotMatch(h.root.textContent, /Open original site|Waiting alert/);
  assert.equal(h.calls.length, 2);
});

test("only the mapper is used for host errors; old rows do not survive a failed refresh", async () => {
  const err = Object.assign(new Error("raw-private-host-message"), { code: "offline" });
  const h = fixture([list(entry), err]);
  await renderInbox(h.ctx);
  await element(h.root, "BUTTON", "Refresh inbox").fire("click");
  assert.match(h.root.textContent, /Host unavailable/);
  assert.doesNotMatch(h.root.textContent, /raw-private-host-message|Waiting alert|Unread/);
  assert.equal(h.calls.length, 2);
});

require('../shortcuts.js');
function currentSaveFixture(responses, props = {}) {
  let command = null;
  const h = fixture(responses, {...props,registerSave:value => {command=value;}});
  return {...h,saveCommand:() => command};
}
test('current editor save hook uses the same scoped revision write once and retires immediately', async () => {
  const original = row(false), changed = {...original,value:true,override:true,source:'server'};
  const h = currentSaveFixture([model(a,6,{background:original}),model(a,7,{background:changed})]);
  await renderSettings(h.ctx); assert.equal(h.saveCommand(), null);
  await option(h, 'Allow background sync', 'true');
  const command = h.saveCommand(); assert.ok(command && h.root.contains(command.owner));
  const saving = command.save(); assert.equal(h.saveCommand(), null);
  assert.equal(command.save(), false); await saving;
  assert.deepEqual(h.calls, [['policy.get',sid(a)],['policy.set',{...sid(a),expectedRevision:6,patch:{background:true}}]]);
  assert.equal(h.saveCommand(), null); assert.equal(h.notifications.length, 1);
});
test('save hook preserves numeric validation and never writes unchanged or invalid drafts', async () => {
  const original = integer(6,1,6), changed = {...original,value:2,override:2,source:'global'};
  const h = currentSaveFixture([model(null,0,{maxPanes:original}),model(null,1,{maxPanes:changed})], {server:null});
  await renderSettings(h.ctx); const select = await edit(h, 'Live pane limit');
  assert.equal(h.saveCommand().save(), false); assert.equal(h.calls.length, 1);
  select.value='custom'; await select.fire('change');
  const input = all(h.root).find(element => element.tagName==='INPUT' && element.type==='number');
  assert.ok(input); input.value='0'; await input.fire('input');
  assert.equal(h.saveCommand().save(), false); assert.equal(h.calls.length, 1);
  input.value='2'; await input.fire('input'); await h.saveCommand().save();
  assert.deepEqual(h.calls, [['policy.get',globalScope],['policy.set',{...globalScope,expectedRevision:0,patch:{maxPanes:2}}]]);
});
test('old save hooks cannot reach a replaced server scope or a cancelled editor', async () => {
  const h = currentSaveFixture([model(a,1,{background:row(false)}),model(b,3,{background:row(false)})]);
  await renderSettings(h.ctx); await option(h,'Allow background sync','true');
  const old = h.saveCommand(); await renderSettings({...h.ctx,server:b});
  assert.equal(old.save(), false); assert.equal(h.saveCommand(), null);
  await option(h,'Allow background sync','true'); const cancelled = h.saveCommand();
  await element(h.root,'BUTTON','Cancel').fire('click');
  assert.equal(cancelled.save(), false); assert.equal(h.saveCommand(), null);
  assert.deepEqual(h.calls, [['policy.get',sid(a)],['policy.get',sid(b)]]);
});
test('revision conflict clears keyboard save and never retries the retired callback', async () => {
  const conflict = Object.assign(new Error('untrusted wording'),{code:'revisionConflict'});
  const h = currentSaveFixture([model(a,2,{background:row(false)}),conflict]);
  await renderSettings(h.ctx); await option(h,'Allow background sync','true'); const command=h.saveCommand();
  await command.save(); assert.equal(h.saveCommand(),null); assert.equal(command.save(),false);
  assert.equal(h.calls.length,2); assert.match(h.root.textContent,/Settings changed elsewhere/);
});
test('shortcut recorder has no general save hook even with a writable shortcut row', async () => {
  const shortcut = row('Ctrl+S',{type:'shortcut'});
  const h = currentSaveFixture([model(a,1,{keySave:shortcut})]);
  await renderSettings(h.ctx);
  await element(h.root,'BUTTON','Edit Save settings').fire('click');
  assert.equal(h.saveCommand(),null); assert.ok(element(h.root,'BUTTON','Save'));
  assert.equal(h.calls.length,1);
});
test('preview settings never register a writable keyboard save or request a policy', async () => {
  const h = currentSaveFixture([], {native:false,server:null});
  await renderSettings(h.ctx); assert.equal(h.saveCommand(),null); assert.deepEqual(h.calls,[]);
});
