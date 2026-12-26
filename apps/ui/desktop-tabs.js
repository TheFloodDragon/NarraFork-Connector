(() => {
  'use strict';
  const roots = new WeakMap();
  const id = value => typeof value === 'string' && /^[a-f0-9]{32}$/.test(value);
  function render(ctx) {
    const {root, t} = ctx;
    if (!root) return;
    const doc = root.ownerDocument, win = doc.defaultView;
    let state = roots.get(root);
    if (!state) {
      state = {ctx, busy:false, key:null, buttons:[], scroller:null}; roots.set(root,state);
      win?.addEventListener('connector:tabs-changed', () => {
        if (state.native && !doc.hidden) return Promise.resolve(state.ctx.refresh()).catch(state.ctx.onError);
      });
    }
    state.ctx = ctx;
    const native = ctx.native ?? Boolean(win && globalThis.NFModel?.trustedInvoke(win));
    state.native = native;
    const panes = native && Array.isArray(ctx.panes) ? ctx.panes.filter(p => p?.mainTab === true && !p.detached && id(p.paneId)) : [];
    const servers = new Map((ctx.servers || []).map(s => [s.id,s]));
    const counts=new Map(),positions=new Map();
    for(const pane of panes)counts.set(pane.serverId,(counts.get(pane.serverId)||0)+1);
    const records = panes.map(p => {
      const s = servers.get(p.serverId), owned = s?.selected === true && !s.cleanup && s.id === p.serverId && p.authEpoch > 0 && p.authEpoch === s.authEpoch;
      const base = (owned && s.name) || t('业务页','NF page');
      const n=(positions.get(p.serverId)||0)+1;positions.set(p.serverId,n);
      const count=counts.get(p.serverId)||1;
      return {id:p.paneId, name:count>1?`${base} (${n}/${count})`:base, owned, active:p.active === true, ready:p.ready === true, failed:p.failed === true || Boolean(p.error)};
    });
    const selected = records.find(r => r.active);
    const label = t('管理','Manager');
    const key = JSON.stringify([native, label, records]);
    if (key === state.key) return;
    state.key = key;
    const priorKey = doc.hasFocus() && root.contains(doc.activeElement) && doc.activeElement?.getAttribute('data-tab-key');
    const priorScroll = state.scroller?.scrollLeft ?? 0;
    root.replaceChildren(); root.hidden = !native;
    root.setAttribute('data-remote',String(Boolean(selected)));
    root.setAttribute('aria-label',t('工作区标签','Workspace tabs'));
    state.buttons=[];state.scroller=null;
    if (!native) return;
    const el = (tag, cls) => {const node=doc.createElement(tag);node.className=cls;return node;};
    const icon = name => {const node=el('img','icon');node.src=`icons/${name}.svg`;node.alt='';node.draggable=false;return node;};
    const list=el('div','desktop-tab-list');list.setAttribute('role','tablist');list.setAttribute('aria-label',t('工作区标签','Workspace tabs'));
    const scroll=el('div','desktop-tab-scroll');scroll.setAttribute('role','presentation');
    root.append(list);state.scroller=scroll;
    const reveal=b=>{if(b && scroll.contains(b))b.scrollIntoView?.({block:'nearest',inline:'nearest'});};
    const rove=b=>{for(const candidate of state.buttons)candidate.tabIndex=candidate===b?0:-1;};
    function focusTab(b) {
      if (state.buttons.includes(b)) rove(b);
      b.focus({preventScroll:true});reveal(b);
    }
    async function run(op, paneId) {
      if (state.busy || !state.native || doc.hidden || !root.contains(list)) return;
      state.busy=true;root.setAttribute('aria-busy','true');
      try { await state.ctx.call(op,paneId ? {paneId} : {}); if (state.native && !doc.hidden) await state.ctx.refresh(); }
      catch(e){ if (state.native && !doc.hidden) state.ctx.onError?.(e); }
      finally {state.busy=false;root.removeAttribute('aria-busy');}
    }
    function tab(parent, key, name, active, marker, hint, action) {
      const b=el('button','desktop-tab');b.type='button';b.setAttribute('role','tab');
      b.setAttribute('aria-selected',String(active));b.setAttribute('data-tab-key',key);b.tabIndex=active?0:-1;
      b.title=hint?`${name}: ${hint}`:name;b.setAttribute('aria-label',b.title);
      const text=el('span','desktop-tab-name');text.textContent=name;b.append(icon(marker),text);
      if (hint) {const dot=el('span','desktop-tab-state');dot.setAttribute('aria-hidden','true');b.append(dot);}
      b.addEventListener('click',action);
      b.addEventListener('focus',()=>{if(root.contains(list))rove(b);});
      b.addEventListener('keydown', e => {
        if (e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
        const i=state.buttons.indexOf(b), n=state.buttons.length;
        if (i<0) return;
        let target;
        if (e.key==='ArrowLeft') target=(i+n-1)%n;else if(e.key==='ArrowRight') target=(i+1)%n;
        else if(e.key==='Home') target=0;else if(e.key==='End') target=n-1;else return;
        e.preventDefault();focusTab(state.buttons[target]);
      });
      parent.append(b);state.buttons.push(b);
    }
    tab(list,'manager',label,!selected,'panel-left','',()=>run('focusManager'));
    list.append(scroll);
    for (const r of records) tab(scroll,r.id,r.name,r===selected,'server',r.failed?t('页面未载入','Page unavailable'):r.ready?'':t('正在载入','Loading'),()=>run('focusPane',r.id));
    if (selected) {
      const actions=el('div','desktop-tab-tools');actions.setAttribute('role','group');actions.setAttribute('aria-label',t('当前标签操作','Current tab actions'));
      const cmd=(key,hint,pic,op,enabled)=>{const b=el('button','desktop-tab-action');b.type='button';b.disabled=!enabled;b.title=hint;b.setAttribute('aria-label',hint);b.setAttribute('data-tab-key',key);b.append(icon(pic));b.addEventListener('click',()=>run(op,selected.id));actions.append(b);};
      cmd('detach',t('分离为独立窗口','Detach to window'),'external-link','detachPane',selected.owned && !selected.failed);
      cmd('close',t('关闭当前标签','Close current tab'),'x','closePane',true);root.append(actions);
    }
    scroll.scrollLeft=priorScroll;
    const active=list.querySelector('[aria-selected="true"]');
    const focusTarget=priorKey && (Array.from(root.querySelectorAll('[data-tab-key]')).find(b=>b.getAttribute('data-tab-key')===priorKey && !b.disabled) || active);
    if (focusTarget) focusTab(focusTarget);
    if (!focusTarget || !scroll.contains(focusTarget)) reveal(active);
  }
  globalThis.NFDesktopTabs = Object.freeze({render});
})();
