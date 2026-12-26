"use strict";

// Install synchronously, before initialization or a native connection can run.
// The catch in beforeRequest also denies a request during lexical initialization.
// This covers Gecko webRequest callbacks, not every process or non-network load.
browser.webRequest.onBeforeRequest.addListener(
  beforeRequest,
  { urls: ["<all_urls>"] },
  ["blocking"],
);

let config = null;
let activePort = null;
let retryTimer = null;
let retryDelay = 250;
let stopped = false;
let backgroundPage = null;
let backgroundScript = null;

const CONFIG_KEYS = ["type", "version", "nonce", "mount", "neighbours"];
const AMBIGUOUS_ESCAPE = /%(?:2f|5c|2e|25|00|3b|3f|23)/i;
const RAW_UNSAFE = /[\u0000-\u0020\u007f-\u009f\\]/;
const PATH_UNSAFE = /[\u0000-\u001f\u007f-\u009f\\;]/;
const CONTROL = /[\u0000-\u001f\u007f-\u009f]/;
const NON_TOP_TYPES = new Set([
  "sub_frame", "stylesheet", "script", "image", "object", "object_subrequest",
  "xmlhttprequest", "xslt", "ping", "beacon", "xml_dtd", "font", "media",
  "websocket", "csp_report", "imageset", "web_manifest",
]);
const NETWORK_TYPES = new Set(["main_frame", "other", "speculative", ...NON_TOP_TYPES]);
const REQUEST_FILTER = { urls: ["<all_urls>"] };

try {
  // Exact packaged bootstrap resources only; never exempt a scheme or tabId.
  backgroundPage = browser.runtime.getURL("_generated_background_page.html");
  backgroundScript = browser.runtime.getURL("background.js");
  if (![backgroundPage, backgroundScript].every(
    (url) => typeof url === "string" && url.startsWith("moz-extension://"),
  )) {
    throw new Error("Invalid extension bootstrap");
  }
  connectNative();
} catch {
  failClosed();
}

function beforeRequest(details) {
  try {
    if (isOwnBootstrap(details)) return { cancel: false };
    if (config === null || activePort === null || stopped) return { cancel: true };
    return { cancel: !allowsRequest(details, config) };
  } catch {
    return { cancel: true };
  }
}

function isOwnBootstrap(details) {
  if (details.tabId !== -1 || typeof details.url !== "string") return false;
  if (details.type === "main_frame" && details.url === backgroundPage) return true;
  return details.type === "script" && details.url === backgroundScript &&
    (details.documentUrl === undefined || details.documentUrl === backgroundPage) &&
    (details.originUrl === undefined || details.originUrl === backgroundPage);
}

