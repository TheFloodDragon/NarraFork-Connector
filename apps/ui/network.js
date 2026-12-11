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
    let ticket=0,busy=false,current=null,clearCredentials=()=>{};
    const live=n=>n===ticket && ctx.current();
    ctx.onDispose?.(()=>{++ticket;clearCredentials();});
    const reload=node('button','btn',t('重新读取网络设置','Reload network settings'));reload.type='button';head.append(reload);
    const describe=p=>{
      if(p.mode==='direct')return t('直连','Direct');
      const host=p.host.includes(':')?`[${p.host}]`:p.host;
      const route=`${p.mode==='http'?'HTTP':'SOCKS5'} · ${host}:${p.port}`;
      return p.hasCredentials?`${route} · ${t('已配置凭据','Credentials configured')}`:route;
    };
    const render=()=>{
      body.replaceChildren();
      const summary=node('dl','facts');
      summary.append(node('dt',null,t('当前生效','Currently active')),node('dd',null,describe(current.activeProxy)),node('dt',null,t('已保存','Saved')),node('dd',null,describe(current.proxy)));
      const status=note(current.restartRequired?t('已保存。重启应用后生效；当前连接继续使用上方配置。','Saved. Restart the app to apply; current connections keep the configuration above.'):
        t('已保存的配置正在生效。修改后需要重启应用。','The saved configuration is active. Changes require an app restart.'),current.restartRequired?'warning':'');
      status.id='network-status';status.setAttribute('role','status');
      body.append(summary,status);
      const form=node('form');form.noValidate=true;form.autocomplete='off';
      const mode=node('select');mode.id='network-mode';
      for(const [value,label] of [['direct',t('直连','Direct')],['http','HTTP'],['socks5','SOCKS5']]){const option=node('option',null,label);option.value=value;mode.append(option);}
      mode.value=current.proxy.mode;
      const host=node('input');host.id='network-host';host.type='text';host.autocomplete='off';host.spellcheck=false;host.maxLength=254;host.placeholder='proxy.example.org';host.value=current.proxy.host||'';
      const port=node('input');port.id='network-port';port.type='number';port.inputMode='numeric';port.min='1';port.max='65535';port.step='1';port.autocomplete='off';port.value=current.proxy.port===undefined?'':String(current.proxy.port);
      const field=(parent,control,label)=>{
        const row=node('div','field-row'),caption=node('label',null,label);
        caption.htmlFor=control.id;row.append(caption,control);parent.append(row);
      };
      field(form,mode,t('连接方式','Connection mode'));
      field(form,host,t('代理主机','Proxy host'));
      field(form,port,t('端口','Port'));
      const hint=node('p','subtle',t('主机仅填写域名或 IP 地址，不含协议、端口或路径。端口范围为 1–65535。','Enter a hostname or IP address without a scheme, port or path. Ports range from 1 to 65535.'));hint.id='network-help';host.setAttribute('aria-describedby',hint.id);port.setAttribute('aria-describedby',hint.id);form.append(hint);
      const credentials=node('div');
      const username=node('input');username.id='network-username';username.type='text';username.autocomplete='off';username.spellcheck=false;username.maxLength=255;
      const password=node('input');password.id='network-password';password.type='password';password.autocomplete='off';password.maxLength=255;
      clearCredentials=()=>{username.value=password.value='';};
      field(credentials,username,t('代理账号','Proxy username'));
      field(credentials,password,t('代理密码','Proxy password'));
      const credentialsHint=node('p','subtle',current.proxy.hasCredentials ?
        t('代理方式、主机和端口相同时，留空可保留已保存的凭据。填写两项可更换凭据。','Leave both fields blank to keep credentials for the same proxy. Enter both to replace them.') :
        t('代理需要认证时，请填写账号和密码。','Enter both fields if the proxy requires sign-in.'));
      credentialsHint.id='network-credentials-help';
      username.setAttribute('aria-describedby',credentialsHint.id);password.setAttribute('aria-describedby',credentialsHint.id);
      credentials.append(credentialsHint);
      const remove=node('input');remove.id='network-remove-credentials';remove.type='checkbox';
      if(current.proxy.hasCredentials)field(credentials,remove,t('清除已保存的代理凭据','Remove saved proxy credentials'));
      const socksHelp=node('p','subtle',t('带凭据的 SOCKS5 代理用于原生连接。原站窗格支持 HTTP 代理认证。','SOCKS5 sign-in is available for native connections. Original-site panes support HTTP proxy sign-in.'));
      credentials.append(socksHelp);
      form.append(credentials);
      const error=note('','error');error.hidden=true;error.setAttribute('role','alert');form.append(error);
      const actions=node('div','actions'),save=node('button','btn primary',t('保存网络设置','Save network settings'));save.type='submit';save.id='network-save';actions.append(save);form.append(actions);body.append(form);
      const controls=()=>{
        const direct=mode.value==='direct';
        mode.disabled=save.disabled=reload.disabled=busy;
        host.disabled=port.disabled=remove.disabled=busy||direct;
        username.disabled=password.disabled=busy||direct||remove.checked;
        credentials.hidden=direct;
        socksHelp.hidden=mode.value!=='socks5';
      };
      mode.addEventListener('change',()=>{
        if(mode.value==='direct'){clearCredentials();remove.checked=false;}
        controls();
      });
      remove.addEventListener('change',controls);controls();
      form.addEventListener('submit',async event=>{
        event.preventDefault();if(busy || !ctx.current())return;error.hidden=true;
        let proxy;
        try {
          if(mode.value!=='direct' && !/^[0-9]{1,5}$/.test(port.value))throw M.fail('invalidProxy');
          proxy=M.proxy(mode.value==='direct'?{mode:'direct'}:{mode:mode.value,host:host.value.trim(),port:Number(port.value)});
        }catch{error.textContent=t('请检查代理方式、主机和端口。','Check the proxy mode, host and port.');error.hidden=false;return;}
        const request={proxy};
        if(proxy.mode!=='direct'){
          if(remove.checked)request.credentials=null;
          else if(username.value || password.value){
            try{request.credentials=M.proxyCredentials(proxy.mode,{username:username.value,password:password.value});}
            catch{error.textContent=t('账号和密码各需 1–255 个 UTF-8 字节，且不能含控制字符。HTTP 代理账号不能含冒号。','Enter a username and password of 1–255 UTF-8 bytes each without control characters. HTTP proxy usernames cannot contain a colon.');error.hidden=false;return;}
          }
        }
        const n=++ticket;busy=true;controls();
        try {
          const saved=M.network(await ctx.call('network.set',request));if(!live(n))return;
          clearCredentials();
          current=saved;busy=false;render();
          ctx.notify('网络设置已保存。','Network settings saved.');
          body.querySelector?.('#network-save')?.focus();
        }catch(e){if(live(n)){error.textContent=ctx.error(e);error.hidden=false;}}
        finally{if(live(n)){busy=false;controls();}}
      });
    };
    const load=async()=>{
      if(busy || !ctx.current())return;
      const n=++ticket;busy=true;reload.disabled=true;clearCredentials();body.replaceChildren(note(t('正在读取网络设置…','Reading network settings…')));
      try{const next=M.network(await ctx.call('network.get'));if(live(n)){current=next;busy=false;render();}}
      catch(e){if(live(n))body.replaceChildren(note(ctx.error(e),'error'));}
      finally{if(live(n)){busy=false;reload.disabled=false;}}
    };
    reload.addEventListener('click',load);
    await load();
  }
  globalThis.NFNetwork=Object.freeze({renderNetwork});
})();
