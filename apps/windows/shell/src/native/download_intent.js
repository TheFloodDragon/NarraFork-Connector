(entry => {
  'use strict';
  const doc=document, mount=new URL(entry);
  if (window!==window.top || location.origin!==mount.origin || !location.pathname.startsWith(mount.pathname)) return 0;
  const open=window.open;
  if (typeof open!=='function') return 0;
  let left=false;
  window.addEventListener('pagehide',()=>{left=true;},{once:true});
  function filePage(){
    const path=location.pathname.slice(mount.pathname.length);
    return location.origin===mount.origin && location.pathname.startsWith(mount.pathname) &&
      (path==='' || ['narrators','chapters','projects','files'].some(p=>path===p || path.startsWith(p+'/')) || path==='windows/panel');
  }
  // NF reserves a tab during the click, then calls location.replace once the ticket arrives.
  // This placeholder has no browsing context. Even a forged object cannot bypass native
  // request, frame, document and partition checks on the resulting download anchor.
  window.open=function(...args){
    if(args.length!==2 || args[0]!=='about:blank' || args[1]!=='_blank' || !filePage() || left || !navigator.userActivation?.isActive)
      return Reflect.apply(open,this,args);
    let used=false;const href=location.href, expires=performance.now()+60000;
    function replace(raw){
      if(used || left || doc.hidden || location.href!==href || performance.now()>expires || typeof raw!=='string') return;
      used=true;
      const url=new URL(raw,doc.baseURI);
      if(url.origin!==mount.origin || url.username || url.password || url.hash ||
        !['api/fs/download','api/storage/export/download'].some(route=>url.pathname===mount.pathname+route) ||
        !/^\?ticket=[A-Za-z0-9._-]{16,512}$/.test(url.search)) throw new DOMException('Unsupported download target','NotAllowedError');
      const anchor=doc.createElement('a');anchor.href=url.href;anchor.download='';anchor.rel='noopener';
      doc.body.append(anchor);try{anchor.click();}finally{anchor.remove();}
    }
    return Object.seal({opener:null,get closed(){return used || left || performance.now()>expires;},close(){used=true;},location:Object.freeze({replace})});
  };
  return 1;
})