function allowsRequest(details, current) {
  if (typeof details.url !== "string" || !NETWORK_TYPES.has(details.type)) return false;
  const scheme = /^([a-z][a-z0-9+.-]*):/i.exec(details.url)?.[1].toLowerCase();
  if (scheme === "data" || scheme === "blob") {
    if (scheme === "blob" && details.type === "main_frame") {
      // The owner still requires the creating GeckoSession's committed document and a fresh
      // native gesture before accepting the already-returned stream. This is not a URL loader.
      if (details.method !== "GET" || !Number.isInteger(details.tabId) || details.tabId < 0 ||
          details.frameId !== 0 || !hasOwnedDocument(details, current)) return false;
      const source = networkUrl(details.url.slice(5));
      return !source.websocket && source.origin === current.mount.origin &&
        !source.hasQueryOrFragment && /^\/[A-Za-z0-9-]{1,128}$/.test(source.path) &&
        details.url === "blob:" + source.origin + source.path;
    }
    if (!NON_TOP_TYPES.has(details.type) || !hasSameOriginContext(details, current)) return false;
    if (details.type === "sub_frame" &&
        !(Number.isInteger(details.frameId) && details.frameId > 0 &&
          Number.isInteger(details.parentFrameId) && details.parentFrameId >= 0)) return false;
    if (scheme === "data") return details.url.indexOf(",") >= 5;
    const blobOrigin = networkUrl(details.url.slice(5));
    return !blobOrigin.websocket && blobOrigin.origin === current.mount.origin;
  }
  const target = networkUrl(details.url);
  if (target.websocket !== (details.type === "websocket")) return false;
  const relative = target.path.slice(current.mount.prefix.length).replace(/\/$/, "");
  const shareRoute = /^api\/shares(?:\/|$)/i.test(relative);
  if (shareRoute) {
    // The extension-less attachment API is public, never an authenticated static-file
    // fallback. Only the native owner can create its isolated private session. Preview
    // APIs are not download capabilities and cannot become a top-level navigation.
    if (/^api\/shares\/[A-Za-z0-9_-]{1,128}\/(?:preview|preview-info)$/.test(relative)) {
      if (!["xmlhttprequest", "image", "media", "sub_frame"].includes(details.type) ||
          !["GET", "HEAD"].includes(details.method) || !hasOwnedDocument(details, current)) return false;
    } else {
      if (details.incognito !== true || details.type !== "main_frame" || details.method !== "GET" ||
          !Number.isInteger(details.tabId) || details.tabId < 0 || details.frameId !== 0 ||
          !/^api\/shares\/[A-Za-z0-9_-]{1,128}$/.test(relative) ||
          details.url !== current.mount.origin + current.mount.prefix + relative) return false;
      return isOwnTarget(target, current, true, false);
    }
  }
  if (["api/fs/download", "api/storage/export/download"].includes(relative)) {
    // Restrict ticket consumption to the initiating top navigation. Subframes, workers,
    // authenticated share contexts and malformed query variants cannot consume a download.
    if (details.incognito === true || details.type !== "main_frame" || details.method !== "GET" ||
        !Number.isInteger(details.tabId) || details.tabId < 0 || details.frameId !== 0) return false;
    const expected = current.mount.prefix + relative;
    const raw = new URL(details.url);
    if (raw.pathname !== expected || !/^\?ticket=[A-Za-z0-9._-]{16,512}$/.test(raw.search) ||
        details.url.includes("#")) return false;
  }
  // Only the owner can create a private session, always with a unique, temporary contextId.
  // Its main frame must stay on a share. Static resources, APIs and sockets stay in that
  // same private cookie jar; a normal session cannot load share routes, even as subresources.
  return isOwnTarget(target, current, details.incognito === true, details.type === "main_frame");
}

function hasOwnedDocument(details, current) {
  let verified = false;
  for (const key of ["initiator", "documentUrl", "originUrl"]) {
    if (details[key] === undefined) continue;
    const source = networkUrl(details[key]);
    if (source.websocket || source.origin !== current.mount.origin) return false;
    if (key !== "initiator") {
      if (!isOwnTarget(source, current, details.incognito === true, true)) return false;
      verified = true;
    }
  }
  return verified;
}

function hasSameOriginContext(details, current) {
  let verified = false;
  for (const key of ["initiator", "documentUrl", "originUrl"]) {
    const value = details[key];
    if (value === undefined) continue;
    const source = networkUrl(value);
    if (source.websocket || source.origin !== current.mount.origin) return false;
    if (key !== "originUrl") verified = true;
  }
  return verified;
}

function isOwnTarget(target, current, privateShare, mainFrame) {
  const mount = current.mount;
  if (target.origin !== mount.origin || !contains(mount, target.path)) return false;
  if (current.neighbours.some((neighbour) =>
    neighbour.origin === target.origin && neighbour.prefix.length > mount.prefix.length &&
    contains(neighbour, target.path))) return false;
  const first = target.path === mount.base ? "" :
    target.path.slice(mount.prefix.length).split("/", 1)[0].toLowerCase();
  const share = ["shared", "share", "public"].includes(first);
  return privateShare ? share || !mainFrame : !share;
}

function contains(mount, path) {
  return path === mount.base || path.startsWith(mount.prefix);
}

