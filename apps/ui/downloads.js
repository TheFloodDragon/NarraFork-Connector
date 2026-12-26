(() => {
  'use strict';
  const labels={choosing:['选择保存位置','Choosing a destination'],receiving:['下载中','Downloading'],checking:['校验文件','Checking file'],canceling:['正在取消','Canceling'],completed:['已保存','Saved'],failed:['未保存','Not saved'],canceled:['已取消','Canceled']};
  const reasons={DOWNLOAD_BUSY:['下载任务过多。','Too many downloads.'],DOWNLOAD_POLICY_BLOCKED:['无法安全保存此响应。','This response cannot be saved safely.'],DOWNLOAD_TIMEOUT:['下载已超时。','The download timed out.'],DOWNLOAD_SIZE_LIMIT:['文件超过大小上限。','File exceeds the size limit.'],DOWNLOAD_SIZE_MISMATCH:['文件大小不符。','File size mismatch.'],DOWNLOAD_INTERRUPTED:['传输中断，请从原页重试。','Transfer interrupted. Retry from its source.'],DOWNLOAD_CLEANUP_FAILED:['临时文件未能清理。','The temporary file could not be removed.'],DOWNLOAD_SOURCE_CLOSED:['来源页面或连接已关闭。','The source page or connection closed.']};
  const terminal=s=>['completed','failed','canceled'].includes(s);
  reasons.DOWNLOAD_UNSUPPORTED_RESPONSE=['这个下载来源不受支持，未重新请求文件。','Unsupported download source. The file was not requested again.'];
  reasons.DOWNLOAD_NOT_ATTACHMENT=['服务器未返回可保存的附件。','The server did not return a downloadable attachment.'];
  reasons.DOWNLOAD_ADAPTER_UNAVAILABLE=['下载适配初始化失败。请重新打开来源页后重试。','The download adapter could not initialize. Reopen the source page and retry.'];
  reasons.DOWNLOAD_UNVERIFIED_SOURCE=['无法确认下载的顶层来源页面，已拒绝保存。','The top-level source page could not be verified. Saving was refused.'];
  const id=s=>typeof s==='string' && /^[a-f0-9]{32}$/.test(s), bytes=n=>Number.isSafeInteger(n)&&n>=0;
  function snapshot(raw){
    const invalid=()=>{throw Object.assign(new Error(),{code:'invalidCoreReply'});};
    if(!Array.isArray(raw?.items)||raw.items.length>64)invalid();const seen=new Set();
    return raw.items.map(r=>{
      if(!r||!id(r.id)||seen.has(r.id)||!id(r.serverId)||!Object.hasOwn(labels,r.status)||!bytes(r.received)||!(r.total===null||bytes(r.total)))invalid();
      seen.add(r.id);
      if(typeof r.name==='string' && r.name.includes(String.fromCharCode(92)))r={...r,name:''};
      const name=typeof r.name==='string'&&r.name.length<=255&&!/[\/:\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/.test(r.name)?r.name:'';
      return {id:r.id,serverId:r.serverId,name,status:r.status,received:r.received,total:r.total,reason:Object.hasOwn(reasons,r.reason)?r.reason:null,canReveal:r.status==='completed'&&r.canReveal===true};
    });
  }
  function size(n){const units=['B','KiB','MiB','GiB','TiB'];let i=0;while(n>=1024&&i<4){n/=1024;++i;}return (i&&n<100?n.toFixed(1):String(Math.round(n)))+' '+units[i];}
  async function mount(ctx){
    if(!ctx.current())return;const {root,t}=ctx,doc=root.ownerDocument;
    const el=(tag,cls,text)=>{const n=doc.createElement(tag);if(cls)n.className=cls;if(text!==undefined)n.textContent=text;return n;};
    function button(label,pic,fn,compact=false){const b=el('button',compact?'icon-btn':'btn');b.type='button';b.title=label;b.setAttribute('aria-label',label);const img=el('img','icon');img.alt='';img.src='icons/'+pic+'.svg';b.append(img);if(!compact)b.append(el('span','',label));b.addEventListener('click',fn);return b;}
    const region=el('section','download-ledger'),toolbar=el('div','download-toolbar'),counter=el('span','download-counter'),note=el('p','status-note'),list=el('ul','download-list');
    list.setAttribute('aria-label',t('文件下载','File downloads'));note.setAttribute('role','status');root.append(region);
    if(!ctx.native){region.append(el('p','status-note',t('下载记录仅在桌面 Connector 中可用。','Download history is available in the desktop Connector.')));return;}
    let retired=false,timer,serial=0,loading=false,busy=false,rows=[];
    const live=()=>!retired&&ctx.current()&&!doc.hidden,dom=new Map(),samples=new Map(),canReveal=r=>!ctx.mobile&&r.canReveal;
    const clear=button(t('清除已结束记录','Clear finished records'),'trash-2',()=>act('downloads.clear'));
    const reload=button(t('刷新下载','Refresh downloads'),'refresh-cw',()=>read(),true);
    toolbar.append(counter,clear,reload);region.append(toolbar,note,list);
    const servers=new Map((ctx.servers||[]).map(s=>[s.id,s.name]));
    function message(text,error=false){note.textContent=text;note.hidden=!text;note.setAttribute('role',error?'alert':'status');}
    function controls(){clear.disabled=busy||!rows.some(r=>terminal(r.status));reload.disabled=busy||loading;for(const r of rows){const entry=dom.get(r.id);if(entry)entry.action.disabled=busy||(!canReveal(r)&&(terminal(r.status)||r.status==='canceling'));}}
    async function act(op,task){
      if(!live()||busy||ctx.mobile&&op==='downloads.reveal')return;if(task&&!rows.some(r=>r.id===task&&(op==='downloads.reveal'?canReveal(r):!terminal(r.status))))return;
      if(op==='downloads.clear'&&!rows.some(r=>terminal(r.status)))return;
      busy=true;++serial;clearTimeout(timer);controls();
      try{await ctx.call(op,task?{id:task}:{});if(live())await read();}catch(e){if(live()){message(ctx.error(e),true);schedule();}}finally{busy=false;if(live())controls();}
    }
    function createRow(r){
      const li=el('li','download-row'),name=el('strong','download-name'),status=el('span','download-state'),meta=el('div','download-meta'),progress=el('progress','download-progress'),detail=el('small','download-detail');
      const action=button(t('取消下载','Cancel download'),'x',()=>{const now=rows.find(it=>it.id===r.id);if(now)act(canReveal(now)?'downloads.reveal':'downloads.cancel',r.id);},true);
      li.append(name,status,action,meta,progress,detail);list.append(li);return {li,name,status,meta,progress,detail,action};
    }
    function render(next){
      const timestamp=Date.now(),fresh=new Set(next.map(r=>r.id));rows=next;
      for(const [key,n] of dom)if(!fresh.has(key)){n.li.remove();dom.delete(key);samples.delete(key);}
      const active=rows.filter(r=>!terminal(r.status)).length;
      counter.textContent=t(`${active} 项进行中 · ${rows.length-active} 项已结束`,`${active} active · ${rows.length-active} finished`);
      message(rows.length?'':t('暂无下载记录。','No downloads yet.'));
      for(let i=0;i<rows.length;++i){
        const r=rows[i];let n=dom.get(r.id);if(!n){n=createRow(r);dom.set(r.id,n);}
        if(list.children[i]!==n.li)list.insertBefore(n.li,list.children[i]||null);
        n.li.dataset.state=r.status;n.name.textContent=r.name||t('文件','File');n.status.textContent=t(...labels[r.status]);
        const units=[servers.get(r.serverId)||t('来源 NF','Source NF'),r.total===null?size(r.received):`${size(r.received)} / ${size(r.total)}`];
        const prior=samples.get(r.id);
        if(prior && r.status==='receiving' && timestamp>prior.time && r.received>prior.count)units.push(size((r.received-prior.count)*1000/(timestamp-prior.time))+'/s');
        samples.set(r.id,{count:r.received,time:timestamp});n.meta.textContent=units.join(' · ');
        n.progress.hidden=terminal(r.status)||r.status==='choosing';n.progress.setAttribute('aria-label',t('文件下载进度','File download progress'));
        if(r.total>0){n.progress.max=r.total;n.progress.value=Math.min(r.received,r.total);}else{n.progress.removeAttribute('value');}
        const reason=r.reason&&reasons[r.reason];n.detail.hidden=!reason&&r.status!=='failed';
        n.detail.textContent=reason?t(...reason):r.status==='failed'?t('请检查保存位置并从来源页重试。','Check the destination and retry from the source.') : '';
        const reveal=canReveal(r);n.action.hidden=!reveal&&terminal(r.status);n.action.firstChild.src='icons/'+(reveal?'folder-closed':'x')+'.svg';
        n.action.title=reveal?t('打开所在目录','Open containing folder'):t('取消下载','Cancel download');n.action.setAttribute('aria-label',n.action.title+'：'+n.name.textContent);
      }controls();
    }
    function schedule(){clearTimeout(timer);if(live())timer=setTimeout(read,rows.some(r=>!terminal(r.status))?650:2400);}
    async function read(){
      if(!live())return;clearTimeout(timer);const ticket=++serial;loading=true;controls();
      try{const data=await ctx.call('downloads.list');if(live()&&ticket===serial)render(snapshot(data));}
      catch(e){if(live()&&ticket===serial){render([]);counter.textContent=t('下载状态未知','Download status unknown');message(ctx.error(e),true);}}
      finally{if(ticket===serial){loading=false;if(live()){controls();schedule();}}}
    }
    ctx.onDispose?.(()=>{retired=true;++serial;clearTimeout(timer);dom.clear();samples.clear();region.remove();});
    clear.disabled=true;message(t('正在读取下载…','Reading downloads…'));await read();
  }
  const api=Object.freeze({mount,snapshot,size});globalThis.NFDownloads=api;if(typeof module==='object'&&module.exports)module.exports=api;
})();
