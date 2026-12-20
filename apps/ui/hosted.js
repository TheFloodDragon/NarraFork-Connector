/* A service card in the existing trusted Manager, not another management origin. */
(() => {
  'use strict';
  const phases = Object.freeze({missing:['尚未安装','Not installed'],downloading:['正在下载','Downloading'],verifying:['正在校验','Verifying'],
    starting:['正在启动','Starting'],running:['服务运行中','Running'],reconnecting:['正在重新连接','Reconnecting'],
    stopping:['正在停止','Stopping'],stopped:['已停止','Stopped'],error:['服务异常','Service error']});
  const phaseLabel = (phase,t) => t(...(phases[phase] || ['状态未读取','Status unavailable']));
  const size = count => globalThis.NFDownloads?.size(count) || String(count)+' B';
  function allowed(op,status) {
    if (!status) return false;
    const {phase,installed,pid} = status;
    if (op === 'hosted.install') return !installed && ['missing','stopped','error'].includes(phase) && pid === null;
    if (op === 'hosted.cancel') return ['downloading','verifying'].includes(phase);
    if (op === 'hosted.configure') return ['missing','stopped','error'].includes(phase) && pid === null;
    if (op === 'hosted.start') return installed && ['stopped','error'].includes(phase) && pid === null;
    if (op === 'hosted.stop') return installed && (['starting','running','reconnecting'].includes(phase) || phase === 'error' && pid !== null);
    if (op === 'hosted.restart') return installed && ['running','stopped','error'].includes(phase);
    return false;
  }
  function mount(ctx) {
    if (!ctx.native || !ctx.standalone || !ctx.current()) return;
    const {root,t} = ctx, doc = root.ownerDocument;
    const node = (tag,cls,text) => {const n=doc.createElement(tag);if(cls)n.className=cls;if(text!==undefined)n.textContent=text;return n;};
    const icon = name => {const n=node('img','icon');n.alt='';n.src='icons/'+name+'.svg';return n;};
    const text = (n,value) => {if(n.textContent!==value)n.textContent=value;};
    const card=node('section','section hosted-service'),head=node('div','section-head'),title=node('h2','section-title');
    title.append(icon('server'),node('span',null,t('受管 NarraFork 服务','Managed NarraFork service')));
    const phase=node('span','tag');phase.id='hosted-phase';phase.setAttribute('role','status');phase.setAttribute('aria-live','polite');
    const reload=button(t('刷新服务状态','Refresh service status'),'refresh-cw',()=>ctx.readHosted(),true);
    head.append(title,phase,reload);card.append(head);root.append(card);
    const live = () => ctx.current() && card.parentNode===root;
    const interactive = () => live() && !doc.hidden && ctx.localVisible();
    function button(label,pic,action,compact=false,primary=false) {
      const b=node('button',compact?'icon-btn':primary?'btn primary':'btn');b.type='button';b.title=label;b.setAttribute('aria-label',label);
      if(pic)b.append(icon(pic));if(!compact)b.append(node('span',null,label));
      b.addEventListener('click',()=>{if(typeof action==='function'&&interactive()&&!b.disabled)return action();});return b;
    }
    function field(control,label) {
      const row=node('label','field');row.htmlFor=control.id;row.append(node('span',null,label),control);return row;
    }
    const error=node('p','status-note error');error.id='hosted-error';error.hidden=true;error.setAttribute('role','alert');card.append(error);
    const progressBox=node('div','hosted-progress'),progress=node('progress'),count=node('span','subtle');progress.id='hosted-progress';count.id='hosted-bytes';
    progress.setAttribute('aria-label',t('服务安装包下载进度','Service package download progress'));progressBox.append(progress,count);card.append(progressBox);
    const facts=node('dl','facts'),values={};
    for(const [key,label] of [['host',t('监听地址与端口','Listen address and port')],['source',t('安装来源','Install source')],['pid','PID'],['version',t('服务版本','Service version')]]) {
      const value=node('dd');values[key]=value;facts.append(node('dt',null,label),value);
    }
    card.append(facts);
    const urls=node('div','hosted-addresses'),urlTitle=node('h3','section-title',t('工作页地址','Work page addresses')),urlNote=node('p','subtle'),urlList=node('ul','hosted-url-list');
    urls.append(urlTitle,urlNote,urlList);card.append(urls);
    const addressRows=new Map();
    function addresses(status) {
      const rows=[];
      if(status?.url)rows.push({key:'local',url:status.url,label:t('本机','This computer')});
      for(const url of status?.lanUrls || [])rows.push({key:'lan:'+url,url,label:t('内网','Local network')});
      const fresh=new Set(rows.map(r=>r.key));
      for(const [key,row] of addressRows)if(!fresh.has(key)){row.li.remove();addressRows.delete(key);}
      for(let index=0;index<rows.length;++index) {
        const r=rows[index];let entry=addressRows.get(r.key);
        if(!entry) {
          const li=node('li','hosted-url-row'),label=node('span','subtle',r.label),input=node('input');input.type='text';input.readOnly=true;input.spellcheck=false;
          input.setAttribute('aria-label',r.label+t('工作页地址',' work page URL'));
          entry={li,label,input,url:r.url};
          const copy=button(t('复制地址','Copy address'),'layers',async()=>{
            try {if(typeof navigator.clipboard?.writeText!=='function')throw Error();await navigator.clipboard.writeText(entry.url);if(live())ctx.notify('地址已复制。','Address copied.');}
            catch {if(live()){entry.input.focus();entry.input.select();ctx.notify('剪贴板不可用。地址已选中，可手动复制。','Clipboard unavailable. The URL is selected for manual copying.');}}
          },true);copy.setAttribute('aria-label',t('复制','Copy ')+r.label+t('地址',' URL'));
          li.append(label,input,copy);addressRows.set(r.key,entry);urlList.append(li);
        }
        entry.url=r.url;if(entry.input.value!==r.url)entry.input.value=r.url;
        if(urlList.children[index]!==entry.li)urlList.insertBefore(entry.li,urlList.children[index]||null);
      }
      text(urlNote,rows.length?status?.phase!=='running'?t('服务尚未就绪，以下为宿主报告的地址。','The service is not ready; these are the addresses reported by the host.'):
        t('内网访问受监听地址、网络和防火墙限制；不会自动开放防火墙。','Network access depends on the binding, network and firewall; firewall rules are not opened automatically.'):
        t('服务就绪后显示本机地址和可用的内网地址。','Local and available network addresses appear when the service is ready.'));
    }
    const install=node('form','hosted-install');install.noValidate=true;
    const source=node('select');source.id='hosted-source';
    for(const [value,label] of [['github','GitHub Releases'],['official',t('官方更新源','Official update source')]]){const option=node('option',null,label);option.value=value;source.append(option);}
    const download=button(t('下载并安装服务','Download and install service'),'archive-restore',null,false,true);download.type='submit';download.id='hosted-install';
    const cancel=button(t('取消安装','Cancel installation'),'x',()=>ctx.hostedAction('hosted.cancel'));cancel.id='hosted-cancel';
    const installActions=node('div','actions');installActions.append(download,cancel);
    install.append(node('p','subtle',t('服务程序和数据将保存在初始化时选定的目录中。首次下载的兼容版本可能是 Beta/预发布版。宿主校验成功后会自动启动服务并打开工作页。失败时不会自动切换下载源。','The service and its data will be stored in the folder selected during setup. The initial download may be a beta or prerelease. After verification, the host starts the service and opens its work page. Sources are not switched automatically on failure.')),
      field(source,t('下载源','Download source')),installActions);card.append(install);
    let sourceDirty=false,configurationDirty=false;
    source.addEventListener('change',()=>{sourceDirty=true;});
    install.addEventListener('submit',event=>{event.preventDefault();if(interactive()&&!download.disabled)return ctx.hostedAction('hosted.install',{source:source.value});});
    const configure=node('form','hosted-configure');configure.noValidate=true;configure.setAttribute('data-local-editor','');
    const host=node('input');host.id='hosted-host';host.type='text';host.autocomplete='off';host.spellcheck=false;host.maxLength=254;host.placeholder='127.0.0.1 / ::1 / 0.0.0.0 / ::';
    const port=node('input');port.id='hosted-port';port.type='number';port.min='1024';port.max='65535';port.step='1';port.inputMode='numeric';port.autocomplete='off';
    const bindings=node('div','hosted-bindings');bindings.append(field(host,t('监听主机','Listen host')),field(port,t('端口','Port')));
    const help=node('p','subtle',t('运行中可编辑草稿；先停止服务，再保存并启动。端口为 1024–65535。localhost、127.0.0.1 和 ::1 仅供本机访问；其它设备访问请选择 0.0.0.0（IPv4）或 ::（IPv6），内网访问地址由宿主提供。不支持单一网卡地址或域名，开放内网前请检查访问控制。','Drafts can be edited while running; stop the service, save, then start it. Ports range from 1024 to 65535. localhost, 127.0.0.1 and ::1 are local-only; use 0.0.0.0 (IPv4) or :: (IPv6) for other devices. The host provides network access URLs. Specific interface addresses and DNS names are unsupported; review access controls before allowing network access.'));
    help.id='hosted-bind-help';host.setAttribute('aria-describedby',help.id);port.setAttribute('aria-describedby',help.id);
    const formError=node('p','status-note error');formError.hidden=true;formError.setAttribute('role','alert');
    const save=button(t('保存地址与端口','Save address and port'),'save',null);save.type='submit';save.id='hosted-configure';
    configure.append(bindings,help,formError,save);card.append(configure);
    host.addEventListener('input',()=>{configurationDirty=true;formError.hidden=true;update();});
    port.addEventListener('input',()=>{configurationDirty=true;formError.hidden=true;update();});
    configure.addEventListener('submit',async event=>{
      event.preventDefault();if(!interactive()||save.disabled)return;formError.hidden=true;
      let request;
      try {if(!/^\d{1,5}$/.test(port.value))throw ctx.model.fail('invalidHostedConfiguration');request=ctx.model.hostedConfiguration({host:host.value.trim(),port:Number(port.value)});}
      catch {formError.textContent=t('监听地址仅支持 localhost、127.0.0.1、::1、0.0.0.0 或 ::，端口须为 1024–65535。','Use localhost, 127.0.0.1, ::1, 0.0.0.0 or :: and a port from 1024 to 65535.');formError.hidden=false;return;}
      const saved=await ctx.hostedAction('hosted.configure',request);
      if(live()&&saved){configurationDirty=false;update();}
    });
    const actions=node('div','actions hosted-actions');
    const start=button(t('启动服务','Start service'),'plug',()=>ctx.hostedAction('hosted.start'));start.id='hosted-start';
    const stop=button(t('停止服务','Stop service'),'square',()=>ctx.hostedAction('hosted.stop'));stop.id='hosted-stop';
    const restart=button(t('重启服务','Restart service'),'rotate-ccw',()=>ctx.hostedAction('hosted.restart'));restart.id='hosted-restart';
    const open=button(t('打开工作页','Open work page'),'globe',()=>ctx.openManaged(),false,true);open.id='hosted-open';
    actions.append(start,stop,restart,open);card.append(actions);
    card.append(node('p','subtle',t('服务端与 Web 更新继续在原工作页进行；这里管理唯一受管服务的安装和运行。','Keep using the original work page for server and Web updates; this card manages installation and lifecycle of the single hosted service.')));
    const details=node('details','hosted-log-details'),summary=node('summary',null,t('服务日志','Service logs')),logs=node('pre','hosted-logs');
    logs.id='hosted-logs';logs.tabIndex=0;logs.setAttribute('aria-label',t('最近的服务日志','Recent service logs'));details.append(summary,logs);card.append(details);
    function update() {
      if(!live())return;
      const snapshot=ctx.hostedState(),status=snapshot.status,known=Boolean(status)&&!snapshot.error,busy=Boolean(snapshot.busy);
      const mark=snapshot.error?t('状态不可用','Status unavailable'):phaseLabel(status?.phase,t);
      text(phase,mark);phase.className='tag '+(status?.phase==='running'&&!snapshot.error?'selected':snapshot.error||status?.phase==='error'?'pending':'');
      card.dataset.phase=status?.phase || 'unknown';card.setAttribute('aria-busy',String(busy));reload.disabled=busy;
      const message=snapshot.error?ctx.error(snapshot.error):snapshot.actionError?ctx.error(snapshot.actionError):status?.error?ctx.error({code:status.error}):'';
      text(error,message);error.hidden=!message;
      text(values.host,status?`${status.host.includes(':')?'['+status.host+']':status.host}:${status.port}`:t('读取中…','Reading…'));
      text(values.source,status?.source==='official'?t('官方更新源','Official update source'):status?'GitHub Releases':'—');
      text(values.pid,status?.pid===null||!status?'—':String(status.pid));text(values.version,(status?.version || '—')+(status?.prerelease===true?t('（Beta/预发布版）',' (beta/prerelease)'):''));addresses(status);
      const receiving=status?.phase==='downloading',verifying=status?.phase==='verifying';progressBox.hidden=!receiving&&!verifying;
      if(receiving&&status.total>0){progress.max=status.total;progress.value=Math.min(status.received,status.total);}else progress.removeAttribute('value');
      text(count,status?status.total===null?size(status.received):`${size(status.received)} / ${size(status.total)}`:'');
      install.hidden=status?.installed===true;
      if(status&&!sourceDirty&&doc.activeElement!==source)source.value=status.source;
      source.disabled=busy||!known||!allowed('hosted.install',status);
      download.disabled=busy||!known||!allowed('hosted.install',status);cancel.hidden=!allowed('hosted.cancel',status);cancel.disabled=busy||!known;
      if(status&&!configurationDirty&&!configure.contains(doc.activeElement)){host.value=status.host;port.value=String(status.port);}
      const configurable=known&&allowed('hosted.configure',status);
      host.disabled=port.disabled=busy||!known;save.disabled=busy||!configurable||!configurationDirty;
      start.disabled=busy||!known||!allowed('hosted.start',status);stop.disabled=busy||!known||!allowed('hosted.stop',status);
      restart.disabled=busy||!known||!allowed('hosted.restart',status);open.disabled=busy||!known||!ctx.managedReady();
      const output=status?.logs.join('\n') || t('暂无服务日志。','No service logs yet.'),selection=doc.getSelection?.();
      if(logs.textContent!==output&&!(selection&&!selection.isCollapsed&&logs.contains(selection.anchorNode))) {
        const bottom=logs.scrollHeight-logs.scrollTop-logs.clientHeight<24,position=logs.scrollTop;
        logs.textContent=output;logs.scrollTop=bottom?logs.scrollHeight:position;
      }
      text(summary,t(`服务日志（最近 ${status?.logs.length || 0} 条）`,`Service logs (${status?.logs.length || 0} recent entries)`));
    }
    const unwatch=ctx.watchHosted(update);ctx.onDispose?.(unwatch);update();
  }
  const api=Object.freeze({mount,allowed,phaseLabel});globalThis.NFHosted=api;
  if(typeof module==='object'&&module.exports)module.exports=api;
})();
