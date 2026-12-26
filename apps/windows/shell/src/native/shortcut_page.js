// A top-document keyboard receipt, not a web-to-host bridge. No network, IPC, storage,
// input values, selected text, titles, or synthetic keyboard events. Called only by the host.
(function install(name, bindings, entry) {
  'use strict';
  if (window !== top) return 0;
  const base = new URL(entry);
  function route() {
    if (location.origin !== base.origin || !location.pathname.startsWith(base.pathname)) return null;
    const path = location.pathname.slice(base.pathname.length).replace(/\/+$/, '');
    return /^(?:login(?:\/|$)|oauth(?:\/|$)|settings\/providers\/tokendance\/callback(?:\/|$))/.test(path) ? null : path;
  }
  if (typeof window[name] === 'function') window[name](2);
  if (!bindings.some(Boolean) || route() === null) return 0;
  const stop = new AbortController(), options = {capture:true, signal:stop.signal};
  const pending = new Map();
  const mainSelector = 'main,[role="main"]';
  const protectedHost = 'iframe,object,embed,textarea,select,[contenteditable]:not([contenteditable="false"]),[role="textbox"],[role="combobox"],dialog,[role="dialog"],.xterm,.xterm-helper-textarea,.monaco-editor,.cm-editor,[data-knowledge-editor],[data-file-editor-source],[data-file-editor-preview],[data-editor-search-panel],[data-shortcut-editor]';
  let composing = false;
  const saveRoute = path => /^settings(?:\/|$)/.test(path);
  const searchRoute = path => path === 'narrators' || path === 'narrators/archived' ||
    /^(?:narrators|chapters)\/[^/]+$/.test(path) || path.startsWith('narrators/workspace/');
  const enabledHere = (id, path) => id === 0 ? saveRoute(path) : id === 1 ? searchRoute(path) : true;
  function protectedElement(el, action, path) {
    if (el?.isContentEditable || el?.localName?.includes('-') || el?.closest?.(protectedHost)) return true;
    if (el?.localName !== 'input') return false;
    // Only Save may operate in a plain settings field. Never look at its value, label or placeholder.
    return !(action === 0 && saveRoute(path) &&
      !/^settings\/(?:account|security|authentication|oauth-apps|connected-apps)(?:\/|$)/.test(path) && el.closest(mainSelector) &&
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
  const usable = el => shown(el) && !el.matches(':disabled,[aria-disabled="true"],[data-loading]') &&
    !(el.localName === 'input' && el.readOnly) && !el.closest('[aria-disabled="true"],[aria-busy="true"]');
  const one = items => items.length === 1 && usable(items[0]) ? items[0] : null;
  function controls(selector, main, floating = false) {
    return Array.from(document.querySelectorAll(selector)).filter(el => {
      if (!shown(el) || el.closest(protectedHost)) return false;
      const owner = el.closest(mainSelector);
      return owner === main || (!owner && floating && el.closest('.mantine-Affix-root'));
    });
  }
  const searchField = '.mantine-TextInput-wrapper:has(> .mantine-TextInput-section[data-position="left"] svg.tabler-icon-search) > input.mantine-TextInput-input:not([readonly])';
  function closedToggle(button, declared = false) {
    if (!button || button.getAttribute('aria-expanded') === 'true' || button.getAttribute('aria-pressed') === 'true' ||
        button.getAttribute('data-state') === 'open' || button.getAttribute('data-variant') === 'light') return null;
    return declared || button.getAttribute('data-variant') === 'subtle' ? button : null;
  }
  // Use a unique live main region. Only the reviewed floating settings Save may live outside it.
  // Hidden declarations do not mask a working adapter, but visible ambiguity never falls back.
  function target(action, path) {
    if (!enabledHere(action, path)) return null;
    const main = one(Array.from(document.querySelectorAll(mainSelector)).filter(shown));
    if (!main) return null;
    if (action === 0) {
      const declared = controls('button[data-nf-shortcut="settings-save"],button[aria-keyshortcuts~="Control+S"]', main, true);
      if (declared.length) return one(declared);
      const root = '.mantine-Affix-root';
      // Providers keep their own save bar. NF 0.11 wraps the instance discard/save pair in Paper.
      const pair = ' > .mantine-Group-root > button.mantine-Button-root[data-variant="subtle"]:first-child + button.mantine-Button-root:last-child:not([data-variant="subtle"])';
      if (path === 'settings/providers') return one(controls(root+pair, main, true));
      const generic = root+' > button.mantine-Button-root:only-child, '+root+' > .mantine-Paper-root:only-child'+pair;
      const gateway = mainSelector.split(',').map(root => root+' button.mantine-Button-root:has(> .mantine-Button-inner > [data-position="left"] > svg.tabler-icon-device-floppy)').join(',');
      return one(controls(path === 'settings/gateway' ? generic+', '+gateway : generic, main, true));
    }
    if (action !== 1) return null;
    const declaredFields = controls('input[data-nf-shortcut="narrator-search"]', main);
    if (declaredFields.length) return one(declaredFields);
    const listing = path === 'narrators' || path === 'narrators/archived';
    // Prefer an already-open search field to any toggle, even one with an explicit marker.
    const fields = controls(listing ? searchField : '.nf-panel-header:has(> :first-child > svg.tabler-icon-search) + * '+searchField, main);
    if (fields.length) return one(fields);
    const declaredButtons = controls('button[data-nf-shortcut="narrator-search"]', main);
    if (declaredButtons.length) return closedToggle(one(declaredButtons), true);
    if (listing) return null;
    return closedToggle(one(controls('[data-testid="narrator-status-toolbar"] [data-toolbar-action="search"] button, [data-header-toolbar-fixed] button.mantine-ActionIcon-root:has(> .mantine-ActionIcon-icon > svg.tabler-icon-search)', main)));
  }
  function perform(action, expected) {
    const path = route();
    if (path === null || !enabledHere(action, path) || !available(action, path)) return 2;
    const el = target(action, path);
    if (expected !== undefined && el !== expected) return 2;
    if (!el) return 3;
    if (el.localName === 'input') { el.focus(); return document.activeElement === el ? 1 : 3; }
    el.click(); return 1; // only "requested"; the original site's own validation/persistence owns the result
  }
  const clear = () => pending.clear();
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
    const element = index < 2 ? target(index, path) : null;
    const claimed = index > 1 || Boolean(element);
    // Unsupported adapters leave the original site's trusted key handlers in charge.
    if (claimed) { e.preventDefault(); e.stopImmediatePropagation(); }
    pending.set(index, {at:performance.now(), path, source:location.href, focus:document.activeElement, element, event:e, claimed});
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
    if (performance.now() - receipt.at > 550 || !document.hasFocus() || !available(index, receipt.path) ||
        receipt.path !== route() || receipt.source !== location.href || receipt.focus !== document.activeElement) return 2;
    if (!receipt.claimed && receipt.event.defaultPrevented) return 2;
    return index < 2 ? perform(index, receipt.element) : 1;
  };
  Object.defineProperty(window, name, {value:dispatch, configurable:true});
  return 1;
})
