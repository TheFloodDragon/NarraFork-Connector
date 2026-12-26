/* Account preferences expose only native metadata. Secrets and startup attempts stay in the host. */
(() => {
  'use strict';
  const mounts = new WeakMap();
  const sources = {
    nativePassword:['原生登录输入','Native sign-in'],
    savedPassword:['系统存储的账号密码','Saved username and password'],
    savedSession:['系统存储的会话','Saved session'],
    webViewSession:['受信任原页会话 · 原生 /me 核验','Trusted original-page session · native /me']
  };
  async function renderAccount(ctx) {
    if (!ctx.current()) return;
    const {root,t,model:M} = ctx, doc = root.ownerDocument;
    const node = (tag,cls,text) => { const el=doc.createElement(tag);if(cls)el.className=cls;if(text!==undefined)el.textContent=text;return el; };
    const note = (text,kind='') => node('p','status-note '+kind,text);
    const keys = ['id','authEpoch','userId','selected','cleanup','loginMode','loginState','url'];
    const scope = ctx.server ? Object.fromEntries(keys.map(k=>[k,ctx.server[k]])) : null;
    const frame=node('div','account-settings'),head=node('div','section-head'),body=node('div');
    let closed=false,serial=0,busy=false,current=null;
    const same = () => scope && ctx.server && keys.every(k=>scope[k]===ctx.server[k]);
    function live(n) {
      if(closed || (n!==undefined && n!==serial) || doc.hidden)return false;
      if(!ctx.current() || !same() || frame.parentNode!==root || root.isConnected===false){dispose();return false;}
      return true;
    }
    function dispose() {
      if(closed)return;closed=true;++serial;current=null;
      doc.removeEventListener?.('visibilitychange',visibility);
      frame.replaceChildren();frame.remove();if(mounts.get(root)===dispose)mounts.delete(root);
    }
    mounts.get(root)?.();mounts.set(root,dispose);root.append(frame);ctx.onDispose?.(dispose);
    if(!ctx.native){frame.append(note(t('浏览器预览不能读取凭证状态或更改启动登录。','Browser preview cannot read credential status or change startup sign-in.')));return;}
    if(!scope || !M.id(scope.id) || !Number.isSafeInteger(scope.authEpoch) || scope.authEpoch<=0 || scope.cleanup || ['locked','cleanup','mismatch'].includes(scope.loginState)) {
      frame.append(note(t('当前账号状态不允许查看或更改凭证设置。解锁设备或完成账号清理后刷新。','Credential settings are unavailable for this account state. Unlock the device or complete account cleanup, then refresh.')));return;
    }
    const reload=node('button','btn',t('刷新凭证状态','Refresh credential status'));reload.type='button';reload.id='account-reload';
    head.append(node('h3','section-title',t('凭证与启动登录','Credentials and startup sign-in')),reload);
    frame.append(head,body,
      node('p','subtle',t('首次由本人在原生窗口确认后，宿主仅从当前受信任原页读取 narrafork_token 候选，向同一挂载的 /me 独立核验；同一服务器分区内可自动复核。页面自称登录不代表已验证。','After your first confirmation in a native dialog, the host reads only the narrafork_token candidate from the current trusted original page and independently verifies it with /me on the same mount. It can reverify within the same server partition. A page claiming to be signed in is not proof.')),
      node('p','subtle',t('保存的会话及本人主动保存的完整用户名与密码由系统凭据存储保护。此管理页只显示状态，不接触明文凭据，也不会根据账号标识推测登录用户名。','Saved sessions and complete username/password pairs you explicitly choose to save are protected by the system credential store. This manager displays status only; it does not receive plaintext credentials or infer a login username from the account ID.')),
      node('p','subtle',t('注销或移除本站会清理其系统凭据、Cookie 和网页存储，并使旧会话失效。断开连接或关闭原页不会清除这些数据。','Signing out of or removing this server clears its system credentials, cookies and web storage and invalidates the old session. Disconnecting or closing the original page does not clear these data.')));
    function inspect(data) {
      const safe=M.accountMetadata(data);
      if(safe.serverId!==scope.id || safe.authEpoch!==scope.authEpoch)throw M.fail('invalidCoreReply');
      return safe;
    }
    function render() {
      body.replaceChildren();
      const facts=node('dl','facts'),source=current.credentialSource===null?t('尚无核验来源记录','No verified session source recorded'):t(...sources[current.credentialSource]);
      for(const [label,value] of [
        [t('最近会话凭证来源','Last session credential source'),source],
        [t('用户名与密码','Username and password'),current.credentialsSaved?t('已完整保存于系统凭据存储','Complete pair saved in the system credential store'):t('未保存完整账号密码','No complete pair saved')],
        [t('账号密码保存来源','Saved pair source'),current.savedCredentialsSource==='nativePassword'?t('原生登录后由本人主动保存','Explicitly saved after native sign-in'):t('无','None')],
        [t('本次启动资格','Eligibility for this launch'),current.startupEligible?t('已满足核心启动候选条件','Core startup eligibility confirmed'):t('当前未获启动登录许可','Not currently eligible for startup sign-in')],
        [t('本次启动尝试','Attempt this launch'),current.startupAttempted?t('已使用一次机会；不自动重试','Attempt consumed; no automatic retry'):t('尚未尝试','Not attempted')]
      ])facts.append(node('dt',null,label),node('dd',null,value));
      const provenance=node('p','subtle',t('凭证来源及保存状态不是登录授权；当前身份以原生 /me 核验状态为准。','Credential provenance and storage status are not sign-in grants. Current identity follows native /me verification.'));
      const row=node('div','field-row'),label=node('label',null,t('启动时自动登录','Sign in automatically at startup')),toggle=node('input');
      toggle.id='account-startup-auto-login';toggle.type='checkbox';toggle.setAttribute('role','switch');label.htmlFor=toggle.id;
      const help=node('p','subtle',t('此开关默认开启，但只对本人主动完整保存的用户名与密码生效。每台服务器每次应用启动仅在前台、已解锁且在线时最多尝试一次；不会后台登录、自动处理额外验证或循环重试。关闭后，不会因再次保存凭据自动开启。','This preference defaults to on, but applies only to a complete username/password pair you explicitly saved. Each server gets at most one attempt per app launch, only while foreground, unlocked and online. It does not sign in in the background, complete additional verification or retry in a loop. Saving credentials again does not re-enable a disabled preference.'));
      help.id='account-startup-help';toggle.setAttribute('aria-describedby',help.id);row.append(label,toggle);
      const status=note(current.startupAutoLogin ? current.startupAttempted ?
        t('本次启动机会已使用。结果以当前登录状态为准，需要时请手动登录。','This launch’s attempt was used. Check the current sign-in state; sign in manually if needed.') : current.startupEligible ?
        t('已开启；由原生宿主在满足前台解锁条件时执行一次。管理页不会发起启动尝试。','Enabled; the native host performs one attempt when foreground and unlocked. This manager does not start that attempt.') : current.credentialsSaved ?
        t('已开启，但当前未满足本次启动条件；此管理页不会补发自动登录。','Enabled, but the conditions for this launch are not currently met. This manager will not start an extra automatic sign-in.') :
        t('已开启，但没有主动保存的完整账号密码，因此不会自动登录。开启此开关不代表同意保存密码。','Enabled, but no explicitly saved complete pair is available, so automatic sign-in will not run. Enabling this preference does not consent to saving a password.') :
        t('已关闭启动自动登录。已存凭据保持不变，仍可手动登录。','Startup sign-in is disabled. Saved credentials are unchanged and manual sign-in remains available.'));
      status.id='account-startup-status';status.setAttribute('role','status');
      const error=note('','error');error.hidden=true;error.setAttribute('role','alert');
      body.append(facts,provenance,row,help,status,error);
      const controls=()=>{toggle.checked=current.startupAutoLogin;toggle.setAttribute('aria-checked',String(toggle.checked));toggle.disabled=reload.disabled=busy;};
      controls();
      toggle.addEventListener('change',async()=>{
        if(!live() || busy || !body.contains(toggle))return;
        const wanted=toggle.checked;if(wanted===current.startupAutoLogin)return;
        const ticket=++serial;busy=true;toggle.disabled=reload.disabled=true;toggle.setAttribute('aria-checked',String(wanted));error.hidden=true;
        try {
          const reply=await ctx.call('account.configure',{serverId:scope.id,authEpoch:scope.authEpoch,startupAutoLogin:wanted});
          if(!live(ticket))return;
          const saved=inspect(reply);if(saved.startupAutoLogin!==wanted)throw M.fail('invalidCoreReply');
          current=saved;busy=false;render();body.querySelector?.('#account-startup-auto-login')?.focus();
          ctx.notify('启动登录偏好已保存。','Startup sign-in preference saved.');
        }catch(e){if(live(ticket)){error.textContent=ctx.error(e)+t(' 保存结果尚未确认，请刷新凭证状态。',' The save result is unconfirmed. Refresh credential status.');error.hidden=false;}}
        finally{if(live(ticket)){busy=false;controls();}}
      });
    }
    async function load() {
      if(!live() || busy)return;
      const ticket=++serial;busy=true;current=null;reload.disabled=true;
      body.replaceChildren(note(t('正在读取凭证状态…','Reading credential status…')));
      try{const reply=await ctx.call('account.get',{serverId:scope.id});if(live(ticket)){current=inspect(reply);busy=false;render();}}
      catch(e){if(live(ticket))body.replaceChildren(note(ctx.error(e),'error'));}
      finally{if(live(ticket)){busy=false;reload.disabled=false;}}
    }
    function visibility() {
      if(doc.hidden){++serial;busy=false;current=null;body.replaceChildren();reload.disabled=true;}
      else return load();
    }
    doc.addEventListener?.('visibilitychange',visibility);reload.addEventListener('click',load);
    await load();
  }
  globalThis.NFAccount=Object.freeze({renderAccount});
})();
