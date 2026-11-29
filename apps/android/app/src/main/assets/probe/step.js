(function (op) {
    "use strict";
    const origin = "https://appassets.androidplatform.net";
    const key = "narrafork.m0.partition";
    const a = "m0-synthetic-a";
    const b = "m0-synthetic-b";
    if (window !== window.top || window.origin !== origin ||
            !document.getElementById("nf-m0-local-fixture")) {
        return { status: "wrong-document" };
    }
    try {
        switch (op) {
            case "clear": localStorage.removeItem(key); break;
            case "write-a": localStorage.setItem(key, a); break;
            case "write-b": localStorage.setItem(key, b); break;
            case "read": break;
            default: return { status: "unknown-operation" };
        }
        const actual = localStorage.getItem(key);
        // Never send arbitrary storage contents to the host, even on failure.
        const value = actual === null ? "empty" : actual === a || actual === b ? actual : "unexpected";
        return { status: "ok", origin: window.origin, value: value };
    } catch (_) {
        return { status: "storage-error" };
    }
})
