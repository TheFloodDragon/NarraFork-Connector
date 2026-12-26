(function () {
  'use strict';

  const panels = new WeakMap();
  const own = (object, key) => Object.prototype.hasOwnProperty.call(object, key);
  const record = value => value !== null && typeof value === 'object' && !Array.isArray(value);
  const uint = value => Number.isSafeInteger(value) && value >= 0;
  const opaque = value => typeof value === 'string' && /^[0-9a-f]{32}$/.test(value);
  const invalidReply = () => Object.assign(new Error(), { code: 'invalidCoreReply' });

  // The shell owns the page header. A new mount also invalidates listeners and pending reads on the old one.
  function mount(ctx) {
    if (!ctx.current()) return null;
    const root = ctx.root;
    const node = (tag, cls, text) => {
      const el = root.ownerDocument.createElement(tag);
      if (cls) el.className = cls;
      if (text !== undefined) el.textContent = text;
      return el;
    };
    const old = panels.get(root);
    if (old && old.parentNode === root) old.remove();
    const body = node('div', 'stack');
    panels.set(root, body);
    root.append(body);
    const current = () => ctx.current() && panels.get(root) === body && body.parentNode === root;
    function button(caption, action, symbol, primary = false, iconOnly = false) {
      const el = node('button', iconOnly ? 'icon-btn' : primary ? 'btn primary' : 'btn');
      el.type = 'button';
      el.title = caption;
      el.setAttribute('aria-label', caption);
      if (symbol) {
        const image = node('img', 'icon');
        image.src = 'icons/' + symbol + '.svg';
        image.alt = '';
        image.width = image.height = 18;
        el.append(image);
      }
      if (!iconOnly) el.append(node('span', '', caption));
      el.addEventListener('click', () => {
        if (!el.disabled && current() && body.contains(el)) return action();
      });
      return el;
    }
    function message(text, error) {
      const el = node('p', error ? 'status-note error' : 'status-note', text);
      el.setAttribute('role', error ? 'alert' : 'status');
      return el;
    }
    return { ctx, node, body, current, button, message, t: ctx.t };
  }


  function problem(p, e, retry, caption) {
    const { body, button, message } = p;
    body.replaceChildren(message(p.ctx.error(e), true), button(caption, retry, 'refresh-cw'));
  }
  const groups = [
    ['desktop', '窗口与托盘', 'Windows and tray', [
      ['keepRunningOnClose', '关闭窗口后仍在后台运行', 'Keep running after closing the last window'],
      ['askOnClose', '关闭最后一个窗口时', 'When closing the last window'],
      ['openMode', '默认打开方式', 'Default opening mode']
    ]],
    ['webLoading', '网页加载', 'Web page loading', [
      ['preloadWebPage', '预加载网页', 'Preload web pages'],
      ['backgroundWebRendering', '后台渲染', 'Background rendering']
    ]],
    ['keys', '快捷键', 'Shortcuts', [
      ['keySave','保存设置','Save settings'], ['keySearch','叙述者搜索','Search narrator'],
      ['keyNextTab','下一个标签','Next tab'], ['keyPrevTab','上一个标签','Previous tab'],
      ['keyCloseTab','关闭标签','Close tab'], ['keyDownloads','打开下载中心','Open download center']
    ]],
    ['appearance', '外观与窗口', 'Appearance and windows', [
      ['language', '界面语言', 'Interface language'], ['theme', '主题', 'Theme'],
      ['reduceMotion', '减弱动效', 'Reduce motion'], ['shortcutMode', '键盘快捷键', 'Keyboard shortcuts'],
      ['maxPanes', '活窗总数上限', 'Live pane limit'],
      ['restoreSelected', '启动时恢复已选择的 NF', 'Restore selected servers on startup']
    ]],
    ['sync', '后台同步', 'Background sync', [
      ['background', '允许后台同步', 'Allow background sync'], ['status', '状态与提醒', 'Status and alerts'],
      ['autoFollowActive', '自动跟踪活跃叙述者', 'Automatically follow active narrators'],
      ['autoFollowUnread', '同步已完成但未读的叙述者', 'Sync completed unread narrators'],
      ['messages', '叙述者消息正文', 'Narrator messages'], ['chat', '聊天室', 'Chat rooms'],
      ['review', '知识审核摘要', 'Knowledge review summaries']
    ]],
    ['device', '设备限制', 'Device restrictions', [
      ['pauseAll', '暂停所有 NF 的后台同步', 'Pause background sync for all servers'],
      ['unmeteredOnly', '仅在非计量网络同步', 'Sync only on unmetered networks'],
      ['chargingOnly', '仅在充电时同步', 'Sync only while charging'],
      ['respectPowerSaving', '省电时暂停同步', 'Pause sync in power saving mode']
    ]],
    ['notifications', '通知与声音', 'Notifications and sound', [
      ['systemNotifications', '系统通知总开关', 'System notifications'],
      ['notifyServer', '服务器事件提醒', 'Server event alerts'],
      ['notifyDone', '任务完成提醒', 'Completion alerts'],
      ['allowApprove', '在通知中同意或拒绝普通权限请求', 'Allow permission decisions from notifications'],
      ['notifyWaiting', '等待提醒', 'Waiting alerts'], ['notifyChat', '聊天提醒', 'Chat alerts'],
      ['notifyOutline', '大纲提醒', 'Outline alerts'], ['notifyPlan', '计划提醒', 'Plan alerts'],
      ['quickOutline', '允许在通知中同意大纲变更', 'Allow outline approval from notifications'], ['quickPlan', '允许在通知中同意计划', 'Allow plan approval from notifications'],
      ['sound', '通知声音', 'Notification sound']
    ]],
    ['cache', '缓存与隐私', 'Cache and privacy', [
      ['cacheMessages', '缓存消息正文', 'Cache message bodies'],
      ['privateBudgetMiB', '全机私有缓存上限（MiB）', 'Device private cache limit (MiB)'],
      ['messageBudgetMiB', '每个 NF 的消息上限（MiB）', 'Message limit per server (MiB)'],
      ['retentionDays', '消息保留天数', 'Message retention (days)'],
      ['offlineLeaseMinutes', '离线可读时限（分钟）', 'Offline reading limit (minutes)']
    ]],
    ['sounds', '提醒音效', 'Alert sounds', [
      ['soundMasterMuted','全部提醒静音','Mute all alerts'], ['soundMasterVolume','主音量','Master volume'],
      ...[['Done','叙述者完成','Completion'],['Waiting','叙述者等待','Waiting'],['Chat','聊天','Chat'],['Error','错误','Error'],['Download','下载完成','Download']].flatMap(([id, zh, en]) => [
        ['soundVolume'+id, zh+'音量', en+' volume'], ['soundTone'+id, zh+'音色', en+' tone']
      ])
    ]],
    ['limits', '同步数量', 'Sync limits', [
      ['hotLimit', '正文会话数上限', 'Message session limit'], ['activityLimit', '状态会话数上限', 'Status session limit']
    ]]
  ];
  // Retired entries remain on the native wire so existing databases keep loading.
  // They have no executable UI path and must not be erased by a visible-settings reset.
  const retiredKeys = new Set([
    'git', 'tasks', 'prefetch', 'gitLimit', 'gitIntervalSeconds', 'taskIntervalSeconds',
    'accelerate', 'publicBudgetMiB', 'notifyReview',
    'soundVolumeReview', 'soundToneReview', 'restoreLayout',
    'quietEnabled', 'quietStart', 'quietEnd'
  ]);
  const labels = new Map(groups.flatMap(group => group[3].map(([key, zh, en]) => [key, [zh, en]])));
  const webLoadingKeys = new Set(groups.find(group => group[0] === 'webLoading')[3].map(row => row[0]));
  const requiredScopes = new Map([['systemNotifications','globalOnly'],['notifyServer','both'],['notifyOutline','both'],['notifyPlan','both'],['quickOutline','both'],['quickPlan','both']]);
  const appearance = ['language', 'theme', 'reduceMotion', 'shortcutMode', 'maxPanes'];
  const closeKeys = ['askOnClose', 'keepRunningOnClose'];
  const singleLabels = {pauseAll:['暂停后台同步','Pause background sync'],messageBudgetMiB:['消息上限（MiB）','Message limit (MiB)']};
  const settingLabels = (standalone,key) => standalone && own(singleLabels,key) ? singleLabels[key] : labels.get(key);
  const sync = new Set(groups.find(group => group[0] === 'sync')[3].map(row => row[0]));
  const volumeKey = key => key === 'soundMasterVolume' || key.startsWith('soundVolume');
  const enumLabels = {
    system: ['跟随系统', 'System'], light: ['浅色', 'Light'], dark: ['深色', 'Dark'],
    'zh-CN': ['简体中文', 'Simplified Chinese'], en: ['英语', 'English'],
    standard: ['标准', 'Standard'], disabled: ['停用', 'Disabled'], tab:['主窗口标签','Main window tab'], window:['独立窗口','Separate window'],
    ask: ['每次询问', 'Ask every time'], exit: ['退出应用', 'Exit app'], tray: ['留在托盘', 'Keep in tray'],
    off: ['关闭', 'Off'], current: ['仅当前查看页面', 'Current page only'], all: ['所有已打开页面', 'All open pages'],
    chime:['和弦','Chime'], bell:['铃声','Bell'], pulse:['短音','Pulse']
  };
  const sources = { builtin: ['内置默认', 'Built-in default'], global: ['本机全局', 'Device default'], server: ['此 NF 覆盖', 'Server override'] };
  const reasons = {
    notSelected: ['未选择此 NF', 'Server not selected'], backgroundOff: ['后台同步已关闭', 'Background sync is off'],
    pausedAll: ['本机已暂停全部后台', 'Background sync paused for all servers'], locked: ['设备已锁定', 'Device locked'],
    offline: ['当前离线', 'Offline'], ineligible: ['系统未允许后台运行', 'Background execution not allowed'],
    metered: ['正在使用计量网络', 'Metered network'], notCharging: ['设备未在充电', 'Device not charging'],
    powerSaving: ['正在省电', 'Power saving mode'], identityUnverified: ['当前身份未验证', 'Identity not verified'],
    systemNotificationsOff: ['本机系统通知已关闭', 'System notifications are off on this device'],
    notifyServerOff: ['服务器事件提醒已关闭', 'Server event alerts are off'],
    globalCeiling: ['受本机全局上限约束', 'Limited by the device ceiling'],
    gitLimitZero: ['Git 工作区上限为零', 'Git workspace limit is zero'], accelerationOff: ['公共资源加速已关闭', 'Public asset acceleration is off'],
    publicBudgetZero: ['公共资源预算为零', 'Public asset budget is zero'], notificationPermissionDenied: ['系统未授权通知', 'Notification permission denied']
  };
  function reasonText(t, codes) {
    return [...new Set(codes.map(code => own(reasons, code) ? t(...reasons[code]) : t('其他原生限制', 'Other native restriction')))].join(t('；', '; '));
  }
  const loginStates = new Set(['locked','cleanup','disconnected','offline','checking','verified','unverified','webUnknown','signedOut','mfa','expired','unavailable','mismatch']);
  const loginModes = new Set([null,'web','native']);
  const loginLabels = {
    locked:['设备已锁定','Device locked'], cleanup:['正在清理','Being removed'], disconnected:['未连接','Disconnected'],
    offline:['离线','Offline'], checking:['正在检查登录状态','Checking login status'], verified:['已验证','Verified'],
    unverified:['身份未验证','Identity unverified'], webUnknown:['网页登录状态未知','Web login status unknown'],
    signedOut:['未登录','Signed out'], mfa:['需要额外验证','Additional verification required'],
    expired:['登录已过期','Login expired'], unavailable:['登录状态不可用','Login status unavailable'], mismatch:['身份不匹配','Identity mismatch']
  };
  function validLoginMetadata(server) {
    return !!server && loginStates.has(server.loginState) && loginModes.has(server.loginMode) &&
      (server.verifiedAt === null || uint(server.verifiedAt));
  }
  function verifiedLogin(server) { return validLoginMetadata(server) && server.loginState==='verified' && server.selected===true && server.cleanup===null && uint(server.authEpoch) && server.authEpoch>0 && typeof server.userId==='string' && server.userId.trim()!==''; }
  function loginText(t, server) {
    if (!validLoginMetadata(server)) return t('登录状态不可用；不会根据账号标识推断已登录。','Login status unavailable; sign-in is not inferred from an account identifier.');
    const [zh,en]=loginLabels[server.loginState];
    const mode=server.loginMode==='web'?t('网页登录','Web login'):server.loginMode==='native'?t('原生登录','Native login'):'';
    return t(`登录状态：${zh}${mode?' · '+(server.loginMode==='web'?'网页登录':'原生登录'):''}`,`Login status: ${en}${mode?' · '+mode:''}`);
  }

  // The native resolver owns types, platform limits and per-server ceilings. Never guess an editor range.
  function rules(row) {
    const { type } = row;
    if (type === 'boolean') return { type };
    if (type === 'shortcut' && globalThis.NFShortcuts) return { type };
    if (type === 'integer') {
      const { min, max } = row;
      if (!uint(min) || !uint(max) || min > max) throw invalidReply();
      return { type, min, max };
    }
    if (type === 'choice') {
      const opts = row.choices;
      if (!Array.isArray(opts) || !opts.length || !opts.every(v => typeof v === 'string' && own(enumLabels, v))) throw invalidReply();
      return { type, opts };
    }
    throw invalidReply();
  }
  function validValue(rule, value) {
    if (rule.type === 'shortcut') return value === '' || globalThis.NFShortcuts.valid(value);
    if (rule.type === 'choice') return rule.opts.includes(value);
    return rule.type === 'integer' ? uint(value) : typeof value === 'boolean';
  }
  function validReasons(values) { return Array.isArray(values) && values.every(v => typeof v === 'string'); }
  function snapshot(data, scope) {
    if (!record(data) || data.scope !== scope.scope || data.serverId !== (scope.serverId ?? null) ||
        !uint(data.revision) || !record(data.settings) || !validReasons(data.blockedReasons)) throw invalidReply();
    const rows = new Map();
    let unknown = false;
    for (const [key, r] of Object.entries(data.settings)) {
      if (retiredKeys.has(key)) continue;
      if (!labels.has(key)) { unknown = true; continue; }
      if (!record(r) || !['globalOnly', 'both'].includes(r.scope)) throw invalidReply();
      if (own(r,'supported') && r.supported !== true) continue;
      if (own(r,'category') && r.category !== categoryOf(key)?.id) throw invalidReply();
      if (own(r,'advanced') && typeof r.advanced !== 'boolean') throw invalidReply();
      if (webLoadingKeys.has(key) && r.scope !== 'globalOnly') throw invalidReply();
      if (requiredScopes.has(key) && r.scope !== requiredScopes.get(key)) throw invalidReply();
      if (scope.scope === 'server' && r.scope === 'globalOnly') continue;
      if (typeof r.source !== 'string' || !own(sources, r.source) || typeof r.active !== 'boolean' || !validReasons(r.blockedReasons)) throw invalidReply();
      const rule = rules(r);
      if (!validValue(rule, r.value) || !validValue(rule, r.parentValue) ||
          (rule.type === 'integer' && (r.value < rule.min || r.value > rule.max)) ||
          (r.override !== null && !validValue(rule, r.override)) ||
          (r.override !== null) !== (r.source === scope.scope) || (scope.scope === 'global' && r.source === 'server')) throw invalidReply();
      rows.set(key, { advanced: r.advanced ?? advanced.has(key), value: r.value, parentValue: r.parentValue, override: r.override, source: r.source, scope:r.scope,
        editable:[data,r].every(v=>(!own(v,'editable')||v.editable===true)&&(!own(v,'readOnly')||v.readOnly===false)),
        active: r.active, blockedReasons: r.blockedReasons, rule });
    }
    if (!rows.size) throw invalidReply();
    return { revision: data.revision, blockedReasons: data.blockedReasons, rows, unknown };
  }
  function display(t, key, v) {
    if (key.startsWith('key')) return v || t('未绑定', 'Unassigned');
    if (volumeKey(key)) return `${v}%`;
    if (typeof v === 'boolean') return v ? t('开启', 'On') : t('关闭', 'Off');
    if (typeof v === 'string') return t(...enumLabels[v]);
    return String(v);
  }

  function editor(p, key, row, server, save, cancel, _rows, initial=undefined) {
    const { node, t, button } = p;
    const label = t(...settingLabels(p.ctx.standalone,key));
    const box = node('div', 'field-row');
    const mode = node('select', 'select');
    mode.setAttribute('aria-label', label);
    const option = (value, caption) => { const o = node('option', '', caption); o.value = value; mode.append(o); };
    const parent = display(t, key, row.parentValue);
    option('', server ? t(`继承全局值：${parent}`, `Inherit device value: ${parent}`) : t(`使用内置值：${parent}`, `Use built-in value: ${parent}`));
    const { rule } = row;
    let number;
    if (rule.type === 'integer') {
      option('custom', t('自定义', 'Custom'));
      number = node('input', 'field');
      number.type = 'number';
      number.min = String(rule.min);
      number.max = String(rule.max);
      number.step = '1';
      const value = initial??row.override??row.value;
      number.value = String(value);
      number.setAttribute('aria-label', t(`${label}：自定义值`, `${label}: custom value`));
    } else {
      for (const v of (rule.type === 'boolean' ? [true, false] : rule.opts)) option(String(v), display(t, key, v));
    }
    mode.value = initial===undefined?(row.override===null?'':number?'custom':String(row.override)):initial===null?'':number?'custom':String(initial);
    const hint = node('span', 'subtle');
    const range = number ? `${number.min}–${number.max}` : '';
    function read() {
      if (mode.value === '') return null;
      if (!number) {
        if (rule.type === 'choice') return rule.opts.includes(mode.value) ? mode.value : undefined;
        return mode.value === 'true' ? true : mode.value === 'false' ? false : undefined;
      }
      if (mode.value !== 'custom') return undefined;
      const raw = number.value;
      if (!/^\d+$/.test(raw)) return undefined;
      const v = Number(raw);
      return uint(v) && v >= rule.min && v <= rule.max ? v : undefined;
    }
    const requestSave = () => {
      if (!p.current() || !p.body.contains(box) || submit.disabled) return false;
      const v = read();
      if (v !== undefined && v !== row.override) return save(v);
      return false;
    };
    const submit = button(t('保存', 'Save'), requestSave, 'save', true);
    function syncInput() {
      if (number) {
        number.disabled = mode.value !== 'custom';
        number.hidden = number.disabled;
        hint.hidden = number.disabled;
        hint.textContent = volumeKey(key) ? `${number.value}%` : read() === undefined ? t(`请输入范围内的值：${range}`, `Enter a value in the range ${range}`) : t(`范围：${range}`, `Range: ${range}`);
        number.setAttribute('aria-invalid', String(!number.disabled && read() === undefined));
      }
      const v = read();
      submit.disabled = v === undefined || v === row.override;
    }
    mode.addEventListener('change', syncInput);
    if (number) number.addEventListener('input', syncInput);
    box.append(mode);
    if (number) box.append(number, hint);
    box.append(submit, button(t('取消', 'Cancel'), cancel, 'x'));
    syncInput();
    return { box, mode, save:requestSave };
  }

  function volumeControl(p,key,row,server,save,blocked,initial=undefined) {
    const {node,t,button,current,body}=p, box=node('div','settings-volume'), control=node('input','settings-volume-slider');
    const {min,max}=row.rule, valid=value=>uint(value)&&value>=min&&value<=max;
    control.type='range';control.min=String(min);control.max=String(max);control.step='1';
    const proposed=initial===null?row.parentValue:initial??row.override??row.value;
    control.value=String(valid(proposed)?proposed:row.value);control.disabled=blocked||!row.editable;
    control.setAttribute('aria-label',t(...labels.get(key)));control.setAttribute('data-setting-instant','true');control.setAttribute('data-setting-volume','true');
    const amount=node('output','settings-volume-value');amount.setAttribute('aria-hidden','true');
    const read=()=>/^\d+$/.test(control.value)&&valid(Number(control.value))?Number(control.value):undefined;
    const live=()=>!control.disabled&&current()&&body.contains(control);
    function displayAmount() {
      const value=read();amount.textContent=value===undefined?'—':`${value}%`;
      control.setAttribute('aria-invalid',String(value===undefined));
      if(value!==undefined)control.setAttribute('aria-valuetext',`${value}%`);
    }
    let gesture='',original=control.value,displayed=control.value,canceled=false;
    const adjustingKeys=new Set(['ArrowLeft','ArrowRight','ArrowUp','ArrowDown','Home','End','PageUp','PageDown']);
    const commit=baseline=>{
      if(!live())return;const value=read();
      if(value===undefined||value===Number(baseline))return;
      displayed=control.value;
      if(value!==row.override&&!(row.override===null&&value===row.value))return save(value);
    };
    const begin=kind=>{if(live()&&!gesture){original=control.value;gesture=kind;canceled=false;}};
    const finish=()=>{const baseline=original;gesture='';return commit(baseline);};
    const cancel=()=>{if(!gesture)return;gesture='';canceled=true;if(live()){control.value=original;displayed=original;displayAmount();}};
    control.addEventListener('input',()=>{if(live()){canceled=false;displayAmount();}});
    control.addEventListener('pointerdown',()=>begin('pointer'));
    control.addEventListener('pointerup',()=>{if(gesture==='pointer')return finish();});
    control.addEventListener('pointercancel',cancel);
    control.addEventListener('keydown',event=>{if(adjustingKeys.has(event.key)&&!event.isComposing)begin('keyboard');});
    control.addEventListener('keyup',event=>{if(gesture==='keyboard'&&adjustingKeys.has(event.key))return finish();});
    control.addEventListener('blur',()=>{if(gesture==='keyboard')return finish();if(gesture==='pointer')cancel();});
    control.addEventListener('change',()=>{
      if(gesture==='keyboard')return;
      const baseline=gesture==='pointer'?original:displayed;gesture='';
      if(canceled){canceled=false;return;}
      return commit(baseline);
    });
    box.append(control,amount);
    if(row.override!==null) {
      const restore=button(server?t('恢复继承：'+labels.get(key)[0],'Restore inheritance: '+labels.get(key)[1]):
        t('恢复内置默认：'+labels.get(key)[0],'Restore built-in default: '+labels.get(key)[1]),()=>save(null),'rotate-ccw',false,true);
      restore.disabled=control.disabled;box.append(restore);
    }
    displayAmount();return {box,control};
  }

  // Common controls commit only their own explicit override; inherit is a null patch.
  function instantControl(p,key,row,server,save,blocked) {
    const {node,t,button,current,body}=p, captions=settingLabels(p.ctx.standalone,key), label=t(...captions);
    const box=node('div','settings-instant'), disabled=blocked||!row.editable;
    const live=control=>!control.disabled&&current()&&body.contains(control);
    let control;
    if (row.rule.type==='boolean'&&!server) {
      const toggle=node('label','settings-toggle');control=node('input','settings-switch');control.type='checkbox';
      control.setAttribute('role','switch');control.setAttribute('aria-label',label);control.checked=row.value;control.disabled=disabled;
      toggle.append(control,node('span','subtle',display(t,key,row.value)));box.append(toggle);
      control.addEventListener('change',()=>{if(live(control)&&control.checked!==row.value)return save(control.checked);});
      if(row.override!==null) {
        const reset=button(t('恢复内置默认：'+captions[0],'Restore built-in default: '+captions[1]),()=>save(null),'rotate-ccw',false,true);
        reset.disabled=disabled;box.append(reset);
      }
    } else {
      control=node('select','settings-inline-select');control.setAttribute('aria-label',label);control.disabled=disabled;
      const add=(value,caption)=>{const option=node('option','',caption);option.value=value;control.append(option);};
      const parent=display(t,key,row.parentValue);
      add('',server?t(`继承全局值：${parent}`,`Inherit device value: ${parent}`):t(`使用内置值：${parent}`,`Use built-in value: ${parent}`));
      for(const value of row.rule.type==='boolean'?[true,false]:row.rule.opts)add(String(value),display(t,key,value));
      control.value=row.override===null?'':String(row.override);box.append(control);
      control.addEventListener('change',()=>{
        if(!live(control))return;
        const raw=control.value, value=raw===''?null:row.rule.type==='boolean'?raw==='true'?true:raw==='false'?false:undefined:row.rule.opts.includes(raw)?raw:undefined;
        if(value!==undefined&&value!==row.override)return save(value);
      });
    }
    control.setAttribute('data-setting-instant','true');
    return {box,control};
  }
  // These are the desktop reader's runtime caps, not new editable policy limits.
  function trackingHint(t, rows) {
    const limit=t('桌面运行上限：正文 12 个会话，总跟踪 48 个会话。状态总量至少包含正文预算。','Desktop runtime caps: 12 message sessions and 48 total tracked sessions. The total includes the message budget.');
    const hot=rows.get('hotLimit'), total=rows.get('activityLimit');
    if (hot?.rule.type!=='integer'||total?.rule.type!=='integer'||!uint(hot.value)||!uint(total.value)) return limit;
    const messages=Math.min(hot.value,12), tracking=Math.min(Math.max(total.value,hot.value),48);
    return limit+' '+t(`当前运行预算：正文 ${messages} 个，总跟踪 ${tracking} 个。`,`Current runtime budget: ${messages} message sessions and ${tracking} total tracked sessions.`);
  }
  const keysFor = group => groups.find(row => row[0] === group)[3].map(row => row[0]);
  // Policy keys stay on the native wire. This catalog controls presentation only.
  const categories = [
    {id:'appearance', icon:'palette', name:['外观','Appearance'], hint:['主题、语言、减少动效','Theme, language and reduced motion'], terms:'theme language dark light 深色 浅色', keys:['theme','language','reduceMotion'], device:true},
    {id:'network', icon:'network', name:['连接与代理','Connections and proxy'], hint:['直连、代理与启动时恢复','Direct connection, proxy and startup'], terms:'http socks5 proxy 全局 端口 直连 网络 重启', keys:['restoreSelected'], device:true},
    {id:'workspace', icon:'monitor', name:['窗口与网页','Windows and web pages'], hint:['窗口、网页加载与快捷键','Windows, web page loading and shortcuts'], terms:'layout windows keyboard shortcuts preload webview rendering 窗口 快捷键 托盘 询问 退出 页面 预加载 后台渲染 tray exit', keys:[...keysFor('desktop'),'maxPanes','shortcutMode',...keysFor('keys'),...keysFor('webLoading')]},
    {id:'sync', icon:'refresh-cw', name:['同步与跟踪','Sync and tracking'], hint:['自动发现、同步内容与运行条件','Automatic discovery, synced content and run conditions'], terms:'sync background tracking capacity limit 后台 跟踪 暂停 数量 上限', keys:[...keysFor('sync'),...keysFor('device'),...keysFor('limits')]},
    {id:'notifications', icon:'radio-tower', name:['通知与声音','Notifications and sound'], hint:['事件提醒、音量与音色','Alerts, volume and tones'], terms:'notification sound volume tones 通知 提醒 静音 音效 音量', keys:[...keysFor('notifications'),...keysFor('sounds')]},
    {id:'storage', icon:'hard-drive', name:['隐私与存储','Privacy and storage'], hint:['缓存正文、离线时限与数据配额','Cached messages, offline time limits and data quotas'], terms:'cache storage privacy retention quota budget 数据 隐私 用量 离线 缓存 配额 清理', keys:keysFor('cache')},
    {id:'about', icon:'info', name:['关于与维护','About and maintenance'], hint:['本机诊断摘要与数据说明','Local diagnostic summary and data handling'], terms:'diagnostics about export 诊断 导出 版本', keys:[], device:true}
  ];
  const advanced = new Set([
    ...keysFor('device'), ...keysFor('limits'), ...keysFor('keys'),
    ...keysFor('sounds').filter(key => !key.startsWith('soundMaster')),
    'maxPanes','privateBudgetMiB','messageBudgetMiB','retentionDays'
  ]);
  const categoryOf = key => categories.find(category => category.keys.includes(key));
  const matches = (value, query) => value.toLocaleLowerCase().includes(query);
  function scopeInfo(p, server) {
    const { t, node } = p;
    const info = node('div', 'setting-info');
    if (p.ctx.standalone) {
      info.append(node('p', 'subtle', t('唯一受管服务与本机工作台使用同一份设置。不会更改原工作页的业务设置。', 'One settings profile serves the managed service and local workspace. Original work page settings stay unchanged.')));
    } else if (!server) {
      info.append(node('p', 'subtle', t('本机默认值适用于未单独覆盖的 NF。不会更改原站设置。', 'Device defaults apply to servers without an override. Original site settings stay unchanged.')));
    } else {
      info.append(node('strong', '', t(`仅此 NF：${server.name}`, `This server only: ${server.name}`)));
      try {
        const u = new URL(server.url);
        if (['https:', 'http:'].includes(u.protocol) && !u.username && !u.password && !u.search && !u.hash) info.append(node('p', 'subtle', u.origin + u.pathname));
      } catch { /* Only canonical mount addresses belong in this view. */ }
      info.append(node('p', 'subtle', loginText(t, server)));
    }
    return info;
  }

  // Describe the Windows channel only. Preferences and per-account approval are separate gates.
  function windowsNotificationStatus(t, facts, policyBlocked) {
    const unknown = () => [t('无法读取状态','Status unavailable'),
      t('暂时无法确认 Windows 通知状态。请重新检测。','Could not verify Windows notification status. Check again.')];
    if (facts.elevated === true) return [t('正以管理员身份运行','Running as administrator'),
      t('请从托盘完全退出，再以普通权限启动 Connector。','Exit Connector from the tray, then start it again without administrator privileges.')];
    if (facts.elevated !== false) return unknown();
    if (facts.identityValid === false) return [t('通知注册未通过验证','Notification registration not verified'),
      t('请从开始菜单以普通权限启动已安装的版本。若直接运行了单独的 EXE，或快捷方式已损坏，请用对应版本的安装器安装或修复。',
        'Launch the installed app from Start without administrator privileges. If you ran the EXE without installing it or the shortcut is broken, use the matching installer to install or repair the app.')];
    if (facts.identityValid !== true) return unknown();
    if (facts.coldActivationRegistered === false) return [t('通知服务尚未就绪','Notification handler not ready'),
      t('安装信息已验证。请稍后重新检测；如果仍未就绪，请完全退出并重启 Connector。',
        'The installation was verified. Check again shortly. If still unavailable, quit and restart Connector.')];
    switch (facts.permissionState) {
      case 'disabledForApplication': return [t('已关闭此应用的通知','App notifications off'),
        t('在 Windows 通知设置中，允许当前版本的 Connector 发送通知。','Allow this edition of Connector to send notifications in Windows settings.')];
      case 'disabledForUser': return [t('已关闭系统通知','System notifications off'),
        t('在 Windows 通知设置中，打开当前用户的通知总开关。','Turn on notifications for the current Windows user.')];
      case 'disabledByGroupPolicy': return [t('组策略已禁用通知','Disabled by Group Policy'),
        t('请联系系统管理员检查通知策略。','Ask your administrator to review the notification policy.')];
      case 'disabledByManifest': return [t('应用清单未启用通知','Disabled by the app manifest'),
        t('请使用对应版本的安装器修复或更新 Connector。','Repair or update Connector with the installer for this edition.')];
      case 'enabled':
        if (!facts.nativeDeliveryEnabled) return unknown();
        if (policyBlocked === null) return [t('待确认应用状态','Connector status unknown'),
          t('Windows 已允许通知，但无法核实 Connector 的当前设置。请重新检测。',
            'Windows allows notifications, but Connector settings could not be verified. Check again.')];
        if (policyBlocked) return [t('应用仍受限','Still restricted in Connector'),
          t('Windows 已允许通知，但 Connector 仍暂停投递。请稍后重新检测，若仍未恢复请完全退出并重启。',
            'Windows allows notifications, but Connector still pauses delivery. Check again shortly, then quit and restart if needed.')];
        if (facts.systemInterruptible === false) return [t('暂不弹窗','Pop-ups paused'),
          t('Windows 已允许通知，但当前不宜打扰。退出全屏或演示模式后可重新检测。',
            'Notifications are allowed, but Windows advises against interruptions. Check again after leaving full-screen or presentation mode.')];
        return [t('已允许','Allowed'), facts.systemInterruptible === true
          ? t('Windows 允许此应用发送通知。实际提醒仍取决于本机和服务器设置。','Windows allows notifications. Device and server preferences still apply.')
          : t('Windows 允许通知，但暂时无法确认是否可以弹窗。','Windows allows notifications, but pop-up availability is unknown.')];
      default: return unknown();
    }
  }

  function windowsNotificationPanel(p, checkPolicy) {
    const { ctx, node, t, button, current, body } = p;
    const panel = node('section','settings-section settings-entry'), row = node('div','setting-row');
    const info = node('div','setting-info'), title = node('div','actions'), status = node('span','tag');
    const hint = node('p','subtle'), actions = node('div','actions');
    const error = node('p','error');
    info.setAttribute('role','status');info.setAttribute('aria-atomic','true');
    error.hidden = true;error.setAttribute('role','alert');
    title.append(node('strong','',t('本机 Windows 通知','Windows notifications on this device')),status);
    info.append(title,hint,error);row.append(info,actions);panel.append(row);
    const live = () => current() && body.contains(panel);
    let serial = 0;
    async function check() {
      if (!live()) return;
      const ticket = ++serial;
      recheck.disabled = true;
      status.className = 'tag';status.textContent = t('正在检测…','Checking…');hint.textContent = '';
      let facts = null, policyBlocked = null;
      try {
        facts = await ctx.call('notificationFacts');
        if (ticket === serial && live() && facts.nativeDeliveryEnabled) policyBlocked = await checkPolicy();
      } catch { /* Keep a verified Windows result even if policy readback failed. */ }
      if (ticket !== serial || !live()) return;
      recheck.disabled = false;
      const [label, detail] = windowsNotificationStatus(t, facts || {}, policyBlocked);
      const available = facts?.nativeDeliveryEnabled && policyBlocked === false && facts.systemInterruptible === true;
      status.className = available ? 'tag selected' : 'tag pending';
      status.textContent = label;hint.textContent = detail;
    }
    const recheck = button(t('重新检测','Check again'), check, 'refresh-cw');
    const open = button(t('打开 Windows 通知设置','Open Windows notification settings'), async () => {
      open.disabled = true;error.hidden = true;error.textContent = '';
      try { await ctx.call('openNotificationSettings'); }
      catch {
        if (!live()) return;
        error.textContent = t('无法打开系统设置。请手动前往 Windows 设置 → 系统 → 通知。',
          'Could not open Settings. Go to Windows Settings → System → Notifications.');
        error.hidden = false;
      } finally { if (live()) open.disabled = false; }
    }, 'settings-2');
    actions.append(recheck,open);
    return { panel, check };
  }

  // Standalone keeps one settings surface, but approval consent is still account/server-local.
  function singleConsent(p) {
    const {ctx,node,button,message,t}=p, server=ctx.approvalServer;
    if(!ctx.standalone||!server||typeof ctx.currentApprovalServer!=='function')return null;
    const box=node('section','settings-section'), status=message(t('正在读取账号审批授权…','Reading account-bound approvals…'));
    box.append(node('h3','section-title',t('此账号的通知审批','Notification approvals for this account')),status);
    const current=()=>p.current()&&p.body.contains(box)&&['id','authEpoch','userId','loginMode','loginState','selected','cleanup','url'].every(k=>ctx.currentApprovalServer()?.[k]===server[k]);
    const scope={scope:'server',serverId:server.id};let busy=false;
    async function load(){
      try{
        const data=snapshot(await ctx.call('policy.get',scope),scope);if(!current())return;
        box.replaceChildren(node('h3','section-title',t('此账号的通知审批','Notification approvals for this account')),status);
        status.textContent=t('授权只属于此账号，不会成为本机默认值。通知按钮核验后直接提交，没有第二次确认。','Consent belongs only to this account, not device defaults. Notification buttons submit after revalidation, without a second confirmation.');
        for(const key of ['quickOutline','quickPlan']){
          const row=data.rows.get(key);if(!row||row.rule.type!=='boolean'||row.scope!=='both')continue;
          const caption=key==='quickOutline'?t('允许大纲通知同意','Allow outline notification approval'):t('允许计划通知同意','Allow plan notification approval');
          const control=button(`${caption} · ${display(t,key,row.value)}`,async()=>{
            if(!current()||busy||!row.editable)return;
            const next=!row.value;if(next&&!verifiedLogin(ctx.currentApprovalServer()))return;
            busy=true;control.disabled=true;
            try{
              if(next&&!await ctx.confirm('系统通知将显示最小摘要。点击同意会直接提交；按草稿执行会启动任务。是否仅为此账号启用？','Notifications show a minimal summary. Approve submits directly; Execute draft starts the work. Enable only for this account?'))return;
              if(!current()||(next&&!verifiedLogin(ctx.currentApprovalServer())))return;
              const saved=snapshot(await ctx.call('policy.set',{...scope,expectedRevision:data.revision,patch:{[key]:next}}),scope);
              if(!current())return;
              if(saved.revision<=data.revision||saved.rows.get(key)?.override!==next)throw invalidReply();
              data.revision=saved.revision;row.value=next;row.override=next;
              control.textContent=`${caption} · ${display(t,key,next)}`;
              status.textContent=t('账号审批授权已保存。','Account approval consent saved.');ctx.refresh?.();
            }catch(e){if(current())status.textContent=ctx.error(e);}
            finally{if(current()){busy=false;control.disabled=!row.editable||(!row.value&&!verifiedLogin(ctx.currentApprovalServer()));}}
          });
          control.disabled=!row.editable||(!row.value&&!verifiedLogin(ctx.currentApprovalServer()));box.append(control);
        }
      }catch(e){if(current())status.textContent=ctx.error(e);}
    }
    queueMicrotask(load);return box;
  }
  async function renderSettings(ctx) {
    const p = mount(ctx);
    if (!p) return;
    const { t, body, node, button, message, current } = p, server = ctx.standalone ? null : ctx.server;
    const scope = server ? { scope:'server', serverId:server.id } : { scope:'global' };
    function settingsSnapshot(reply) {
      const data = snapshot(reply,scope);
      // The standalone host always connects on Ready and skips restore_selected. Exclude it from resets too.
      if (ctx.standalone) data.rows.delete('restoreSelected');
      return data;
    }
    // Presentation-only route aliases keep existing settings links useful.
    const view = ctx.settingsView ?? {};
    if (view.group==='webLoading') view.group='workspace';
    if (view.group==='account') view.group='storage';
    let model=null, editing=null, busy=false, failure=null;
    const windowsNotifications = ctx.windowsNotifications === true && ctx.native && !ctx.mobile;
    let notificationPanel = null;
    async function notificationPolicyBlocked() {
      const blocked = data => [...data.rows.values()].some(row => row.blockedReasons.includes('notificationPermissionDenied'));
      if (!model || !blocked(model)) return false;
      // A settings snapshot can predate a permission change. Verify a mismatch without replacing drafts.
      const fresh = settingsSnapshot(await ctx.call('policy.get',scope));
      if (fresh.revision < model.revision) throw invalidReply();
      return blocked(fresh);
    }
    if (windowsNotifications && ctx.onDispose) {
      const win = body.ownerDocument.defaultView;
      const onFocus = () => notificationPanel?.check();
      win?.addEventListener?.('focus',onFocus);
      ctx.onDispose(() => { notificationPanel = null;win?.removeEventListener?.('focus',onFocus); });
    }
    let network=null, advancedOpen=Boolean(view.advancedOpen), footer=null, scopeStatus=null, restrictionNote=null, feedback=null, feedbackNote=null;
    const rendered=new Map(), owner=JSON.stringify([scope.scope,scope.serverId??null,server?.profile??null,server?.authEpoch??null,server?.userId??null,server?.selected??null,server?.cleanup??null,server?.url??null,server?.loginMode??null,server?.loginState??null,server?.verifiedAt??null]);
    if(view.owner!==undefined&&view.owner!==owner)for(const key of ['group','query','advancedOpen','onlyOverrides','mobileDetail','returnKey','directoryTop','scrollTop','focusId','focusCategory'])delete view[key];
    view.owner=owner;
    advancedOpen=Boolean(view.advancedOpen);
    if(view.draftOwner!==owner){delete view.drafts;view.draftOwner=owner;}
    const drafts=new Map(record(view.drafts)?Object.entries(view.drafts).filter(([key,p])=>labels.has(key)&&record(p)&&record(p.patch)):[]);
    const syncDrafts=()=>{view.drafts=Object.fromEntries(drafts);};
    const toolbar = node('div','settings-toolbar'), range = node('div','settings-range'), layout = node('div','settings-layout');
    const directory = node('nav','settings-directory'), detail = node('section','settings-detail');
    layout.setAttribute('data-mobile-detail',String(Boolean(view.mobileDetail)));
    directory.setAttribute('aria-label',t('设置分类','Settings categories'));
    detail.setAttribute('aria-label',t('设置详情','Setting details'));
    const device = button(t('本机默认值','Device defaults'), () => { if (server) ctx.openSettingsScope?.(null); }, 'monitor');
    device.id='settings-device-scope';device.setAttribute('aria-pressed',String(!server));
    const select = node('select','settings-scope-select');select.id='settings-instance-scope';select.setAttribute('aria-label',t('选择设置服务器','Server settings scope'));
    const placeholder = node('option','',t('选择服务器…','Choose a server…'));placeholder.value='';select.append(placeholder);
    const servers = (ctx.registryKnown === false ? [] : (ctx.servers ?? (server ? [server] : []))).filter(s => !s.cleanup);
    for (const s of servers) { const option=node('option','',t(`仅：${s.name}`,`Only: ${s.name}`));option.value=s.id;select.append(option); }
    select.value=server?.id ?? '';select.disabled=!ctx.native||!servers.length;
    select.addEventListener('change', () => {
      if (current() && select.value !== (server?.id ?? '') && (!select.value || servers.some(s => s.id === select.value))) ctx.openSettingsScope?.(select.value || null);
    });
    if (ctx.standalone) range.append(node('span','subtle',t('本机与受管服务','Device and managed service')));
    else range.append(device,select);
    const search = node('input','settings-search');search.id='settings-search';search.type='search';search.value=view.query ?? '';
    search.maxLength=128;search.autocomplete='off';search.spellcheck=false;
    search.placeholder=t('搜索设置，例如：同步、代理','Search settings, e.g. sync or proxy');search.setAttribute('aria-label',t('搜索设置','Search settings'));
    const onlyOverrides = button(t('只看已自定义','Modified only'), () => { if (!busy) { view.onlyOverrides=!view.onlyOverrides; editing=null; draw(); } }, 'sliders-horizontal');
    onlyOverrides.id='settings-overrides';toolbar.append(range,search,onlyOverrides);
    body.setAttribute('class','settings-page');layout.append(directory,detail);body.append(toolbar,layout);

    function stopNetwork() {
      if (!network) return;
      const {dispose} = network;network=null;
      for (const f of dispose) f();
    }
    ctx.onDispose?.(stopNetwork);
    function showNetwork(parent) {
      if (ctx.standalone) {
        parent.push(message(t('受管服务始终本机直连。模型和外部网络代理请在 NarraFork 原工作页中设置。','The managed service always uses a direct local connection. Configure model and outbound proxies in the original NarraFork work page.')));
        return;
      }
      if (!network) {
        const panel=node('div','settings-network'), active={panel,dispose:[]};network=active;
        const live=()=>current() && network===active;
        const sub={...ctx,root:panel,current:live,onDispose:f=>active.dispose.push(f)};
        const render=globalThis.NFNetwork?.renderNetwork;
        if (render) Promise.resolve(render(sub)).catch(e => { if (live()) panel.replaceChildren(message(ctx.error(e),true)); });
        else panel.append(message(t('当前宿主没有网络设置入口。','Network settings are unavailable.'),true));
      }
      parent.push(network.panel);
    }
    const motionTargets=new Map();let confirmation=0,animatedConfirmation=-1;
    function settingsMotion(target,kind) {
      const doc=body.ownerDocument;
      if(!current()||!target||!body.contains(target)||doc.hidden||model?.rows.get('reduceMotion')?.value===true||
        doc.documentElement?.getAttribute('data-reduce')==='true'||doc.defaultView?.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches)return;
      if(motionTargets.has(target)&&target.getAttribute('data-setting-motion')===kind)return;
      motionTargets.get(target)?.();
      target.setAttribute('data-setting-motion',kind);
      const clear=event=>{
        if(event&&event.target!==target||motionTargets.get(target)!==clear)return;
        target.setAttribute('data-setting-motion','');motionTargets.delete(target);
        target.removeEventListener?.('animationend',clear);target.removeEventListener?.('animationcancel',clear);
      };
      motionTargets.set(target,clear);
      target.addEventListener('animationend',clear);target.addEventListener('animationcancel',clear);
    }
    const clearMotion=()=>{for(const clear of [...motionTargets.values()])clear();};
    const motionDoc=body.ownerDocument,motionMedia=motionDoc.defaultView?.matchMedia?.('(prefers-reduced-motion: reduce)');
    const changedMotion=()=>{if(motionMedia?.matches||motionDoc.documentElement?.getAttribute('data-reduce')==='true')clearMotion();};
    motionMedia?.addEventListener?.('change',changedMotion);
    const Observer=motionDoc.defaultView?.MutationObserver,motionObserver=Observer&&motionDoc.documentElement?new Observer(changedMotion):null;
    motionObserver?.observe(motionDoc.documentElement,{attributes:true,attributeFilter:['data-reduce']});
    ctx.onDispose?.(()=>{clearMotion();motionObserver?.disconnect();motionMedia?.removeEventListener?.('change',changedMotion);});
    function selectCategory(category, focus=true) {
      if (!current() || busy) return;
      view.group=category.id;view.mobileDetail=true;advancedOpen=false;view.advancedOpen=false;editing=null;
      draw();settingsMotion(detail,'navigation');
      if (focus) detail.querySelector?.('h2')?.focus({preventScroll:true});
      if (detail.ownerDocument.defaultView?.matchMedia('(max-width:47rem)').matches) detail.closest?.('main')?.scrollTo({top:0});
    }
    function focusResult(category,key) {
      if(!current()||busy||!model||!visibleKeys(category,queryText()).includes(key))return;
      view.directoryTop=directory.scrollTop??0;view.returnKey=key;view.group=category.id;view.mobileDetail=true;
      if(model.rows.get(key)?.advanced)view.advancedOpen=advancedOpen=true;
      editing=null;draw(key);settingsMotion(detail,'navigation');rendered.get(key)?.scrollIntoView?.({block:'nearest',behavior:'auto'});
    }
    function returnToDirectory() {
      if(!current()||busy)return;
      view.mobileDetail=false;draw();settingsMotion(directory,'navigation');directory.scrollTop=view.directoryTop??0;
      const result=view.returnKey&&directory.querySelector?.(`[data-setting-result="${view.returnKey}"]`);
      (result||directory.querySelector?.('[aria-current=page]')||search).focus?.({preventScroll:true});
    }
    function resultEntries(options,query) {
      return model&&query?options.flatMap(category=>visibleKeys(category,query).map(key=>({category,key}))):[];
    }
    function available(category) {
      if (server && category.device) return false;
      if (!model || !ctx.native || category.id==='network'||category.id==='about') return true;
      return category.keys.some(key => model.rows.has(key));
    }
    const categoryText = category => [...category.name,...category.hint,category.terms].join(' ');
    const queryText = () => String(view.query ?? '').trim().toLocaleLowerCase();
    function closeRow(data=model) {
      if (server) return null;
      const ask=data?.rows.get('askOnClose'), keep=data?.rows.get('keepRunningOnClose');
      if (!ask || !keep || ask.rule.type!=='boolean' || keep.rule.type!=='boolean' ||
          ask.scope!=='globalOnly' || keep.scope!=='globalOnly') return null;
      const behavior=(a,k)=>a?'ask':k?'tray':'exit';
      const value=behavior(ask.value,keep.value), parentValue=behavior(ask.parentValue,keep.parentValue);
      const inherited=ask.override===null && keep.override===null;
      const blockedReasons=[...new Set([...ask.blockedReasons,...keep.blockedReasons])];
      return {value,parentValue,override:inherited?null:value,source:inherited?'builtin':'global',scope:'globalOnly',
        editable:ask.editable && keep.editable,active:!blockedReasons.length,blockedReasons,
        rule:{type:'choice',opts:['ask','exit','tray']}};
    }
    const rowFor=(key,data=model)=>key==='askOnClose'?closeRow(data):data?.rows.get(key);
    const quickActionKeys=new Set(['quickOutline','quickPlan']);
    const sameServer=()=>!server||Boolean(ctx.server&&ctx.server.id===server.id&&ctx.server.userId===server.userId&&ctx.server.authEpoch===server.authEpoch&&
      ctx.server.selected===server.selected&&ctx.server.cleanup===server.cleanup&&ctx.server.loginMode===server.loginMode&&ctx.server.loginState===server.loginState&&ctx.server.verifiedAt===server.verifiedAt);
    const currentlyVerified=()=>Boolean(server&&sameServer()&&verifiedLogin(ctx.server));
    const keyEditable=(key,row=rowFor(key))=>Boolean(row?.editable&&(!quickActionKeys.has(key)||server&&sameServer()&&row.scope==='both'&&(currentlyVerified()||row.value===true)));
    const quickValueAllowed=(key,value,row=rowFor(key))=>!quickActionKeys.has(key)||Boolean(server&&sameServer()&&row?.scope==='both'&&(value===false||currentlyVerified()||value===null&&row.parentValue===false));
    const keyResettable=(key,row)=>keyEditable(key,row)&&(!quickActionKeys.has(key)||currentlyVerified()||row.parentValue===false);
    function visibleKeys(category, query) {
      const whole = !query || matches(categoryText(category),query);
      return category.keys.filter(key => {
        if (key==='keepRunningOnClose') return false;
        const row=rowFor(key);
        if (model && !row) return false;
        if (quickActionKeys.has(key) && (!server || row?.scope !== 'both')) return false;
        if (view.onlyOverrides && row?.override === null) return false;
        const aliases=key==='askOnClose'?closeKeys.join(' '):'';
        return whole || matches([key,...settingLabels(ctx.standalone,key),aliases].join(' '),query);
      });
    }
    function navigation(availableCategories, selected, query) {
      const entries=[];
      for (const category of availableCategories) {
        const count=visibleKeys(category,query).length;
        if (query && !count && !matches(categoryText(category),query)) continue;
        const choose=button(t(...category.name),()=>selectCategory(category),category.icon);
        choose.setAttribute('class','settings-category');choose.setAttribute('data-setting-category',category.id);
        if (selected?.id===category.id) choose.setAttribute('aria-current','page');
        choose.append(node('small','settings-category-chevron','›'));entries.push(choose);
      }
      const hits=resultEntries(availableCategories,query),categoryCount=entries.length;
      if(query&&model) {
        const summary=hits.length?t(`找到 ${hits.length} 项可用设置。`,`Found ${hits.length} available settings.`):
          categoryCount?t('没有匹配的设置项目，可查看上方分类。','No settings match; inspect the categories above.'):
          view.onlyOverrides?t('没有匹配的已自定义设置。','No modified settings match.'):
          t('当前范围没有匹配的可用设置。','No available settings match in this scope.');
        entries.push(message(summary+(view.onlyOverrides?t(' 当前仅显示已自定义项。',' Only modified settings are shown.') : '')));
        for(const {category,key}of hits) {
          const caption=t(...settingLabels(ctx.standalone,key)), hint=t(...category.name)+(model.rows.get(key)?.advanced?t(' · 高级',' · Advanced'):'');
          const result=button(`${caption} · ${hint}`,()=>focusResult(category,key),'search');
          result.setAttribute('class','settings-result');result.setAttribute('data-setting-result',key);
          result.setAttribute('data-setting-result-category',category.id);
          if(view.returnKey===key)result.setAttribute('aria-current','location');
          entries.push(result);
        }
      }
      directory.replaceChildren(node('h2','settings-directory-title',t('设置分类','Settings categories')),...entries);
      if (!entries.length) directory.append(message(t('没有匹配的设置分类。','No settings categories match.')));
    }
    function resetControl() {
      const overrides=[...model.rows].filter(([key,r])=>r.override!==null && keyResettable(key,r) && (!closeKeys.includes(key)||closeRow()?.editable));
      const affected=[...new Set(overrides.map(([key])=>closeKeys.includes(key)?'askOnClose':key))];
      const reset=button(ctx.standalone?t('恢复可用设置的默认值','Restore available settings to defaults'):server?t('重置此 NF 的可用覆盖','Reset available server overrides'):t('重置本机可用覆盖','Reset available device overrides'), () => {
        const zh=affected.map(key=>settingLabels(ctx.standalone,key)[0]).join('、'), en=affected.map(key=>settingLabels(ctx.standalone,key)[1]).join(', ');
        const patch=Object.fromEntries(overrides.map(([key])=>[key,null]));
        return change(patch,[
          (ctx.standalone ? '将以下可用设置恢复为内置默认值？这会同时影响唯一受管服务与本机工作台。' : server ? `清除“${server.name}”的以下可用覆盖，恢复继承全局值？` : '清除以下本机可用覆盖，恢复内置默认值？继承这些值的 NF 也将随之更改。')+`\n\n${zh}\n\n未列出的、已停用和只读设置保持不变。不会清理凭证、网站数据、缓存、会话固定或静音设置；新缓存配额和期限仍正常生效。`,
          (ctx.standalone ? 'Restore these available settings to built-in defaults for the managed service and local workspace?' : server ? `Remove these available overrides for ${server.name} and inherit device values?` : 'Restore these available device settings to built-in values? Servers inheriting them will also change.')+`\n\n${en}\n\nUnlisted, retired and read-only settings are unchanged. Credentials, site data, caches, pins and muted sessions are not cleared. Updated cache quotas and expiry rules still apply.`]);
      },'rotate-ccw');
      reset.disabled=!overrides.length || editing!==null || busy;
      const footer=node('div','settings-footer');
      if (model.unknown) footer.append(message(t('未识别的设置保持不变；仅重置确认清单中可用的覆盖。','Unrecognized settings are kept. Only available overrides listed in the confirmation are reset.')));
      if(failure||feedback&&['conflict','failed','unavailable','uncertain'].includes(feedback.code))footer.append(button(t('重新读取设置','Reload settings'),load,'refresh-cw'));
      footer.append(reset);return footer;
    }
    function saveRow(key,value) {
      const row=rowFor(key);
      if(!keyEditable(key,row)||!quickValueAllowed(key,value,row)||value===row.override||(value!==null&&!validValue(row.rule,value)))return;
      if(quickActionKeys.has(key)&&value===true) return change({[key]:value},[
        '启用后，本机通知会显示当前请求的最小摘要。点击“同意变更”“同意计划”或“按草稿执行”会在在线核验后直接提交，不再二次确认；按草稿执行会启动任务。服务器必须支持同版本审批。是否仅为此账号和服务器启用？',
        'Notifications will show a minimal request summary. Confirm changes, Approve plan, or Execute draft will submit directly after online revalidation, without a second confirmation. Execute draft starts the work. The server must support version-checked decisions. Enable only for this account and server?'
      ]);
      if(key!=='askOnClose')return change({[key]:value});
      const patch=value===null?{askOnClose:null,keepRunningOnClose:null}:
        {askOnClose:value==='ask',keepRunningOnClose:value==='tray'};
      return change(patch,null,key);
    }
    const patchMatches=(data,patch)=>Object.entries(patch).every(([key,value])=>data.rows.get(key)?.override===value);
    function validPatch(data,patch) {
      return record(patch)&&Object.keys(patch).length>0&&Object.entries(patch).every(([key,value])=>{
        const row=data?.rows.get(key);return keyEditable(key,row)&&quickValueAllowed(key,value,row)&&(value===null||validValue(row.rule,value)&&
          (row.rule.type!=='integer'||value>=row.rule.min&&value<=row.rule.max));
      });
    }
    function rememberPatch(patch) {
      const closing=Object.fromEntries(Object.entries(patch).filter(([key])=>closeKeys.includes(key)));
      for(const [key,value]of Object.entries(patch))if(!closeKeys.includes(key))drafts.set(key,{value,patch:{[key]:value}});
      if(Object.keys(closing).length)drafts.set('askOnClose',{value:Object.values(closing).every(v=>v===null)?null:closing.askOnClose?'ask':closing.keepRunningOnClose?'tray':'exit',patch:closing});
      syncDrafts();
    }
    function clearConfirmed(patch) {
      for(const [key,packet]of drafts)if(Object.keys(packet.patch).every(k=>Object.hasOwn(patch,k))&&patchMatches(model,packet.patch))drafts.delete(key);
      syncDrafts();
    }
    function draftControl(key,wrap) {
      const packet=drafts.get(key);if(!packet)return;
      const pending=node('div','actions settings-draft'), attempted=packet.value;
      pending.append(node('span','subtle',t('未保存：','Unsaved: ')+(attempted===null?t('恢复继承','Inherit'):display(t,key,attempted))));
      const apply=button(t('应用此草稿','Apply this draft'),()=>{
        if(patchMatches(model,packet.patch)){drafts.delete(key);syncDrafts();feedback={key,code:'already'};refreshRows(model,[key],key);}
        else return change(packet.patch,null,key);
      },'save');apply.disabled=busy||Boolean(failure)||!validPatch(model,packet.patch);
      const discard=button(t('丢弃草稿','Discard draft'),()=>{drafts.delete(key);syncDrafts();feedback=null;refreshRows(model,[key],key);},'x');discard.disabled=busy;
      pending.append(apply,discard);wrap.append(pending);
    }
    function feedbackText() {
      if(!feedback)return '';
      const messages={saving:['正在保存设置…','Saving settings…'],reading:['正在重新读取设置…','Reloading settings…'],saved:['设置已确认保存。','Settings saved and confirmed.'],
        conflict:['设置已在别处更改。已重新读取，核对当前值后再应用草稿。','Settings changed elsewhere. Values were reloaded; review them before applying the draft.'],
        failed:['修改未保存，已核对当前值；草稿保留，可更正或主动重试。','The change was not saved. Current values were checked; the draft is kept for review or retry.'],
        uncertain:['当前值包含所选修改，但本次应用结果未确认；没有重试。','Current values contain the chosen change, but application was not confirmed. No retry was made.'],
        unavailable:['无法确认保存结果或当前状态，显示上次读取值；草稿保留，请重新读取。','Save results and current state could not be confirmed. Last-read values and the draft are kept; reload to review.'],
        already:['草稿已与当前值一致，未重复写入。','The draft already matches the current value; no duplicate write was made.']};
      return t(...messages[feedback.code]);
    }
    function showFeedback() {
      if(feedbackNote){feedbackNote.remove();feedbackNote=null;}
      const error=feedback&&['failed','unavailable','conflict'].includes(feedback.code);
      if(scopeStatus){scopeStatus.textContent=feedback?.key?'':feedbackText();scopeStatus.hidden=!scopeStatus.textContent;scopeStatus.setAttribute('role',error?'alert':'status');}
      const entry=feedback?.key&&rendered.get(feedback.key);
      if(entry){feedbackNote=message(feedbackText(),error);feedbackNote.setAttribute('data-setting-feedback','true');entry.append(feedbackNote);}
      if(feedback?.code==='saved'&&confirmation!==animatedConfirmation){animatedConfirmation=confirmation;settingsMotion(entry?feedbackNote:scopeStatus,'confirmed');}
    }
    function disableControls() {
      const held=[];const walk=host=>{if(network?.panel===host||notificationPanel?.panel===host)return;for(const child of Array.from(host.children)){
        if(['BUTTON','INPUT','SELECT'].includes(child.tagName)){held.push([child,child.disabled]);child.disabled=true;}walk(child);
      }};walk(body);detail.setAttribute('aria-busy','true');
      return ()=>{for(const [control,disabled]of held)if(body.contains(control))control.disabled=disabled;detail.setAttribute('aria-busy','false');};
    }
    function managedControls(host, action) {
      for(const child of Array.from(host.children)) {
        if(['BUTTON','INPUT','SELECT'].includes(child.tagName))action(child);
        managedControls(child,action);
      }
    }
    function refreshManagedControls() {
      for(const [key,wrap]of rendered) {
        const disabled=busy||editing!==null||Boolean(failure)||!keyEditable(key,rowFor(key));
        managedControls(wrap,control=>{if(control.getAttribute('data-setting-managed')==='true')control.disabled=disabled;});
      }
    }
    const rowSignature=row=>JSON.stringify(row);
    function refreshRows(previous, changed, focusKey, force=false) {
      if(!current())return;
      const dependencies=changed.some(key=>['background','sound','soundMasterMuted','soundMasterVolume','cacheMessages','privateBudgetMiB'].includes(key));
      const targets=new Set(changed.map(key=>closeKeys.includes(key)?'askOnClose':key));if(feedback?.key)targets.add(feedback.key);
      const category=categories.find(c=>c.id===view.group), visible=new Set(category?visibleKeys(category,queryText()):[]);let focus=null;
      for(const [key,old]of rendered){const row=rowFor(key);if(!row||!visible.has(key)){old.remove();rendered.delete(key);continue;}
        if(force||dependencies||targets.has(key)||rowSignature(rowFor(key,previous))!==rowSignature(row)){
          const next=rowControl(key,focusKey);old.replaceWith(next.wrap);rendered.set(key,next.wrap);focus=next.focus||focus;
        }
      }
      if(footer){const next=resetControl();footer.replaceWith(next);footer=next;}
      if(restrictionNote){restrictionNote.textContent=model.blockedReasons.length?t('当前后台限制：','Current background restrictions: ')+reasonText(t,model.blockedReasons):'';restrictionNote.hidden=!restrictionNote.textContent;}
      refreshManagedControls();showFeedback();focus?.focus({preventScroll:true});
    }
    function rowControl(key, focusKey) {
const r=rowFor(key), editable=keyEditable(key,r), [zhLabel,enLabel]=settingLabels(ctx.standalone,key), value=display(t,key,r.value);
      const wrap=node('div','settings-entry');wrap.setAttribute('data-setting-key',key);wrap.tabIndex=-1;
      const item=node('div','setting-row'), info=node('div','setting-info'), values=node('div','settings-values');
      const source=ctx.standalone?r.source==='builtin'?t('内置默认','Built-in default'):t('已保存','Saved'):server&&r.override===null?t('继承本机','Device default (inherited)'):t(...sources[r.source]);
      values.append(node('span','',t(`当前值：${value}`,`Effective value: ${value}`)),node('span',server&&r.override!==null?'tag selected':'tag',source));
      if (!ctx.standalone && !server && r.scope==='globalOnly') values.append(node('small','subtle',t('仅本机','Device only')));
      info.append(node('strong','',t(zhLabel,enLabel)),values);
      if (server) info.append(node('p','subtle',t(`本机默认值：${display(t,key,r.parentValue)}`,`Device default: ${display(t,key,r.parentValue)}`)));
      if (r.override!==null && r.value!==r.override) info.append(node('p','subtle',t(`已保存的覆盖：${display(t,key,r.override)}`,`Saved override: ${display(t,key,r.override)}`)));
      if (sync.has(key)) {
        const state=r.active?t('策略允许','Allowed by policy'):r.value===true?t('策略暂停','Paused by policy'):t('策略关闭','Off by policy');
        info.append(node('p','subtle',r.blockedReasons.length?`${state}: ${reasonText(t,r.blockedReasons)}`:state));
      } else {
        // The desktop card explains this device-wide restriction once, even when the probe fails.
        const limits = notificationPanel ? r.blockedReasons.filter(code => code !== 'notificationPermissionDenied') : r.blockedReasons;
        if (limits.length || (!r.blockedReasons.length && !r.active && r.value !== false)) {
          info.append(node('p','subtle',t('当前受限','Restricted')+(limits.length?': '+reasonText(t,limits):'')));
        }
      }
      if (key==='hotLimit'||key==='activityLimit') info.append(node('p','subtle',trackingHint(t,model.rows)));
      if (key==='privateBudgetMiB'||key==='messageBudgetMiB') info.append(node('p','subtle',t('配额是上限，不会预分配空间；单服缓存也受本机私有缓存总上限约束。','Quotas are ceilings, not preallocated space. Per-server caches also obey the device private-cache limit.')));
      if (key==='retentionDays') info.append(node('p','subtle',t('缓存保留期不等于离线授权；离线阅读时限单独控制。','Cache retention is not offline authorization. The offline reading time limit is separate.')));
      if (key==='askOnClose') info.append(node('p','subtle',t('仅控制最后一个窗口。留在托盘不关闭网页；网页运行与同步仍受各自设置限制。','Applies to the last window only. Keeping the app in the tray does not close pages; rendering and sync keep their own restrictions.')));
      if(['status','messages','chat','review'].includes(key)&&model.rows.get('background')?.value===false) info.append(node('p','subtle',t('后台总开关已关闭；保留此偏好，不会自动开启后台或改写其他项目。','Background sync is off. This preference is kept; it will not enable background sync or change other settings.')));
      if((key.startsWith('soundTone')||key.startsWith('soundVolume'))&&(model.rows.get('sound')?.value===false||model.rows.get('soundMasterMuted')?.value===true||model.rows.get('soundMasterVolume')?.value===0)) info.append(node('p','subtle',t('当前提醒已静音，音色和音量配置保留，不会自动取消静音。','Alerts are currently muted. Tone and volume preferences are kept; editing them does not unmute alerts.')));
      if(['messageBudgetMiB','retentionDays','offlineLeaseMinutes'].includes(key)&&model.rows.get('cacheMessages')?.value===false) info.append(node('p','subtle',t('正文缓存已关闭；这些配置保留，缓存仍按当前策略管理，不会自动开启缓存。','Message caching is off. These preferences are kept and caching follows the current policy; editing them does not enable caching.')));
      if (key==='background') info.append(node('p','subtle',t('允许不表示已经在同步；还需要连接、有效授权和本机运行条件。','Permission does not mean syncing has started. A connection, valid access and device conditions are still required.')));
      if (key==='autoFollowActive') info.append(node('p','subtle',t('只控制是否自动发现活跃叙述者，不会开启后台同步或正文同步，也不影响手动查看。','Controls automatic discovery of active narrators. It does not enable background sync or message sync, or affect manual viewing.')));
      if (key==='systemNotifications') info.append(node('p','subtle',t('这是本机设备总开关；关闭后不会发送任何系统通知。','This is the device-wide master switch. Turning it off suppresses all system notifications.')));
      if (['notifyServer','notifyWaiting','notifyChat','notifyOutline','notifyPlan'].includes(key)) info.append(node('p','subtle',t('此事件偏好仍受本机系统通知总开关约束。','This event preference remains subject to the device-wide system notification switch.')));
      if (quickActionKeys.has(key)) info.append(node('p','subtle',verifiedLogin(server)?
        t('仅为此账号和服务器授权。通知显示最小摘要；点击按钮会在在线核验后直接提交，无二次确认。服务器不支持同版本审批时只有查看。','Authorized only for this account and server. Notifications show a minimal summary; buttons submit after online revalidation, without a second confirmation. Servers without version-checked decisions offer viewing only.'):
        t('仅此 NF 可用；身份验证前不能开启。若已开启，可以将其关闭；开启或恢复到会开启它的全局值均不可用。','Available only for this server. It cannot be enabled before identity verification. If already enabled, you may turn it off; enabling it or inheriting an enabled device value is unavailable.')));
      if (key==='autoFollowUnread') info.append(node('p','subtle',t('在同步预算内提前加载未读会话的最近消息。预取不会标记已读，也不会自动开启后台同步。','Prepare recent messages within the tracking budget. Prefetching does not mark them read or enable background sync.')));
      if (key==='allowApprove') info.append(node('p','subtle',t('仅限解锁后已核验的单条普通权限请求。问题、计划和大纲变更仍需查看详情。','Only verified individual permission requests on an unlocked device. Open questions, plans and outline changes to review them.')));
      const actions=node('div','actions');item.append(info,actions);wrap.append(item);
      if (key.startsWith('soundTone')) {
        const kind=key.slice('soundTone'.length).toLowerCase();
        const preview=button(t('试听'+zhLabel,'Preview '+enLabel),async()=>{
          if (busy || preview.disabled) return;
          preview.disabled=true;
          try {
            const response=await ctx.call('sound.preview',server?{serverId:server.id,kind}:{kind});
            if (!current() || !body.contains(preview)) return;
            const results={played:['已播放试听音。','Preview played.'],muted:['提醒已静音。','Alerts are muted.'],busy:['另一个提醒正在播放。','Another sound is playing.'],unavailable:['当前无法播放提醒。','Alert playback is unavailable.']};
            if (!own(results,response?.status)) throw invalidReply();
            ctx.notify(...results[response.status]);
          } catch(e) { if(current()&&body.contains(preview)){const text=ctx.error(e);ctx.notify(text,text);} }
          finally { if(current())preview.disabled=false; }
        },'radio-tower',false,true);
        actions.append(preview);
      }
      let focus=null;
      if(volumeKey(key)&&r.rule.type==='integer') {
        const volume=volumeControl(p,key,r,server,v=>saveRow(key,v),busy||editing!==null||Boolean(failure),drafts.get(key)?.value);
        managedControls(volume.box,control=>control.setAttribute('data-setting-managed','true'));actions.append(volume.box);
        if(focusKey===key)focus=volume.control.disabled?wrap:volume.control;
        draftControl(key,wrap);return {wrap,focus};
      }
      if(r.rule.type==='boolean'||r.rule.type==='choice') {
        const instant=instantControl(p,key,r,server,v=>saveRow(key,v),busy||editing!==null||Boolean(failure)||!editable);
        managedControls(instant.box,control=>control.setAttribute('data-setting-managed','true'));actions.append(instant.box);
        if(focusKey===key)focus=instant.control.disabled?wrap:instant.control;
        draftControl(key,wrap);
        return {wrap,focus};
      }
      if (editing===key&&!busy&&editable&&!failure) {
        const editField=r.rule.type==='shortcut'?globalThis.NFShortcuts.editor:editor;
        const ed=editField(p,key,r,server,v=>saveRow(key,v),()=>{editing=null;drafts.delete(key);syncDrafts();draw(key);},model.rows,
          r.rule.type==='integer'?drafts.get(key)?.value:undefined);
        wrap.append(ed.box);focus=ed.mode;
        if (ed.save) ctx.registerSave?.({owner:ed.box, save:ed.save});
      } else {
        const edit=button(t(`编辑${zhLabel}`,`Edit ${enLabel}`),()=>{if(!busy){editing=key;draw();}},'pencil',false,true);
        edit.setAttribute('data-setting-managed','true');edit.disabled=busy||editing!==null||!editable||Boolean(failure);actions.append(edit);
        if (server&&r.override!==null) {
          const inherit=button(t('恢复继承：'+zhLabel,'Restore inheritance: '+enLabel),()=>change({[key]:null}),'rotate-ccw',false,true);
          inherit.setAttribute('data-setting-managed','true');inherit.disabled=busy||editing!==null||Boolean(failure)||!keyResettable(key,r);actions.append(inherit);
        }
        if (focusKey===key) focus=edit.disabled?wrap:edit;
      }
      draftControl(key,wrap);
      return {wrap,focus};
    }
    function draw(focusKey) {
      if (!current()) return;
      ctx.registerSave?.(null);
      rendered.clear();footer=null;scopeStatus=null;restrictionNote=null;
      const query=queryText(), options=categories.filter(available);
      let selected=options.find(c=>c.id===view.group);
      if (!selected) selected=options.find(c=>c.id===(server?'sync':'appearance')) || options.find(c=>c.keys.some(k=>model?.rows.has(k))) || options[0];
      view.group=selected?.id;
      const found = query && selected && !visibleKeys(selected,query).length && !matches(categoryText(selected),query);
      layout.setAttribute('data-mobile-detail',String(Boolean(view.mobileDetail)));
      onlyOverrides.hidden=!model;onlyOverrides.disabled=busy;onlyOverrides.setAttribute('aria-pressed',String(Boolean(view.onlyOverrides)));
      navigation(options,found?null:selected,query);
      if (selected?.id!=='network' || found) stopNetwork();
      if (selected?.id!=='notifications' || found) notificationPanel = null;
      const back=button(t('返回分类','Back to categories'),returnToDirectory,'arrow-left');back.id='settings-back';back.setAttribute('class','btn settings-back');
      const heading=node('h2','settings-detail-title',selected&&!found?t(...selected.name):t('搜索设置','Search settings'));
      heading.tabIndex=-1;
      const info=scopeInfo(p,server);info.setAttribute('class','settings-scope-card');
      const content=[back,heading,info];
      if (found || !selected) {
        content.push(message(t('从分类中选择匹配项。搜索只在当前作用范围内查找。','Choose a matching category. Search stays within the current scope.')));
      } else if (selected.id==='about') {
        const exportButton=button(t('导出诊断摘要','Export diagnostic summary'),()=>ctx.openDiagnostics?.(),'hard-drive');
        exportButton.id='diagnostics-export';
        content.push(node('p','subtle',t('摘要仅在主动导出时读取，不含服务器地址、账号或消息，也不会自动上传。','The summary is read only on request. It has no server addresses, accounts or messages, and is not uploaded.')),exportButton);
      } else {
        if (selected.id==='workspace'&&!server) content.push(node('p','subtle',t(
          '连接后可预加载已有网页登录授权、尚未打开的原页，不开启通知或音效。关闭后台渲染不会关闭已打开的网页。',
          'Preload unopened pages for connected servers with website sign-in, without enabling notifications or audio. Turning off background rendering does not close open pages.')));
        if (selected.id==='notifications') {
          if (windowsNotifications && model) {
            if (!notificationPanel) {
              notificationPanel = windowsNotificationPanel(p, notificationPolicyBlocked);
              queueMicrotask(notificationPanel.check);
            }
            content.push(notificationPanel.panel);
          }
          content.push(node('p','subtle',t(
            '系统通知是本机总开关；事件偏好不会绕过它。快捷大纲与计划仅在单个 NF 的已验证身份下可开启。',
            'System notifications are controlled by the device-wide switch. Event preferences cannot bypass it. Quick outline and plan actions can only be enabled for a single server with a verified identity.')));
        }
        if (selected.id==='network'&&!server) showNetwork(content);
        if (!ctx.native) {
          if (selected.id==='appearance') {
            const preview=node('div','settings-preview');ctx.renderPreviewAppearance?.(preview);content.push(preview);
          }
          if (selected.id==='workspace'&&!server) {
            const preview=node('div','settings-preview');ctx.renderPreviewWorkspace?.(preview);content.push(preview);
          }
          content.push(message(t('未连接原生宿主，无法读取或保存本机策略。','Native host unavailable. Device policies cannot be read or saved.')));
        } else if (!model) {
          if(failure)content.push(message(ctx.error(failure),true),button(t('重新读取设置','Reload settings'),load,'refresh-cw'));
          else content.push(message(t('正在读取本机设置…','Reading device settings…')));
        } else {
          scopeStatus=message(feedbackText(),Boolean(failure));scopeStatus.hidden=!scopeStatus.textContent;content.push(scopeStatus);
          if(failure)content.push(button(t('重新读取设置','Reload settings'),load,'refresh-cw'));
          if(selected.id==='sync'){restrictionNote=message(model.blockedReasons.length?t('当前后台限制：','Current background restrictions: ')+reasonText(t,model.blockedReasons):'');restrictionNote.hidden=!restrictionNote.textContent;content.push(restrictionNote);}
          const fields=visibleKeys(selected,query), primary=node('div','settings-section'), more=node('details','settings-advanced');
          const summary=node('summary','',t('高级设置','Advanced settings'));more.append(summary);let explicitToggle=false;
          if (model.rows.get(editing)?.advanced||model.rows.get(focusKey)?.advanced||query) advancedOpen=true;
          summary.addEventListener('click',()=>{if(current()&&!busy)explicitToggle=true;});
          summary.addEventListener('keydown',e=>{if(current()&&!busy&&['Enter',' '].includes(e.key))explicitToggle=true;});
          more.open=advancedOpen;more.addEventListener('toggle',()=>{if(current()&&body.contains(more)){
            advancedOpen=more.open;view.advancedOpen=advancedOpen;
            if(explicitToggle&&more.open)settingsMotion(more,'expand');explicitToggle=false;
          }});
          let focus=null, primaryCount=0, advancedCount=0;
          for (const key of fields) {
            const row=rowControl(key,focusKey);
            rendered.set(key,row.wrap);
            if (model.rows.get(key)?.advanced) {more.append(row.wrap);advancedCount++;}
            else {primary.append(row.wrap);primaryCount++;}
            focus=row.focus||focus;
          }
          if (primaryCount) content.push(primary);
          if(selected.id==='notifications'&&!server){const consent=singleConsent(p);if(consent)content.push(consent);}
          if (advancedCount) content.push(more);
          if (!fields.length && selected.id!=='network') content.push(message(view.onlyOverrides?t('这里没有已自定义的设置。','No modified settings here.'):t('本类没有匹配的项目。','No settings in this category match.')));
          if (selected.id==='storage'&&server&&ctx.native&&typeof ctx.openAssets==='function') {
            content.push(button(t('公共资源用量与清理','Inspect and clear public assets'),()=>ctx.openAssets(),'hard-drive'));
          }
          footer=resetControl();content.push(footer);
          detail.replaceChildren(...content);showFeedback();focus?.focus({preventScroll:true});return;
        }
      }
      detail.replaceChildren(...content);
    }
    function publish(reply,focusKey,data=model) {
      const live=current();if(live)view.focusKey=focusKey;
      if(!server&&ctx.onConfirmedPolicy)ctx.onConfirmedPolicy(reply);
      else {
        if(live)ctx.onSettings?.(reply.settings);
        if(!server&&appearance.every(key=>data.rows.has(key)))
          ctx.onAppearance?.(Object.fromEntries(appearance.map(key=>[key,data.rows.get(key).value])));
      }
    }
    async function load() {
      if(!current()||busy)return;
      const previous=model;busy=true;ctx.registerSave?.(null);failure=null;feedback={key:null,code:'reading'};
      const release=previous?disableControls():()=>{};if(previous)showFeedback();else draw();
      try {
        const reply=await ctx.call('policy.get',scope);if(!current())return;
        const next=settingsSnapshot(reply);if(previous&&next.revision<previous.revision)throw invalidReply();
        model=next;feedback=null;
        if(previous)publish(reply,null);
      } catch(e) {if(current()){failure=e;feedback={key:null,code:'unavailable'};}}
      finally {
        busy=false;release();
        if(current()){const focus=view.focusKey;delete view.focusKey;draw(focus);}
      }
    }
    async function change(patch,confirmText,focusKey=null) {
      if(!current()||busy||!model||failure||!validPatch(model,patch))return;
      const changedKeys=Object.keys(patch), expectedRevision=model.revision, previous=model;
      const target=focusKey||(changedKeys.length===1?(closeKeys.includes(changedKeys[0])?'askOnClose':changedKeys[0]):null);
      busy=true;ctx.registerSave?.(null);const release=disableControls();let sent=false;
      try {
        if(confirmText&&(!await ctx.confirm(...confirmText)||!current()))return;
        if(!current()||!validPatch(model,patch))return;
        sent=true;rememberPatch(patch);feedback={key:target,code:'saving'};showFeedback();
        const reply=await ctx.call('policy.set',{...scope,expectedRevision,patch});
        const saved=settingsSnapshot(reply);
        if(saved.revision<=expectedRevision||!patchMatches(saved,patch))throw invalidReply();
        if(!current()){if(!server)publish(reply,null,saved);return;}
        model=saved;failure=null;editing=null;clearConfirmed(patch);feedback={key:target,code:'saved'};confirmation++;
        publish(reply,target);if(current())ctx.notify('本机设置已保存。','Device settings saved.');
      } catch(error) {
        if(current()&&sent) {
          editing=null;
          try {
            const reply=await ctx.call('policy.get',scope);
            const read=settingsSnapshot(reply);if(read.revision<expectedRevision)throw invalidReply();
            if(!current()){if(!server)publish(reply,null,read);return;}
            model=read;failure=null;
            if(error?.code==='revisionConflict')feedback={key:target,code:'conflict'};
            else if(read.revision>expectedRevision&&patchMatches(read,patch)){clearConfirmed(patch);feedback={key:target,code:'uncertain'};}
            else feedback={key:target,code:'failed'};
            publish(reply,target);
          } catch(readError) {if(current()){failure=readError;feedback={key:target,code:'unavailable'};}}
        }
      } finally {
        busy=false;release();
        if(current()&&sent)refreshRows(previous,changedKeys,target,Boolean(failure));
      }
    }
    search.addEventListener('input',()=>{
      if(!current()||busy&&model)return;
      view.query=search.value;view.mobileDetail=false;editing=null;draw();
    });
    search.addEventListener('keydown',e=>{
      if(!current()||busy)return;
      if(e.key==='Escape'&&search.value){e.preventDefault();view.query=search.value='';delete view.returnKey;draw();}
      if(e.key==='Enter') {
        const hit=resultEntries(categories.filter(available),queryText())[0];
        if(hit){e.preventDefault();focusResult(hit.category,hit.key);}
      }
    });
    if (ctx.native) await load();else draw();
  }

  const kinds = { done: ['完成提醒', 'Completion alert'], waiting: ['等待提醒', 'Waiting alert'], chat: ['聊天提醒', 'Chat alert'], review: ['审核提醒', 'Review alert'] };
  const detailTypes={outline:['大纲','Outline'],plan:['计划','Plan']};
  const waitingTypes = {
    permission:['权限请求','Permission request'], question:['待回答的问题','Question waiting for input'],
    plan:['待审批计划','Plan awaiting approval'], outline:['待处理大纲','Outline awaiting review']
  };
  async function renderInbox(ctx) {
    const p = mount(ctx);
    if (!p) return;
    const { t, body, node, button, message } = p;
    const s = ctx.server;
    if (!ctx.native || !s) {
      body.append(message(!ctx.native ? t('未连接原生宿主，收件箱不可用。', 'Native host unavailable. The inbox cannot be read.') : t('请选择一个 NF 查看收件箱。', 'Select a server to view its inbox.')));
      return;
    }
    const { id, userId, authEpoch, loginMode, loginState, verifiedAt } = s;
    const current = () => p.current() && ctx.server?.id === id && ctx.server.userId === userId && ctx.server.authEpoch === authEpoch &&
      ctx.server.loginMode===loginMode && ctx.server.loginState===loginState && ctx.server.verifiedAt===verifiedAt;
    const reloadLabel = t('刷新收件箱', 'Refresh inbox');
    let busy = false;
    function notice(text) { body.replaceChildren(message(text), button(reloadLabel, load, 'refresh-cw')); }
    async function view(item, host) {
      if (!current() || busy) return;
      busy = true;
      host.replaceChildren(message(t('正在核对提醒…', 'Checking this alert…')));
      try {
        // Only consume the action target and revalidation status. The native challenge is not a credential for this UI.
        const response = await ctx.call('inbox.view', { actionId: item.actionId });
        if (!current()) return;
        if (!record(response)) throw invalidReply();
        const { status, actionId, serverId, authEpoch: epoch, kind } = response;
        if (status !== 'revalidate' || actionId !== item.actionId || serverId !== id || !uint(epoch) || epoch !== authEpoch || kind !== item.kind) {
          notice(t('无法核对此提醒。请刷新收件箱检查当前身份和目标。', 'This alert could not be verified. Refresh the inbox to check the current identity and target.'));
          return;
        }
        const open = button(t('打开此 NF 原页', 'Open original site'), async () => {
          if (!current() || busy) return;
          busy = true;
          try { await ctx.openOriginal(); }
          catch (e) { if (current()) problem(p, e, load, reloadLabel); }
          finally { busy = false; }
        }, 'external-link');
        host.replaceChildren(message(t('目标权限仍须在原站在线核对。未更改阅读或处理状态。', 'Access to the target still needs an online check on the original site. Read and resolution states are unchanged.')), open);
        open.focus();
      } catch (e) { if (current()) problem(p, e, load, reloadLabel); }
      finally { busy = false; }
    }
    async function load() {
      if (!current() || busy) return;
      busy = true;
      body.replaceChildren(message(t('正在读取此 NF 的收件箱…', 'Reading this server’s inbox…')));
      try {
        const data = await ctx.call('inbox.list', { serverId: id });
        if (!current()) return;
        if (data?.locked === true) {
          notice(t('收件箱已锁定。请解锁设备并在线验证当前身份后刷新。', 'Inbox locked. Unlock the device and verify the current identity online, then refresh.'));
          return;
        }
        if (data?.locked !== false || !Array.isArray(data.items) || data.items.length > 128) throw invalidReply();
        if (s.selected === false || !uint(authEpoch) || authEpoch === 0 || typeof userId !== 'string' || !userId) {
          notice(t('当前 NF 的登录身份无法核对。请刷新工作区后再查看。', 'The active identity could not be matched. Refresh the workspace before viewing alerts.'));
          return;
        }
        const items = data.items.map(r => {
if (!record(r) || !opaque(r.actionId) || typeof r.kind!=='string' || !own(kinds,r.kind) || typeof r.read!=='boolean' || typeof r.resolved!=='boolean' ||
    (r.detail!==undefined&&typeof r.detail!=='string') || (r.writeState!==undefined&&typeof r.writeState!=='string')) throw invalidReply();
const label=r.kind==='waiting'&&own(waitingTypes,r.detail)?waitingTypes[r.detail]:kinds[r.kind],writeState=r.writeState??'';
return {actionId:r.actionId,kind:r.kind,label,detail:r.detail??'other',read:r.read,resolved:r.resolved,writeState,
  uncertain:writeState!==''&&writeState!=='success'&&writeState!=='handled'};
        });
        if (new Set(items.map(r => r.actionId)).size !== items.length) throw invalidReply();
        const nodes = [];
        if (!items.length) nodes.push(node('p', 'empty-state', t('此身份尚无已确认的提醒。', 'No confirmed alerts for this identity.')));
        if (data.truncated === true) nodes.push(message(t(`仅列出最近 ${items.length} 条；较早提醒未列出。`, `Showing the most recent ${items.length} alerts; older entries are not listed.`)));
        let previous;
        for (const resolved of [false, true]) {
          const group = items.filter(it => it.resolved === resolved);
          if (!group.length) continue;
          nodes.push(node('h3', 'section-title', resolved ? t('已处理历史', 'Resolved history') : t('未标为已处理', 'Not marked resolved')));
          for (const item of group) {
            const row = node('div', 'setting-row'), info = node('div', 'setting-info'), slot = node('div', 'actions');
const detail=own(detailTypes,item.detail)?detailTypes[item.detail]:['其他类型','Other type'];
info.append(node('strong','',t(...item.label)),node('span','tag',t(...detail)),node('span','tag',item.read?t('已读','Read'):t('未读','Unread')));
            if (item.uncertain) info.append(node('p', 'subtle', t('操作回执未确认，请到原站核对。', 'The action receipt is unconfirmed. Check the original site.')));
            else if(item.writeState) info.append(node('p','subtle',t('操作回执已确认。','The action receipt is confirmed.')));
            if(item.detail==='outline'||item.detail==='plan') info.append(node('p','subtle',t('此处仅查看。通知内同意需为此账号开启快捷同意，且服务器支持同版本审批；否则请到原站处理。','This inbox offers viewing. Notification approval requires consent for this account and server support for version-checked decisions; otherwise use the original site.')));
            const check = button(t('查看', 'View'), () => {
              if (!current() || busy) return;
              if (previous && previous !== slot) previous.replaceChildren();
              previous = slot;
              return view(item, slot);
            }, 'book-open');
            check.setAttribute('aria-label', t(`查看${item.label[0]}`, `View ${item.label[1]}`));
            row.append(info, check);
            nodes.push(row, slot);
          }
        }
        nodes.push(button(reloadLabel, load, 'refresh-cw'));
        body.replaceChildren(...nodes);
      } catch (e) { if (current()) problem(p, e, load, reloadLabel); }
      finally { busy = false; }
    }
    await load();
  }

  globalThis.NFPolicy = Object.freeze({ renderSettings, renderInbox });
})();
