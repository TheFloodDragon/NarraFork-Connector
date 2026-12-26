package dev.narrafork.connector

import org.json.JSONObject

/** Injected at document-start in the exact server origin. Native still checks top-frame,
 * mount, profile, document challenge and a native gesture; none of these messages grant IO. */
internal object WebDocumentScript {
    fun source(mount: String) = "($bootstrap)(${JSONObject.quote(mount)});"

    private val bootstrap = """function(mount) {
"use strict";
if (window !== window.top || typeof NarraForkHost !== "object" || typeof NarraForkSession !== "object") return;
const root = new URL(mount), prefix = root.pathname.replace(/\/$/, "") + "/";
if (location.origin !== root.origin || !(location.pathname === prefix.slice(0, -1) || location.pathname.startsWith(prefix))) return;
const bytes = new Uint8Array(16); crypto.getRandomValues(bytes);
const documentId = Array.from(bytes, v => v.toString(16).padStart(2, "0")).join("");
const MAX = 64 * 1024 * 1024, CHUNK = 32768;
const blobs = new Map();
let retained = 0, nonce = null, ready = false, transfer = null, lastToken = undefined, lastState = null, revision = 0, sessionPending = false;
const dropTransfer = () => { if (transfer?.timer) clearTimeout(transfer.timer); transfer = null; };
function armTransfer(active, delay = 45_000) {
  if (active.timer) clearTimeout(active.timer);
  active.timer = setTimeout(() => {
    if (transfer === active) { send("abort", {id: active.id}); dropTransfer(); }
  }, delay);
}
const post = NarraForkHost.postMessage.bind(NarraForkHost);
const secretPost = NarraForkSession.postMessage.bind(NarraForkSession);
function send(op, fields = {}) {
  if (!nonce) return false;
  post(JSON.stringify({v: 1, op, document: documentId, nonce, ...fields}));
  return true;
}
function snapshot() {
  try {
    const value = localStorage.getItem("narrafork_token");
    if (value === null || value === "") return {state: "absent", value: null};
    return typeof value === "string" && value.length <= 4096 && /^nfs_[A-Za-z0-9_-]+$/.test(value)
      ? {state: "present", value} : {state: "failed", value: null};
  } catch { return {state: "failed", value: null}; }
}
function changed(force = false) {
  if (!ready) return snapshot();
  const current = snapshot();
  if (current.state !== lastState || current.value !== lastToken) {
    lastState = current.state; lastToken = current.value; revision++;
    send("sessionChanged", {state: current.state, revision});
  } else if (force) send("sessionChanged", {state: current.state, revision});
  return current;
}
Object.defineProperty(window, "__nfHostDocumentReady", {value: function(challenge) {
  if (typeof challenge !== "string" || !/^[a-f0-9]{32}$/.test(challenge)) return;
  if (challenge !== nonce) { ready = false; nonce = challenge; dropTransfer(); lastToken = undefined; lastState = null; revision = 0; }
  send("hello");
}, configurable: false, writable: false});
const setItem = Storage.prototype.setItem;
Storage.prototype.setItem = function(key, value) {
  const result = setItem.apply(this, arguments);
  try { if (this === localStorage && key === "narrafork_token") queueMicrotask(changed); } catch {}
  return result;
};
const removeItem = Storage.prototype.removeItem, clearStorage = Storage.prototype.clear;
Storage.prototype.removeItem = function(key) {
  const result = removeItem.apply(this, arguments);
  try { if (this === localStorage && key === "narrafork_token") queueMicrotask(changed); } catch {}
  return result;
};
Storage.prototype.clear = function() {
  const watched = this === localStorage && this.getItem("narrafork_token") !== null;
  const result = clearStorage.apply(this, arguments);
  if (watched) queueMicrotask(changed);
  return result;
};
addEventListener("storage", event => { if (event.key === "narrafork_token" || event.key === null) changed(); });
addEventListener("pageshow", () => changed(true));
const observer = setInterval(() => { if (ready) changed(); }, 500);
const createObjectURL = URL.createObjectURL.bind(URL), revokeObjectURL = URL.revokeObjectURL.bind(URL);
URL.createObjectURL = function(blob) {
  const url = createObjectURL(blob);
  if (blob instanceof Blob && blob.size <= MAX && blobs.size < 16 && retained + blob.size <= MAX) {
    blobs.set(url, blob); retained += blob.size;
  }
  return url;
};
URL.revokeObjectURL = function(url) {
  const blob = blobs.get(url);
  if (blob) { retained -= blob.size; blobs.delete(url); }
  // A clicked export holds its own Blob reference, even when the page immediately revokes URL.
  return revokeObjectURL(url);
};
function route(url, download) {
  try {
    const target = new URL(url, location.href);
    if (target.protocol === "blob:") return "blob";
    if (target.origin !== root.origin || !target.pathname.startsWith(prefix)) return null;
    const path = target.pathname.slice(prefix.length);
    if (/^api\/(fs\/download|storage\/export\/download)$/.test(path)) return "link";
    if (/^api\/shares\/[A-Za-z0-9_-]{1,128}$/.test(path) && !target.search && !target.hash) return "link";
    if (download && !path.startsWith("api/") && !target.search && !target.hash) return "link";
  } catch {}
  return null;
}
function handoff(url, name, download) {
  const kind = route(url, download);
  if (!kind || !ready) return false;
  if (kind === "link") { send("link", {url: String(url)}); return true; }
  const blob = blobs.get(String(url));
  if (!blob || blob.size > MAX || transfer !== null) {
    send("blocked"); return true;
  }
  const idBytes = new Uint8Array(16); crypto.getRandomValues(idBytes);
  const id = Array.from(idBytes, v => v.toString(16).padStart(2, "0")).join("");
  const active = {id, blob, reading: false, sequence: 0, timer: null};
  transfer = active;
  armTransfer(active, 180_000); // Native confirmation and picker have their own bounded timeout.
  send("blob", {id, name: String(name || "download.bin").slice(0, 180), type: blob.type.slice(0, 128), size: blob.size});
  return true;
}
const click = HTMLAnchorElement.prototype.click;
HTMLAnchorElement.prototype.click = function() {
  if (handoff(this.href, this.download, this.hasAttribute("download"))) return;
  return click.apply(this, arguments);
};
document.addEventListener("click", event => {
  const anchor = event.composedPath().find(item => item instanceof HTMLAnchorElement);
  if (anchor && handoff(anchor.href, anchor.download, anchor.hasAttribute("download"))) {
    event.preventDefault(); event.stopImmediatePropagation();
  }
}, true);
const open = window.open;
window.open = function(url) {
  if (typeof url === "string" && url !== "" && url !== "about:blank" && handoff(new URL(url, location.href).href, "download.bin", false)) return null;
  return open.apply(this, arguments); // Native retains the existing one-shot about:blank popup proof.
};
NarraForkHost.onmessage = async event => {
  let message;
  try { message = JSON.parse(event.data); } catch { return; }
  if (!message || message.nonce !== nonce || message.document !== documentId) return;
  if (message.op === "ready") { ready = true; changed(); return; }
  if (message.op === "observe") { changed(true); return; }
  if (message.op === "session" || message.op === "verifySession") {
    if (sessionPending || typeof message.permit !== "string" || !/^[a-f0-9]{32}$/.test(message.permit)) return;
    sessionPending = true;
    try {
      const current = changed(true);
      secretPost(nonce + "\n" + message.permit + "\n" + revision + "\n" + current.state + "\n" + (current.value || ""));
    } finally { sessionPending = false; }
    return;
  }
  const active = transfer;
  if (!active || message.id !== active.id) return;
  if (message.op === "finish") { dropTransfer(); return; }
  if (message.op !== "pull" || active.reading || !Number.isInteger(message.sequence) || message.sequence !== active.sequence) return;
  const begin = message.sequence * CHUNK;
  if (begin >= active.blob.size) return;
  active.reading = true;
  armTransfer(active);
  try {
    const part = new Uint8Array(await active.blob.slice(begin, Math.min(begin + CHUNK, active.blob.size)).arrayBuffer());
    if (transfer !== active || message.nonce !== nonce) { part.fill(0); return; }
    let binary = "";
    for (let i = 0; i < part.length; i++) binary += String.fromCharCode(part[i]);
    send("chunk", {id: active.id, sequence: active.sequence++, data: btoa(binary)});
    part.fill(0);
  } catch { send("abort", {id: active.id}); dropTransfer(); }
  finally { active.reading = false; }
};
addEventListener("pagehide", () => { ready = false; nonce = null; dropTransfer(); blobs.clear(); retained = 0; lastToken = undefined; lastState = null; });
}"""
}