function networkUrl(value) {
  if (typeof value !== "string" || value.length < 1 || value.length > 8192 ||
      RAW_UNSAFE.test(value)) throw new Error("Invalid URL");

  // Check the callback's raw path BEFORE our own URL parsing erases dot segments.
  // Gecko may already have normalized a URL before delivering this callback.
  const raw = /^([a-z][a-z0-9+.-]*):\/\/([^/?#]+)([^?#]*)(\?[^#]*)?(#.*)?$/i.exec(value);
  if (raw === null || !["http", "https", "ws", "wss"].includes(raw[1].toLowerCase()) ||
      /[@%]/.test(raw[2])) throw new Error("Invalid network authority");
  const rawPath = raw[3] || "/";
  if (!rawPath.startsWith("/") || rawPath.includes("//") ||
      AMBIGUOUS_ESCAPE.test(rawPath)) throw new Error("Ambiguous path");
  const path = decodeURIComponent(rawPath);
  if (PATH_UNSAFE.test(path) || path.split("/").some((part) => part === "." || part === "..")) {
    throw new Error("Invalid path");
  }

  const parsed = new URL(value);
  if (!parsed.hostname || parsed.username || parsed.password || parsed.port === "0" ||
      decodeURIComponent(parsed.pathname) !== path) throw new Error("Invalid normalized URL");
  const websocket = parsed.protocol === "ws:" || parsed.protocol === "wss:";
  const origin = websocket ? parsed.origin.replace(/^ws/, "http") : parsed.origin;
  return { origin, path, websocket, hasQueryOrFragment: raw[4] !== undefined || raw[5] !== undefined };
}

function parseMount(value) {
  const parsed = networkUrl(value);
  if (parsed.websocket || parsed.hasQueryOrFragment) throw new Error("Invalid mount");
  const base = parsed.path.endsWith("/") ? parsed.path.slice(0, -1) : parsed.path;
  return Object.freeze({ origin: parsed.origin, base, prefix: `${base}/` });
}

function parseConfiguration(message) {
  const hasProxy = message != null && Object.hasOwn(message, "proxy");
  requireFields(message, hasProxy ? [...CONFIG_KEYS, "proxy"] : CONFIG_KEYS);
  if (message.type !== "configure" || message.version !== 1 ||
      typeof message.nonce !== "string" || message.nonce.length !== 32 ||
      !/^[a-f0-9]{32}$/i.test(message.nonce) ||
      !Array.isArray(message.neighbours) || message.neighbours.length > 256) {
    throw new Error("Invalid configuration values");
  }
  const mount = parseMount(message.mount);
  // Array.from validates sparse entries as well as every supplied neighbour.
  const neighbours = Object.freeze(Array.from(message.neighbours, parseMount));
  const proxy = hasProxy ? parseProxy(message.proxy) : null;
  return Object.freeze({ nonce: message.nonce, mount, neighbours, proxy });
}

function requireFields(value, keys) {
  if (value === null || typeof value !== "object" || Array.isArray(value) ||
      ![Object.prototype, null].includes(Object.getPrototypeOf(value)) ||
      Reflect.ownKeys(value).length !== keys.length || keys.some((key) => {
        const descriptor = Object.getOwnPropertyDescriptor(value, key);
        return !descriptor?.enumerable || !Object.hasOwn(descriptor, "value");
      })) throw new Error("Invalid configuration fields");
}

function proxyHostname(host) {
  if (typeof host !== "string" || host.length === 0 || host.length > 254 ||
      !/^[0-9a-z.:[\]-]+$/i.test(host)) throw new Error("Invalid proxy host");
  const authority = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  const canonical = new URL(`http://${authority}/`).hostname;
  return canonical.startsWith("[") ? canonical.slice(1, -1) : canonical;
}

function parseProxy(value) {
  requireFields(value, ["mode", "host", "port", "username", "password"]);
  const { mode, host, port, username, password } = value;
  const validCredential = (field) => typeof field === "string" && field.length > 0 &&
    !CONTROL.test(field) && new TextEncoder().encode(field).length <= 255;
  if (!["http", "socks5"].includes(mode) || proxyHostname(host) !== host ||
      !Number.isInteger(port) || port < 1 || port > 65535 ||
      !validCredential(username) || !validCredential(password) ||
      (mode === "http" && username.includes(":"))) throw new Error("Invalid proxy credentials");
  return Object.freeze({ mode, host, port, username, password });
}

function requestProxy(details) {
  try {
    if (config === null || activePort === null || stopped || config.proxy?.mode !== "socks5" ||
        !allowsRequest(details, config)) return undefined;
    const { host, port, username, password } = config.proxy;
    return { type: "socks", host, port, username, password, proxyDNS: true };
  } catch {
    return undefined;
  }
}

function installProxyHandlers(mode) {
  if (mode === undefined) return;
  if (mode === "socks5") {
    browser.proxy.onRequest.addListener(requestProxy, REQUEST_FILTER);
    browser.proxy.onError.addListener(failClosed);
    return;
  }
  const pending = new Set();
  const release = ({ requestId }) => pending.delete(requestId);
  browser.webRequest.onCompleted.addListener(release, REQUEST_FILTER);
  browser.webRequest.onErrorOccurred.addListener(release, REQUEST_FILTER);
  browser.webRequest.onAuthRequired.addListener((details) => {
    if (details.isProxy !== true) return undefined;
    try {
      const proxy = config?.proxy;
      if (activePort === null || stopped || proxy?.mode !== "http" ||
          details.scheme?.toLowerCase() !== "basic" ||
          proxyHostname(details.challenger?.host) !== proxy.host ||
          details.challenger?.port !== proxy.port || !allowsRequest(details, config) ||
          typeof details.requestId !== "string" || pending.size >= 256 ||
          pending.has(details.requestId)) return { cancel: true };
      pending.add(details.requestId);
      return { authCredentials: { username: proxy.username, password: proxy.password } };
    } catch {
      return { cancel: true };
    }
  }, REQUEST_FILTER, ["blocking"]);
}

function connectNative() {
  if (stopped) return;
  config = null;
  let port = null;
  try {
    port = browser.runtime.connectNative("embedded_guard");
    activePort = port;
    port.onMessage.addListener((message) => {
      if (activePort !== port || stopped) return;
      try {
        if (config !== null && message?.type === "stop") {
          requireFields(message, ["type", "version", "nonce"]);
          if (message.version !== 1 || message.nonce !== config.nonce) throw new Error("Invalid stop");
          const nonce = config.nonce;
          // Cancellation of an in-flight fetch may trigger a new fetch from the page's error handler.
          // Block new requests before native code stops the sessions, including during shutdown.
          config = null;
          stopped = true;
          port.postMessage({ type: "stopped", version: 1, nonce });
          return;
        }
        // A port gets one configuration; reconfiguration requires a new process.
        if (config !== null) throw new Error("Duplicate configuration");
        const next = parseConfiguration(message);
        installProxyHandlers(next.proxy?.mode);
        config = next;
        port.postMessage({ type: "ready", version: 1, nonce: next.nonce });
        retryDelay = 250;
      } catch {
        failClosed();
      }
    });
    port.onDisconnect.addListener(() => {
      if (activePort !== port) return;
      const wasReady = config !== null;
      config = null;
      activePort = null;
      // A configured port's loss is terminal. Native also closes the page/process.
      if (wasReady) stopped = true;
      else scheduleRetry();
    });
  } catch {
    config = null;
    activePort = null;
    if (port !== null) {
      try { port.disconnect(); } catch { /* Remain closed even if cleanup fails. */ }
    }
    scheduleRetry();
  }
}

function scheduleRetry() {
  if (stopped || retryTimer !== null) return;
  const delay = retryDelay;
  retryDelay = Math.min(retryDelay * 2, 2000);
  try {
    retryTimer = setTimeout(() => {
      retryTimer = null;
      connectNative();
    }, delay);
  } catch {
    failClosed();
  }
}

function failClosed() {
  config = null;
  stopped = true;
  const port = activePort;
  activePort = null;
  if (retryTimer !== null) {
    try { clearTimeout(retryTimer); } catch { /* Denial is already in effect. */ }
    retryTimer = null;
  }
  if (port !== null) {
    try { port.disconnect(); } catch { /* Native timeout remains the backstop. */ }
  }
}
