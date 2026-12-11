(() => {
  'use strict';

  const defaults = Object.freeze({keySave:'Ctrl+S', keySearch:'Ctrl+F', keyNextTab:'Ctrl+Tab',
    keyPrevTab:'Ctrl+Shift+Tab', keyCloseTab:'Ctrl+W', keyDownloads:'Ctrl+J'});
  const keys = Object.freeze(Object.keys(defaults));
  const labels = Object.freeze({keySave:['保存当前设置','Save current settings'], keySearch:['搜索叙述者','Search narrators'],
    keyNextTab:['下一个标签','Next tab'], keyPrevTab:['上一个标签','Previous tab'],
    keyCloseTab:['关闭当前标签','Close current tab'], keyDownloads:['打开下载','Open downloads']});
  const reserved = {Ctrl:new Set('ABCIKLNOPRTUVXYZ'), 'Ctrl+Shift':new Set('CIJNTVWZ'), 'Alt+Shift':new Set(['L','N','S','Tab'])};
  const protectedFocus = 'textarea, [contenteditable]:not([contenteditable="false"]), [role="textbox"], [role="combobox"], dialog, [role="dialog"], [data-shortcut-editor], .xterm, .monaco-editor, .cm-editor, iframe, webview';
  function valid(value) {
    if (value === '') return true;
    if (typeof value !== 'string' || value.length > 14) return false;
    const parts = /^(Ctrl\+Shift|Alt\+Shift|Ctrl)\+(Tab|[A-Z0-9])$/.exec(value);
    return !!parts && parts[0] === value && !reserved[parts[1]].has(parts[2]);
  }
  function blockedEvent(e) {
    return !e || e.isTrusted === false || e.defaultPrevented || e.repeat || e.isComposing || e.keyCode === 229 ||
      ['Dead','Process','Unidentified','AltGraph','Compose'].includes(e.key) || e.metaKey || e.getModifierState?.('AltGraph');
  }
  function chord(e) {
    if (blockedEvent(e) || e.ctrlKey && e.altKey) return null;
    const prefix = e.ctrlKey ? (e.shiftKey ? 'Ctrl+Shift' : 'Ctrl') : e.altKey && e.shiftKey ? 'Alt+Shift' : null;
    if (!prefix) return null;
    // WebView2 VirtualKey and Windows Chromium keyCode are logical keys, not US physical positions.
    const n = e.keyCode;
    const key = n === 9 ? 'Tab' : n >= 65 && n <= 90 || n >= 48 && n <= 57 ? String.fromCharCode(n) :
      !n && e.key === 'Tab' ? 'Tab' : !n && /^[a-z0-9]$/i.test(e.key) ? e.key.toUpperCase() : null;
    const candidate = key && prefix + '+' + key;
    return valid(candidate) ? candidate : null;
  }
  function match(e, values, mode, saveOwner) {
    const pressed = chord(e);
    if (!pressed || mode === 'disabled' || values?.shortcutMode === 'disabled') return null;
    const assigned = new Map();
    for (const key of keys) {
      const value = values && Object.hasOwn(values, key) ? values[key] : defaults[key];
      if (!valid(value) || value && assigned.has(value)) return null;
      if (value) assigned.set(value, key);
    }
    const action = assigned.get(pressed);
    if (!action) return null;
    const path = typeof e.composedPath === 'function' ? e.composedPath() : [e.target];
    if (path.some(el => {
      if (el?.isContentEditable || el?.localName?.includes('-') || el?.closest?.(protectedFocus)) return true;
      const field = el?.closest?.('input, select');
      if (!field) return false;
      // Only the explicitly registered settings editor may save from its native controls.
      return action !== 'keySave' || !saveOwner?.isConnected || !saveOwner.contains?.(field) ||
        field.disabled || field.readOnly || !(field.localName === 'select' ||
          field.localName === 'input' && ['number','time','range'].includes(field.type));
    })) return null;
    return action;
  }
  const display = (t, value) => value || t('未绑定','Unbound');
  function conflict(rows, key, candidate) {
    if (!candidate) return null;
    return keys.find(k => k !== key && (rows?.get?.(k)?.value ?? rows?.[k]?.value ?? rows?.[k]) === candidate) || null;
  }

  // The caller owns CAS, scope and the refreshed effective snapshot. Changes here remain drafts until Save.
  function editor(p, key, row, server, save, cancel, rows) {
    const {node, t, button} = p;
    const box = node('div','shortcut-editor');
    box.setAttribute('data-shortcut-editor','');
    const name = t(...labels[key]);
    const actions = node('div','actions');
    const hint = node('div','shortcut-feedback');
    hint.setAttribute('role','status'); hint.setAttribute('aria-live','polite');
    let draft = row.override, armed = false, issue = '';
    const effective = () => draft === null ? row.parentValue : draft;
    const record = node('button','btn shortcut-recorder');
    record.type = 'button';
    const unbind = button(t('解绑','Unbind'), () => stage(''), 'unplug');
    const inherit = button(server ? t('继承全局','Inherit device value') : t('恢复默认','Use built-in value'), () => stage(null), 'rotate-ccw');
    const submit = button(t('保存','Save'), () => {
      if (!armed && !issue && draft !== row.override && !conflict(rows, key, effective())) return save(draft);
    }, 'save', true);
    const stop = button(t('取消','Cancel'), cancel, 'x');
    function draw() {
      const value = effective(), other = conflict(rows, key, value);
      const caption = armed ? t('请按组合键','Press a shortcut') : display(t, value);
      record.replaceChildren();
      if (armed || !value) record.append(node('span','',caption));
      else for (const token of value.split('+')) record.append(node('kbd','shortcut-key',token));
      record.setAttribute('aria-label', t(`${name}：${caption}。录制快捷键`, `${name}: ${caption}. Record shortcut`));
      record.setAttribute('aria-pressed',String(armed));
      record.title = t('录制快捷键','Record shortcut');
      hint.textContent = issue || (other ? t(`此组合已分配给“${labels[other][0]}”。`, `Already used for ${labels[other][1]}.`) : armed ?
        t('等待组合键；Esc 取消录制。','Listening; Esc cancels recording.') : draft === null ?
        (server ? t('继承全局设置','Inherits the device setting') : t('使用内置默认值','Uses the built-in default')) :
        draft === '' ? t('此动作不使用快捷键。','No shortcut for this action.') : t('自定义组合键','Custom shortcut'));
      hint.setAttribute('data-error', String(!!issue || !!other));
      submit.disabled = armed || !!issue || !!other || row.override === draft;
      unbind.disabled = draft === '' && !armed && !issue;
      inherit.disabled = draft === null && !armed && !issue;
    }
    function stage(value) { draft = value; armed = false; issue = ''; draw(); }
    record.addEventListener('click', () => { armed = !armed; issue = ''; record.focus(); draw(); });
    record.addEventListener('blur', () => { if (armed) { armed = false; issue = ''; draw(); } });
    record.addEventListener('keydown', e => {
      if (!armed || blockedEvent(e)) return;
      if (e.key === 'Tab' && !e.ctrlKey && !e.altKey) return; // normal keyboard exit
      if (['Shift','Control','Alt','Meta'].includes(e.key)) return;
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); armed = false; issue = ''; draw(); return; }
      const value = chord(e);
      e.preventDefault(); e.stopPropagation();
      if (value) stage(value);
      else { issue = t('此组合不支持或已保留。请换一个组合键。','Unsupported or reserved. Press a different shortcut.'); draw(); }
    });
    actions.append(unbind, inherit, submit, stop);
    box.append(record, hint, actions); draw();
    return {box, mode:record};
  }
  const api = Object.freeze({keys, defaults, labels, valid, chord, match, conflict, display, editor});
  globalThis.NFShortcuts = api;
  if (typeof module === 'object' && module.exports) module.exports = api;
})();
