// Keep Dockview's mouse drag in the document. WebView2 can lose the drop in the
// Windows drag loop even with AllowExternalDrop enabled. NF still owns the panel
// identity, previews, hit zones and layout changes. No IPC or system drag data.
(function install(entry) {
  'use strict';
  if (window !== top) return 0;
  const base = new URL(entry);
  const mounted = () => location.origin === base.origin && location.pathname.startsWith(base.pathname);
  if (!mounted()) return 0;
  const surface = '[data-dockview-surface]';
  const handles = '.dv-tab[draggable="true"],.dv-void-container[draggable="true"]';
  let cancel, draggedPointer = null;

  // A pointer drag, unlike a system drag, can still generate a click on release.
  window.addEventListener('click', e => {
    if (!e.isTrusted || !e.detail || e.button !== 0 || e.pointerId !== draggedPointer) return;
    draggedPointer = null;
    e.preventDefault();
    e.stopImmediatePropagation();
  }, true);
  window.addEventListener('pointerdown', down => {
    if (!down.isTrusted || down.pointerType !== 'mouse' || down.button !== 0) return;
    cancel?.();
    draggedPointer = null;
    const source = down.target.closest?.(handles);
    const root = source?.closest(surface);
    if (!root || !mounted() || document.hidden ||
        down.target.closest('button,a,input,select,textarea,[contenteditable],[role="button"],.dv-default-tab-action')) return;

    const stop = new AbortController();
    const options = {capture:true, signal:stop.signal};
    const own = e => e.isTrusted && e.pointerId === down.pointerId;
    const path = location.pathname;
    const live = () => !document.hidden && location.pathname === path && source.isConnected && source.closest(surface) === root;
    let data, over, vetoed;
    function send(target, type, point, relatedTarget = null) {
      const {clientX, clientY, buttons, ctrlKey, altKey, shiftKey, metaKey} = point;
      return !target.dispatchEvent(new DragEvent(type, {
        bubbles:true, cancelable:true, dataTransfer:data, relatedTarget, view:window,
        clientX, clientY, buttons, ctrlKey, altKey, shiftKey, metaKey
      }));
    }
    function hover(point) {
      // Hit-test at release too. Never send a panel drop to an editor, a child
      // frame or an adjacent workspace, even when the last preview was valid.
      const hit = document.elementFromPoint(point.clientX, point.clientY);
      const next = hit?.closest(surface) === root
        ? hit.closest(`${handles},.dv-content-container,.dv-render-overlay`) : null;
      if (next !== over) {
        if (next) send(next, 'dragenter', point, over);
        if (over) send(over, 'dragleave', point, next);
        over = next;
      }
      return over && send(over, 'dragover', point);
    }
    function finish(up) {
      stop.abort();
      cancel = null;
      if (!data || vetoed) return;
      if (source.hasPointerCapture(down.pointerId)) source.releasePointerCapture(down.pointerId);
      if (up && live() && hover(up)) send(over, 'drop', up);
      else if (over) send(over, 'dragleave', up || down);
      send(source, 'dragend', up || down);
    }
    cancel = () => finish(null);
    window.addEventListener('dragstart', e => {
      if (e.isTrusted && source.contains(e.target)) {
        e.preventDefault();
        e.stopImmediatePropagation();
      }
    }, options);
    window.addEventListener('pointermove', e => {
      if (!own(e) || vetoed) return;
      if (e.buttons !== 1 || !live()) return finish(null);
      if (!data) {
        if (Math.hypot(e.clientX - down.clientX, e.clientY - down.clientY) < 5) return;
        data = new DataTransfer();
        // Respect NF's dragstart veto (e.g. an unsaved file). Keep blocking the
        // native drag until release so Windows can't start a second attempt.
        vetoed = send(source, 'dragstart', down);
        if (vetoed || stop.signal.aborted) return;
        if (!live()) return finish(null);
        draggedPointer = down.pointerId;
        source.setPointerCapture(down.pointerId);
      }
      hover(e);
    }, options);
    window.addEventListener('pointerup', e => { if (own(e)) finish(e); }, options);
    window.addEventListener('pointercancel', e => { if (own(e)) cancel(); }, options);
    source.addEventListener('lostpointercapture', e => { if (own(e)) cancel(); }, options);
    window.addEventListener('keydown', e => { if (e.key === 'Escape') cancel(); }, options);
    window.addEventListener('blur', cancel, {signal:stop.signal});
    window.addEventListener('pagehide', cancel, options);
    document.addEventListener('visibilitychange', cancel, options);
  }, true);
  return 1;
})
