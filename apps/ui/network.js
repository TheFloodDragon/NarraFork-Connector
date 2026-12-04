/* Device network settings are staged for the next app start; live panes keep their active proxy. */
(() => {
  'use strict';
  async function renderNetwork(ctx) {
    const {root,t,model:M} = ctx, doc=root.ownerDocument;
    const node=(tag,cls,text)=>{const e=doc.createElement(tag);if(cls)e.className=cls;if(text!==undefined)e.textContent=text;return e;};
    const section=node('section','section group-form'),head=node('div','section-head'),body=node('div');
    head.append(node('h2','section-title',t('网络','Network')));section.append(head,body);root.append(section);
    const note=(text,kind='')=>node('p','status-note '+kind,text);
    if(!ctx.native){body.append(note(t('请在桌面连接器中配置网络。浏览器预览不读取或保存代理。','Configure the network in the desktop connector. Browser preview cannot read or save a proxy.')));return;}
    let ticket=0,busy=false,current=null;
    const live=n=>n===ticket && ctx.current();
    ctx.onDispose?.(()=>{++ticket;});
    const reload=node('button','btn',t('重新读取网络设置','Reload network settings'));reload.type='button';head.append(reload);
    const describe=p=>p.mode==='direct'?t('直连','Direct'): `${p.mode==='http'?'HTTP':'SOCKS5'} · ${p.host.includes(':')&&!p.host.startsWith('[')?`[${p.host}]`:p.host}:${p.port}`;
    const render=()=>{
      body.replaceChildren();
      const summary=node('dl','facts');
      summary.append(node('dt',null,t('当前生效','Currently active')),node('dd',null,describe(current.activeProxy)),node('dt',null,t('已保存','Saved')),node('dd',null,describe(current.proxy)));
      const status=note(current.restartRequired?t('已保存。重启应用后生效；当前连接继续使用上方配置。','Saved. Restart the app to apply; current connections keep the configuration above.'):
        t('已保存的配置正在生效。修改后需要重启应用。','The saved configuration is active. Changes require an app restart.'),current.restartRequired?'warning':'');
      status.id='network-status';status.setAttribute('role','status');
      body.append(summary,status,node('p','subtle',t('此配置用于所有服务器连接和原站窗格。支持无需账号密码的 HTTP 和 SOCKS5 代理。','This configuration applies to all server connections and original-site panes. HTTP and SOCKS5 proxies without sign-in are supported.')));
      const form=node('form');form.noValidate=true;
      const mode=node('select');mode.id='network-mode';
      for(const [value,label] of [['direct',t('直连','Direct')],['http','HTTP'],['socks5','SOCKS5']]){const option=node('option',null,label);option.value=value;mode.append(option);}
      mode.value=current.proxy.mode;
      const host=node('input');host.id='network-host';host.type='text';host.autocomplete='off';host.spellcheck=false;host.maxLength=254;host.placeholder='proxy.example.org';host.value=current.proxy.host||'';
      const port=node('input');port.id='network-port';port.type='number';port.inputMode='numeric';port.min='1';port.max='65535';port.step='1';port.autocomplete='off';port.value=current.proxy.port===undefined?'':String(current.proxy.port);
      for(const [control,label] of [[mode,t('连接方式','Connection mode')],[host,t('代理主机','Proxy host')],[port,t('端口','Port')]]){
        const row=node('div','field-row'),caption=node('label',null,label);caption.htmlFor=control.id;row.append(caption,control);form.append(row);
      }
      const hint=node('p','subtle',t('主机仅填写域名或 IP 地址，不含协议、端口或路径。端口范围为 1–65535。','Enter a hostname or IP address without a scheme, port or path. Ports range from 1 to 65535.'));hint.id='network-help';host.setAttribute('aria-describedby',hint.id);port.setAttribute('aria-describedby',hint.id);form.append(hint);
      const error=note('','error');error.hidden=true;error.setAttribute('role','alert');form.append(error);
      const actions=node('div','actions'),save=node('button','btn primary',t('保存网络设置','Save network settings'));save.type='submit';save.id='network-save';actions.append(save);form.append(actions);body.append(form);
      const controls=()=>{mode.disabled=save.disabled=reload.disabled=busy;host.disabled=port.disabled=busy||mode.value==='direct';};
      mode.addEventListener('change',controls);controls();
      form.addEventListener('submit',async event=>{
        event.preventDefault();if(busy || !ctx.current())return;error.hidden=true;
        let proxy;
        try {
          if(mode.value!=='direct' && !/^[0-9]{1,5}$/.test(port.value))throw M.fail('invalidProxy');
          proxy=M.proxy(mode.value==='direct'?{mode:'direct'}:{mode:mode.value,host:host.value.trim(),port:Number(port.value)});
        }catch{error.textContent=t('请检查代理方式、主机和端口。不要填写账号密码、网址或代理规则。','Check the proxy mode, host and port. Do not enter credentials, a URL or proxy rules.');error.hidden=false;return;}
        const n=++ticket;busy=true;controls();
        try {
          const saved=M.network(await ctx.call('network.set',{proxy}));if(!live(n))return;
          current=saved;busy=false;render();
          ctx.notify('网络设置已保存。','Network settings saved.');
          body.querySelector?.('#network-save')?.focus();
        }catch(e){if(live(n)){error.textContent=ctx.error(e);error.hidden=false;}}
        finally{if(live(n)){busy=false;controls();}}
      });
    };
    const load=async()=>{
      if(busy || !ctx.current())return;
      const n=++ticket;busy=true;reload.disabled=true;body.replaceChildren(note(t('正在读取网络设置…','Reading network settings…')));
      try{const next=M.network(await ctx.call('network.get'));if(live(n)){current=next;busy=false;render();}}
      catch(e){if(live(n))body.replaceChildren(note(ctx.error(e),'error'));}
      finally{if(live(n)){busy=false;reload.disabled=false;}}
    };
    reload.addEventListener('click',load);
    await load();
  }
  globalThis.NFNetwork=Object.freeze({renderNetwork});
})();
