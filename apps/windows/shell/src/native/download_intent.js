(entry => {
  'use strict';
  const doc=document, mount=new URL(entry);
  if (window!==window.top || location.origin!==mount.origin || !location.pathname.startsWith(mount.pathname)) return 0;
  const open=window.open;
  if (typeof open!=='function') return 0;
  let left=false, dispatching=false;
  window.addEventListener('pagehide',()=>{left=true;},{once:true});
  const owned=()=>!left && !doc.hidden && location.origin===mount.origin && location.pathname.startsWith(mount.pathname);
  function filePage(){
    const path=location.pathname.slice(mount.pathname.length);
    return owned() && (path==='' || ['narrators','chapters','projects','files'].some(p=>path===p || path.startsWith(p+'/')) ||
      path==='windows/panel' || /^windows\/workspaces\/[^/]+$/.test(path));
  }
  function target(raw){
    if(typeof raw!=='string') return null;
    let url;try{url=new URL(raw,doc.baseURI);}catch{return null;}
    return url.origin===mount.origin && !url.username && !url.password && !url.hash &&
      ['api/fs/download','api/storage/export/download'].some(route=>url.pathname===mount.pathname+route) &&
      /^\?ticket=[A-Za-z0-9._-]{16,512}$/.test(url.search) ? url : null;
  }
  function dispatch(url){
    // An ordinary _blank link exposes the actual initiating frame to NewWindowRequested.
    // Native code handles it before any browser GET and starts the existing download queue.
    const anchor=doc.createElement('a');anchor.href=url.href;anchor.target='_blank';anchor.rel='noopener';
    doc.body.append(anchor);dispatching=true;
    try{anchor.click();}finally{dispatching=false;anchor.remove();}
  }
  // NF reserves a tab during the click, then calls location.replace once the ticket arrives.
  // This placeholder has no browsing context; it cannot confer native download authority.
  window.open=function(...args){
    if(args.length!==2 || args[0]!=='about:blank' || args[1]!=='_blank' || !filePage() || !navigator.userActivation?.isActive)
      return Reflect.apply(open,this,args);
    let used=false;const href=location.href, expires=performance.now()+60000;
    function replace(raw){
      if(used || !owned() || location.href!==href || performance.now()>=expires || typeof raw!=='string') return;
      used=true;
      const url=target(raw);
      if(!url) throw new DOMException('Unsupported download target','NotAllowedError');
      dispatch(url);
    }
    return Object.seal({opener:null,get closed(){return used || left || performance.now()>=expires;},close(){used=true;},location:Object.freeze({replace})});
  };
  // Keep the original click: even later site listeners may still cancel its default action.
  // Only its native handoff shape changes, and the original attributes are restored next turn.
  window.addEventListener('click',event=>{
    if(dispatching || event.defaultPrevented || !owned()) return;
    const anchor=event.composedPath().find(node=>node?.localName==='a' && node.ownerDocument===doc);
    if(!anchor || !target(anchor.href)) return;
    const prior=['target','rel','download'].map(name=>[name,anchor.getAttribute(name)]);
    anchor.target='_blank';anchor.rel='noopener';anchor.removeAttribute('download');
    setTimeout(()=>{
      for(const [name,value] of prior){
        const expected=name==='target'?'_blank':name==='rel'?'noopener':null;
        if(anchor.getAttribute(name)!==expected) continue;
        if(value===null)anchor.removeAttribute(name);else anchor.setAttribute(name,value);
      }
    },0);
  });
  // The reviewed storage export has a ticket fallback. Its browser picker would bypass
  // the download center, or turn the host's denied permission into a silent cancellation.
  const picker=window.showSaveFilePicker;
  if(typeof picker==='function'){
    try{window.showSaveFilePicker=function(options,...rest){
      const path=location.pathname.slice(mount.pathname.length), type=options?.types?.[0], accept=type?.accept;
      if(owned() && ['settings/storage','admin/storage','settings/data'].includes(path.replace(/\/$/,'')) &&
        /^narrafork-export-\d{4}-\d{2}-\d{2}\.zip$/.test(options?.suggestedName) &&
        Array.isArray(options?.types) && options.types.length===1 && type.description==='ZIP' &&
        accept && Object.keys(accept).length===1 && Array.isArray(accept['application/zip']) &&
        accept['application/zip'].length===1 && accept['application/zip'][0]==='.zip')
        return Promise.reject(new DOMException('Export uses the download center','SecurityError'));
      return Reflect.apply(picker,this,[options,...rest]);
    };}catch{}
  }
  return 1;
})
