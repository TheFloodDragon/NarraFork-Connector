"use strict";

// Isolated extension world, top frame only. There is deliberately no page-message listener,
// injected main-world function, password read, arbitrary-key lookup or network request here.
(() => {
  if (window.top !== window || browser.extension.inIncognitoContext === true ||
      !["https:", "http:"].includes(location.protocol)) return;
  const KEY = "narrafork_token";
  const APP = "embedded_credentials";
  let port = null;
  let timer = null;
  let stopped = false;
  let granted = false;
  let pending = 0; // 0 watching, 1 metadata grant requested, 2 candidate/readback in flight
  let verifiedRead = false;
  let page = "";
  let observed = null; // Ephemeral only; snapshots are never sent as credential-bearing objects.

  const visible = () => !stopped && document.visibilityState === "visible" && window.top === window;
  const valid = value => typeof value === "string" && value.length >= 5 && value.length <= 4096 &&
    value.startsWith("nfs_") && !/[^\x21-\x7e]/.test(value);
  const read = () => {
    try {
      const value = localStorage.getItem(KEY);
      return valid(value) ? {state: "present", value} : {state: "absent", value: ""};
    } catch { return {state: "failed", value: ""}; }
  };
  const same = (a, b) => a !== null && a.state === b.state && a.value === b.value;
  function schedule() {
    if (stopped || timer !== null) return;
    timer = setTimeout(() => { timer = null; tick(); }, granted ? 250 : 1000);
  }
  function disconnect() {
    const previous = port;
    port = null; granted = false; pending = 0; verifiedRead = false; observed = null; page = "";
    if (previous !== null) { try { previous.disconnect(); } catch { /* Nothing may be read. */ } }
  }
  function changed(snapshot) {
    observed = snapshot; pending = 1; verifiedRead = false;
    // Presence, absence and read failure are distinct; no replacement credential accompanies
    // this hint. Native immediately cancels the old candidate, even while /me or vault IO is busy.
    try { port.postMessage(snapshot.state === "present" ? "changed" : snapshot.state); }
    catch { disconnect(); }
  }
  function tick() {
    if (!visible()) { disconnect(); schedule(); return; }
    if (port === null) { connect(); schedule(); return; }
    if (page !== location.href) { disconnect(); schedule(); return; }
    if (granted) {
      const snapshot = read();
      if (!same(observed, snapshot)) changed(snapshot);
    }
    schedule();
  }
  function connect() {
    if (!visible() || port !== null) return;
    let connected;
    try { connected = browser.runtime.connectNative(APP); } catch { schedule(); return; }
    port = connected;
    page = location.href;
    connected.onMessage.addListener(message => {
      if (port !== connected) return;
      if (!visible() || page !== location.href) { disconnect(); return; }
      if (message === null || typeof message !== "object" || Array.isArray(message) ||
          Object.keys(message).length !== 2 || !Object.hasOwn(message, "type") ||
          !Object.hasOwn(message, "version") || message.version !== 1 ||
          !["read", "verify", "watch", "pause"].includes(message.type)) { disconnect(); return; }
      if (message.type === "pause") {
        granted = false; pending = 0; verifiedRead = false; observed = null;
        return;
      }
      if (message.type === "watch") {
        if (!granted || pending === 0) { disconnect(); return; }
        pending = 0; verifiedRead = false; schedule();
        return;
      }
      if (message.type === "verify") {
        if (!granted || pending !== 2 || verifiedRead) { disconnect(); return; }
        const snapshot = read();
        if (!same(observed, snapshot)) { changed(snapshot); return; }
        verifiedRead = true;
        // Native compares SHA-256 fingerprints. The manager sees only the boolean proof.
        try { connected.postMessage(snapshot.state === "present" ? snapshot.value : snapshot.state); }
        catch { disconnect(); }
        return;
      }
      if (pending === 2) { disconnect(); return; }
      // This command comes only from the native sender/session/document/mode/consent gate.
      granted = true; pending = 2; verifiedRead = false;
      observed = read();
      try { connected.postMessage(observed.state === "present" ? observed.value : observed.state); }
      catch { disconnect(); }
    });
    connected.onDisconnect.addListener(() => {
      if (port !== connected) return;
      port = null; granted = false; pending = 0; verifiedRead = false; observed = null; page = "";
      schedule();
    });
  }
  document.addEventListener("visibilitychange", () => { if (!visible()) disconnect(); else tick(); });
  window.addEventListener("storage", event => {
    if (event.isTrusted && (event.key === KEY || event.key === null)) tick();
  });
  window.addEventListener("pagehide", () => {
    stopped = true;
    if (timer !== null) clearTimeout(timer);
    timer = null; disconnect();
  });
  window.addEventListener("pageshow", event => {
    if (event.isTrusted && event.persisted) { stopped = false; tick(); }
  });
  connect();
  schedule();
})();
