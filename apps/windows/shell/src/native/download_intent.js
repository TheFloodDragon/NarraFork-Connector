((entry, key) => {
  'use strict';
  const doc=document, mount=new URL(entry);
  if (window!==window.top || location.origin!==mount.origin || !location.pathname.startsWith(mount.pathname)) return 0;
  const open=window.open;
  if (typeof open!=='function') return 0;
  let left=false, dispatching=false, receipt=1;
  const owned=()=>!left && !doc.hidden && location.origin===mount.origin && location.pathname.startsWith(mount.pathname);
  function filePage(){
    const path=location.pathname.slice(mount.pathname.length);
    return owned() && (path==='' || ['narrators','chapters','projects','files'].some(p=>path===p || path.startsWith(p+'/')) ||
      path==='windows/panel' || /^windows\/workspaces\/[^/]+$/.test(path));
  }
  function target(raw){
    // Do not normalize encoded or ambiguous paths into the closed native download classes.
    if(typeof raw!=='string' || raw.length>4096 || /[\s\\%#]/.test(raw) || /(?:^|\/)\.{1,2}(?:\/|[?#]|$)/.test(raw)) return null;
    let url;try{url=new URL(raw,doc.baseURI);}catch{return null;}
    if(url.origin!==mount.origin || url.username || url.password || url.hash) return null;
    const route=url.pathname.slice(mount.pathname.length);
    if(!url.pathname.startsWith(mount.pathname)) return null;
    if(/^api\/shares\/[A-Za-z0-9_-]{1,128}$/.test(route) && !url.search) return url;
    return ['api/fs/download','api/storage/export/download'].includes(route) &&
      /^\?ticket=[A-Za-z0-9._-]{16,512}$/.test(url.search) ? url : null;
  }
  function objectUrl(raw){
    if(typeof raw!=='string' || !raw.startsWith('blob:'+mount.origin+'/')) return false;
    return /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(raw.slice(('blob:'+mount.origin+'/').length));
  }
  function dispatch(url){
    // NewWindowRequested supplies the actual initiating frame, before any browser GET.
    const anchor=doc.createElement('a');anchor.href=String(url);anchor.target='_blank';anchor.rel='noopener';
    doc.body.append(anchor);dispatching=true;
    try{anchor.click();}finally{dispatching=false;anchor.remove();}
  }
  window.addEventListener('pagehide',()=>{left=true;},{once:true});
  // NF reserves a tab during the click, then calls location.replace once the ticket arrives.
  // This placeholder has no browsing context and cannot itself authorize a native download.
  window.open=function(...args){
    if(args.length!==2 || args[0]!=='about:blank' || args[1]!=='_blank' || !filePage() || !navigator.userActivation?.isActive)
      return Reflect.apply(open,this,args);
    let used=false;const href=location.href, expires=performance.now()+60000;
    function replace(raw){
      if(used || !owned() || location.href!==href || performance.now()>=expires || typeof raw!=='string') return;
      used=true;
      const url=target(raw);
      if(!url) throw new DOMException('Unsupported download target','NotAllowedError');
      dispatch(url.href);
    }
    return Object.seal({opener:null,get closed(){return used || left || performance.now()>=expires;},close(){used=true;},location:Object.freeze({replace})});
  };

  // No Blob bytes, tokens or generic messages cross a JS bridge. Native code alone can
  // mint a one-use permit after OriginalSourceFrameInfo proves the real main frame.
  // The acknowledgement below only replays the page's existing Blob operation; it is
  // not authority. A forged/late acknowledgement still fails the native permit check.
  let blobOffer=()=>false, blobCancel=()=>{};
  if(typeof key==='string' && /^__nfDownload_[a-f0-9]{32}$/.test(key)){
    try{
      const proto=window.HTMLAnchorElement?.prototype, click=proto?.click, revoke=URL.revokeObjectURL;
      if(typeof click!=='function' || typeof revoke!=='function') throw new Error('Missing download APIs');
      const pins=new Map();
      function release(raw){
        const pin=pins.get(raw);if(!pin)return;
        pins.delete(raw);clearTimeout(pin.timer);
        if(pin.revoked)Reflect.apply(revoke,URL,[raw]);
      }
      const resume=raw=>{
        const pin=pins.get(raw);
        if(pin?.used)return 0;
        if(!pin || !owned() || location.href!==pin.source || performance.now()>=pin.expires){release(raw);return 0;}
        pin.used=true;
        const anchor=doc.createElement('a');anchor.href=raw;anchor.download=pin.name;
        let replayEvent;anchor.addEventListener('click',event=>{replayEvent=event;},{once:true});
        doc.body.append(anchor);dispatching=true;
        try{Reflect.apply(click,anchor,[]);}catch{release(raw);return 0;}finally{dispatching=false;anchor.remove();}
        if(replayEvent?.defaultPrevented){release(raw);return 2;}
        // Without DownloadStarting there is no native BlobPin owner. Do not retain an
        // orphan for the full transfer deadline (e.g. when the renderer blocks activation).
        if(!pin.held){clearTimeout(pin.timer);pin.timer=setTimeout(()=>release(raw),10000);}
        return 1;
      };
      const hold=raw=>{
        const pin=pins.get(raw);if(!pin?.used || left)return 0;
        pin.held=true;clearTimeout(pin.timer);
        // Only native receipt of the existing operation requests the long picker/transfer hold.
        pin.timer=setTimeout(()=>release(raw),30*60*1000+10000);return 1;
      };
      Object.defineProperty(window,key,{value:Object.freeze({resume,hold,release(raw){release(raw);return 1;}}),writable:false,configurable:false});
      URL.revokeObjectURL=function(raw){
        const pin=typeof raw==='string'?pins.get(raw):null;
        if(pin){pin.revoked=true;return;}
        return Reflect.apply(revoke,this,[raw]);
      };
      const patchedRevoke=URL.revokeObjectURL;
      proto.click=function(...args){
        // Detached backup-code/manifest anchors never bubble to window without this.
        // Run their original click and every site listener; never resurrect cancellation.
        const attach=!dispatching && owned() && this?.ownerDocument===doc && !this.isConnected &&
          (target(this.href) || this.hasAttribute('download') && objectUrl(this.href));
        if(!attach)return Reflect.apply(click,this,args);
        const parent=this.parentNode, next=this.nextSibling;
        doc.body.append(this);
        try{return Reflect.apply(click,this,args);}finally{
          if(parent)parent.insertBefore(this,next?.parentNode===parent?next:null);else this.remove();
        }
      };
      if(URL.revokeObjectURL!==patchedRevoke || proto.click===click) throw new Error('Download adapter is read-only');
      blobOffer=anchor=>{
        if(!anchor.hasAttribute('download') || !objectUrl(anchor.href) || !owned())return false;
        const raw=anchor.href;
        if(pins.has(raw))return true;
        if(pins.size>=4)throw new DOMException('Download queue is busy','QuotaExceededError');
        const pin={name:anchor.download || 'download.bin',source:location.href,expires:performance.now()+60000,used:false,revoked:false,timer:0};
        if(pin.name.length>180)pin.name='download.bin';
        pins.set(raw,pin);pin.timer=setTimeout(()=>release(raw),60000);
        return true;
      };
      blobCancel=release;
      window.addEventListener('pagehide',()=>{for(const raw of [...pins.keys()])release(raw);},{once:true});
      receipt|=2;
    }catch{}
  }

  // Keep ordinary HTTP clicks intact so even a later site listener may cancel them.
  // Change only the native handoff shape and restore attributes on the next turn.
  window.addEventListener('click',event=>{
    if(dispatching || event.defaultPrevented || !owned())return;
    const anchor=event.composedPath().find(node=>node?.localName==='a' && node.ownerDocument===doc);
    if(!anchor)return;
    if(anchor.hasAttribute('download') && objectUrl(anchor.href) && (receipt&2)){
      const raw=anchor.href;
      try{
        if(!blobOffer(anchor))return;
        const handoff='about:blank#nf-download='+raw;
        const prior=['href','target','rel','download'].map(name=>[name,anchor.getAttribute(name)]);
        // Keep the original event and default action. In particular, a later site
        // listener can still cancel; it must not be bypassed by a nested click.
        anchor.href=handoff;anchor.target='_blank';anchor.rel='noopener';anchor.removeAttribute('download');
        setTimeout(()=>{
          if(event.defaultPrevented)blobCancel(raw);
          for(const [name,value] of prior){
            const expected=name==='href'?handoff:name==='target'?'_blank':name==='rel'?'noopener':null;
            if(anchor.getAttribute(name)!==expected)continue;
            if(value===null)anchor.removeAttribute(name);else anchor.setAttribute(name,value);
          }
        },0);
      }catch{
        event.preventDefault();blobCancel(raw);
        const notice=doc.createElement('div');notice.setAttribute('role','alert');
        notice.textContent='Connector could not start this download. Please try again after the active download finishes.';
        doc.body.append(notice);setTimeout(()=>notice.remove(),10000);
      }
      return;
    }
    if(!target(anchor.href))return;
    const prior=['target','rel','download'].map(name=>[name,anchor.getAttribute(name)]);
    anchor.target='_blank';anchor.rel='noopener';anchor.removeAttribute('download');
    setTimeout(()=>{
      for(const [name,value] of prior){
        const expected=name==='target'?'_blank':name==='rel'?'noopener':null;
        if(anchor.getAttribute(name)!==expected)continue;
        if(value===null)anchor.removeAttribute(name);else anchor.setAttribute(name,value);
      }
    },0);
  });
  // The reviewed storage export has a ticket fallback. NotAllowed/Abort signal user
  // cancellation upstream; SecurityError deliberately selects its native-safe fallback.
  const picker=window.showSaveFilePicker;
  if(typeof picker!=='function')receipt|=4;
  else{
    try{
      const adapted=function(options,...rest){
        const path=location.pathname.slice(mount.pathname.length), type=options?.types?.[0], accept=type?.accept;
        if(owned() && ['settings/storage','admin/storage','settings/data'].includes(path.replace(/\/$/,'')) &&
          /^narrafork-export-\d{4}-\d{2}-\d{2}\.zip$/.test(options?.suggestedName) &&
          Array.isArray(options?.types) && options.types.length===1 && type.description==='ZIP' &&
          accept && Object.keys(accept).length===1 && Array.isArray(accept['application/zip']) &&
          accept['application/zip'].length===1 && accept['application/zip'][0]==='.zip')
          return Promise.reject(new DOMException('Export uses the download center','SecurityError'));
        return Reflect.apply(picker,this,[options,...rest]);
      };
      window.showSaveFilePicker=adapted;
      if(window.showSaveFilePicker===adapted)receipt|=4;
    }catch{}
  }
  return typeof key==='string'?receipt:1;
})
