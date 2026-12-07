// A top-document keyboard receipt, not a web-to-host bridge. No network, IPC, storage,
// input values, selected text, titles, or synthetic keyboard events. Called only by the host.
(function install(name, bindings, entry) {
  'use strict';
  if (window !== top) return 0;
  const base = new URL(entry);
  function route() {
    if (location.origin !== base.origin || !location.pathname.startsWith(base.pathname)) return null;
    const path = location.pathname.slice(base.pathname.length).replace(/\/$/, '');
    return /^(?:login(?:\/|$)|oauth(?:\/|$)|settings\/providers\/tokendance\/callback(?:\/|$))/.test(path) ? null : path;
  }
  if (typeof window[name] === 'function') window[name](2);
  if (!bindings.some(Boolean) || route() === null) return 0;
  const stop = new AbortController(), options = {capture:true, signal:stop.signal};
  const pending = new Map();
  const protectedHost = 'iframe,object,embed,textarea,select,[contenteditable]:not([contenteditable="false"]),[role="textbox"],[role="combobox"],dialog,[role="dialog"],.xterm,.xterm-helper-textarea,.monaco-editor,.cm-editor,[data-knowledge-editor],[data-file-editor-source],[data-file-editor-preview],[data-editor-search-panel]';
  let composing = false;
  function protectedElement(el, action, path) {
    if (el?.isContentEditable || el?.localName?.includes('-') || el?.closest?.(protectedHost)) return true;
    if (el?.localName !== 'input') return false;
    // Only Save may operate in a plain settings field. Never look at its value, label or placeholder.
    return !(action === 0 && /^settings(?:\/|$)/.test(path) &&
      !/^settings\/(?:security|authentication|oauth-apps|connected-apps)(?:\/|$)/.test(path) && el.closest('main') &&
      ['text','number','email','url','tel'].includes(el.type) && !el.readOnly && !el.disabled && !el.hasAttribute('list') &&
      ['','off','on','name','nickname','organization','url','language'].includes(el.autocomplete) &&
      !el.closest('[data-sensitive],[data-private],[aria-autocomplete]') && !el.form?.querySelector('input[type="password"]'));
  }
  const shown = el => !!el?.isConnected && el.getClientRects().length !== 0 &&
    (typeof el.checkVisibility === 'function' ? el.checkVisibility({visibilityProperty:true, opacityProperty:true}) : getComputedStyle(el).visibility === 'visible') &&
    !el.closest('[hidden],[inert],[aria-hidden="true"]');
  function available(action, path) {
    return !document.hidden && !composing && !protectedElement(document.activeElement, action, path) && !document.activeElement?.shadowRoot &&
      !Array.from(document.querySelectorAll('dialog[open],[role="dialog"][aria-modal="true"]')).some(shown);
  }
  const usable = el => shown(el) && !el.matches(':disabled,[aria-disabled="true"],[data-loading]') && !el.closest('[aria-busy="true"]');
  function only(selector) {
    const items = Array.from(document.querySelectorAll(selector)).filter(shown);
    return items.length === 1 && usable(items[0]) ? items[0] : null;
  }
  const searchField = '.mantine-TextInput-wrapper:has(> .mantine-TextInput-section[data-position="left"] svg.tabler-icon-search) > input.mantine-TextInput-input:not([readonly])';
  // The real settings layout has one direct floating Save; providers instead renders its
  // distinct subtle Discard + default Save pair. Never click an arbitrary submit/button.
  function target(action, path) {
    if (action === 0 && /^settings(?:\/|$)/.test(path)) {
      const declared = 'button[data-nf-shortcut="settings-save"],button[aria-keyshortcuts~="Control+S"]';
      if (document.querySelector(declared)) return only(declared);
      const root = '.mantine-Affix-root';
      if (path === 'settings/providers') return only(root+' > .mantine-Group-root > button.mantine-Button-root[data-variant="subtle"]:first-child + button.mantine-Button-root:last-child:not([data-variant="subtle"])');
      const generic = root+' > button.mantine-Button-root:only-child';
      const gateway = 'main button.mantine-Button-root:has(> .mantine-Button-inner > [data-position="left"] > svg.tabler-icon-device-floppy)';
      return only(path === 'settings/gateway' ? generic+', '+gateway : generic);
    }
    if (action !== 1) return null;
    const declared = 'input[data-nf-shortcut="narrator-search"]:not([readonly]),button[data-nf-shortcut="narrator-search"]';
    if (document.querySelector(declared)) return only(declared);
    if (path === 'narrators' || path === 'narrators/archived') return only('main '+searchField);
    if (!/^(?:narrators|chapters)\/[^/]+$/.test(path) && !path.startsWith('narrators/workspace/')) return null;
    // The real search tool has both the search icon in its panel header and an input with the
    // same icon in the adjacent content. Do not focus unrelated file/terminal search controls.
    const open = only('.nf-panel-header:has(> :first-child > svg.tabler-icon-search) + * '+searchField);
    if (open) return open;
    // The real toolbar action is a toggle: do not inadvertently close an already-open panel.
    const button = only('[data-testid="narrator-status-toolbar"] [data-toolbar-action="search"] button, [data-header-toolbar-fixed] button.mantine-ActionIcon-root:has(> .mantine-ActionIcon-icon > svg.tabler-icon-search)');
    if (button?.getAttribute('data-variant') === 'subtle') return button;
    return null;
  }
  function perform(action) {
    const path = route();
    if (path === null || !available(action, path)) return 2;
    const el = target(action, path);
    if (!el) return 3;
    if (el.localName === 'input') { el.focus(); return document.activeElement === el ? 1 : 3; }
    el.click(); return 1; // only "requested"; the original site's own validation/persistence owns the result
  }
  const clear = () => pending.clear();
  const enabledHere = (id, path) => id !== 0 || /^settings(?:\/|$)/.test(path);
  window.addEventListener('keydown', e => {
    const path = route();
    if (path === null || !e.isTrusted || !document.hasFocus() || e.defaultPrevented || e.repeat || e.isComposing || e.keyCode === 229 ||
        ['Dead','Process','Unidentified','Compose'].includes(e.key) || e.metaKey || e.getModifierState('AltGraph') || e.ctrlKey && e.altKey) return;
    const n = e.keyCode;
    const key = n === 9 ? 'Tab' : n >= 48 && n <= 57 || n >= 65 && n <= 90 ? String.fromCharCode(n) : '';
    const prefix = e.ctrlKey ? e.shiftKey ? 'Ctrl+Shift+' : 'Ctrl+' : e.altKey && e.shiftKey ? 'Alt+Shift+' : '';
    if (!prefix || !key) return;
    const index = bindings.indexOf(prefix + key);
    if (index < 0 || !enabledHere(index, path) || !available(index, path) || e.composedPath().some(el => protectedElement(el, index, path))) return;
    // Clipboard, editors, terminals, frames and IME see their original trusted event. On
    // unsupported page adapters even an assigned key continues to the site's own handlers.
    if (index > 1 || target(index, path)) { e.preventDefault(); e.stopImmediatePropagation(); }
    pending.set(index, {at:performance.now(), path, focus:document.activeElement});
  }, options);
  document.addEventListener('compositionstart', () => { composing = true; clear(); }, options);
  document.addEventListener('compositionend', () => { composing = false; clear(); }, options);
  for (const type of ['focusin','focusout','visibilitychange']) document.addEventListener(type, clear, options);
  window.addEventListener('blur', clear, options);
  window.addEventListener('pagehide', clear, options);
  // Numeric results only: 0 no receipt, 1 eligible/requested, 2 protected, 3 unavailable.
  // No callback into native code. A malicious page can already click its own controls; it
  // cannot start a native poll, choose its key or turn a receipt into a different command.
  const dispatch = (op, index) => {
    if (op === 2) { stop.abort(); clear(); delete window[name]; return 0; }
    if (op === 1) return index === 0 || index === 1 ? perform(index) : 0;
    if (op !== 0 || !Number.isInteger(index) || index < 0 || index >= bindings.length) return 0;
    const receipt = pending.get(index);
    pending.delete(index);
    if (!receipt) return 0;
    if (performance.now() - receipt.at > 550 || !document.hasFocus() || !available(index, receipt.path) || receipt.path !== route() || receipt.focus !== document.activeElement) return 2;
    return index < 2 ? perform(index) : 1;
  };
  Object.defineProperty(window, name, {value:dispatch, configurable:true});
  return 1;
})
