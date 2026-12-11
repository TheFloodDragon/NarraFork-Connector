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
    const { body, t, message, button } = p;
    const reason = e && e.code === 'revisionConflict'
      ? t('设置已在别处更改。重新读取后核对，再决定是否保存。', 'Settings changed elsewhere. Reload and review them before saving again.')
      : p.ctx.error(e);
    body.replaceChildren(message(reason, true), button(caption, retry, 'refresh-cw'));
  }

  const groups = [
    ['desktop', '窗口与托盘', 'Windows and tray', [
      ['keepRunningOnClose', '关闭窗口后仍在后台运行', 'Keep running after closing the last window'],
      ['askOnClose', '关闭最后一个窗口前询问', 'Ask before closing the last window'],
      ['openMode', '默认打开方式', 'Default opening mode']
    ]],
    ['keys', '快捷键', 'Shortcuts', [
      ['keySave','保存设置','Save settings'], ['keySearch','叙述者搜索','Search narrator'],
      ['keyNextTab','下一个标签','Next tab'], ['keyPrevTab','上一个标签','Previous tab'],
      ['keyCloseTab','关闭标签','Close tab'], ['keyDownloads','打开下载中心','Open download center']
    ]],
    ['appearance', '外观与窗口', 'Appearance and windows', [
      ['language', '界面语言', 'Interface language'], ['theme', '主题', 'Theme'],
      ['reduceMotion', '减弱动效', 'Reduce motion'], ['shortcutMode', '键盘快捷键', 'Keyboard shortcuts'],
      ['restoreLayout', '恢复窗口布局', 'Restore window layout'], ['maxPanes', '活窗总数上限', 'Live pane limit'],
      ['restoreSelected', '启动时恢复已选择的 NF', 'Restore selected servers on startup']
    ]],
    ['sync', '后台同步', 'Background sync', [
      ['background', '允许后台同步', 'Allow background sync'], ['status', '状态与提醒', 'Status and alerts'],
      ['messages', '叙述者消息正文', 'Narrator messages'], ['chat', '聊天室', 'Chat rooms'],
      ['git', 'Git 摘要', 'Git summaries'], ['tasks', '计划任务', 'Scheduled tasks'],
      ['review', '知识审核', 'Knowledge reviews'], ['prefetch', '预取公共资源', 'Prefetch public assets']
    ]],
    ['device', '设备限制', 'Device restrictions', [
      ['pauseAll', '暂停所有 NF 的后台同步', 'Pause background sync for all servers'],
      ['unmeteredOnly', '仅在非计量网络同步', 'Sync only on unmetered networks'],
      ['chargingOnly', '仅在充电时同步', 'Sync only while charging'],
      ['respectPowerSaving', '省电时暂停同步', 'Pause sync in power saving mode']
    ]],
    ['notifications', '通知与勿扰', 'Notifications and quiet hours', [
      ['notifyDone', '完成提醒', 'Completion alerts'], ['notifyWaiting', '等待提醒', 'Waiting alerts'],
      ['notifyChat', '聊天提醒', 'Chat alerts'], ['notifyReview', '审核提醒', 'Review alerts'],
      ['sound', '通知声音', 'Notification sound'], ['quietEnabled', '启用勿扰时段', 'Enable quiet hours'],
      ['quietStart', '勿扰开始时间', 'Quiet hours start'], ['quietEnd', '勿扰结束时间', 'Quiet hours end'],
      ['allowApprove', '允许原生批准确认', 'Allow native approval confirmation']
    ]],
    ['cache', '缓存与隐私', 'Cache and privacy', [
      ['accelerate', '公共资源加速', 'Accelerate public assets'], ['cacheMessages', '缓存消息正文', 'Cache message bodies'],
      ['publicBudgetMiB', '全机公共资源上限（MiB）', 'Device public asset limit (MiB)'],
      ['privateBudgetMiB', '全机私有缓存上限（MiB）', 'Device private cache limit (MiB)'],
      ['messageBudgetMiB', '每个 NF 的消息上限（MiB）', 'Message limit per server (MiB)'],
      ['retentionDays', '消息保留天数', 'Message retention (days)'],
      ['offlineLeaseMinutes', '离线可读时限（分钟）', 'Offline reading limit (minutes)']
    ]],
    ['sounds', '提醒音效', 'Alert sounds', [
      ['soundMasterMuted','全部提醒静音','Mute all alerts'], ['soundMasterVolume','主音量','Master volume'],
      ...[['Done','任务完成','Completion'],['Waiting','叙述者等待','Waiting'],['Chat','聊天','Chat'],['Review','审核','Review'],['Error','错误','Error'],['Download','下载完成','Download']].flatMap(([id, zh, en]) => [
        ['soundVolume'+id, zh+'音量', en+' volume'], ['soundTone'+id, zh+'音色', en+' tone']
      ])
    ]],
    ['limits', '同步数量与间隔', 'Sync limits and intervals', [
      ['hotLimit', '正文会话数上限', 'Message session limit'], ['activityLimit', '状态会话数上限', 'Status session limit'],
      ['gitLimit', 'Git 工作区数上限', 'Git workspace limit'], ['gitIntervalSeconds', 'Git 摘要间隔（秒）', 'Git summary interval (seconds)'],
      ['taskIntervalSeconds', '任务摘要间隔（秒）', 'Task summary interval (seconds)']
    ]]
  ];
  const labels = new Map(groups.flatMap(group => group[3].map(([key, zh, en]) => [key, [zh, en]])));
  const singleLabels = {pauseAll:['暂停后台同步','Pause background sync'],restoreSelected:['启动时恢复已保存的连接','Restore saved connection on startup'],messageBudgetMiB:['消息上限（MiB）','Message limit (MiB)']};
  const appearance = ['language', 'theme', 'reduceMotion', 'shortcutMode', 'restoreLayout', 'maxPanes'];
  const sync = new Set(groups.find(group => group[0] === 'sync')[3].map(row => row[0]));
  const volumeKey = key => key === 'soundMasterVolume' || key.startsWith('soundVolume');
  const timeKey = key => key === 'quietStart' || key === 'quietEnd';
  const enumLabels = {
    system: ['跟随系统', 'System'], light: ['浅色', 'Light'], dark: ['深色', 'Dark'],
    'zh-CN': ['简体中文', 'Simplified Chinese'], en: ['英语', 'English'],
    standard: ['标准', 'Standard'], disabled: ['停用', 'Disabled'], tab:['主窗口标签','Main window tab'], window:['独立窗口','Separate window'],
    chime:['和弦','Chime'], bell:['铃声','Bell'], pulse:['短音','Pulse']
  };
  const sources = { builtin: ['内置默认', 'Built-in default'], global: ['本机全局', 'Device default'], server: ['此 NF 覆盖', 'Server override'] };
  const reasons = {
    notSelected: ['未选择此 NF', 'Server not selected'], backgroundOff: ['后台同步已关闭', 'Background sync is off'],
    pausedAll: ['本机已暂停全部后台', 'Background sync paused for all servers'], locked: ['设备已锁定', 'Device locked'],
    offline: ['当前离线', 'Offline'], ineligible: ['系统未允许后台运行', 'Background execution not allowed'],
    metered: ['正在使用计量网络', 'Metered network'], notCharging: ['设备未在充电', 'Device not charging'],
    powerSaving: ['正在省电', 'Power saving mode'], identityUnverified: ['当前身份未验证', 'Identity not verified'],
    globalCeiling: ['受本机全局上限约束', 'Limited by the device ceiling'],
    gitLimitZero: ['Git 工作区上限为零', 'Git workspace limit is zero'], accelerationOff: ['公共资源加速已关闭', 'Public asset acceleration is off'],
    publicBudgetZero: ['公共资源预算为零', 'Public asset budget is zero'], notificationPermissionDenied: ['系统未授权通知', 'Notification permission denied'],
    quietHours: ['当前处于勿扰时段', 'Quiet hours are active']
  };
  function reasonText(t, codes) {
    return [...new Set(codes.map(code => own(reasons, code) ? t(...reasons[code]) : t('其他原生限制', 'Other native restriction')))].join(t('；', '; '));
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
      if (!labels.has(key)) { unknown = true; continue; }
      if (!record(r) || !['globalOnly', 'both'].includes(r.scope)) throw invalidReply();
      if (scope.scope === 'server' && r.scope === 'globalOnly') continue;
      if (typeof r.source !== 'string' || !own(sources, r.source) || typeof r.active !== 'boolean' || !validReasons(r.blockedReasons)) throw invalidReply();
      const rule = rules(r);
      if (!validValue(rule, r.value) || !validValue(rule, r.parentValue) ||
          (rule.type === 'integer' && (r.value < rule.min || r.value > rule.max)) ||
          (r.override !== null && !validValue(rule, r.override)) ||
          (r.override !== null) !== (r.source === scope.scope) || (scope.scope === 'global' && r.source === 'server')) throw invalidReply();
      rows.set(key, { value: r.value, parentValue: r.parentValue, override: r.override, source: r.source, scope:r.scope,
        active: r.active, blockedReasons: r.blockedReasons, rule });
    }
    if (!rows.size) throw invalidReply();
    return { revision: data.revision, blockedReasons: data.blockedReasons, rows, unknown };
  }
  function clock(n) { return `${String(Math.floor(n / 60)).padStart(2, '0')}:${String(n % 60).padStart(2, '0')}`; }
  function display(t, key, v) {
    if (key.startsWith('key')) return v || t('未绑定', 'Unassigned');
    if (volumeKey(key)) return `${v}%`;
    if (typeof v === 'boolean') return v ? t('开启', 'On') : t('关闭', 'Off');
    if (typeof v === 'string') return t(...enumLabels[v]);
    return timeKey(key) ? clock(v) : String(v);
  }

  function editor(p, key, row, server, save, cancel) {
    const { node, t, button } = p;
    const label = t(...(p.ctx.standalone && own(singleLabels,key) ? singleLabels[key] : labels.get(key)));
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
      const isTime = timeKey(key);
      number.type = isTime ? 'time' : volumeKey(key) ? 'range' : 'number';
      number.min = isTime ? clock(rule.min) : String(rule.min);
      number.max = isTime ? clock(rule.max) : String(rule.max);
      number.step = isTime ? '60' : '1';
      const value = row.override ?? row.value;
      number.value = isTime ? clock(value) : String(value);
      number.setAttribute('aria-label', t(`${label}：自定义值`, `${label}: custom value`));
    } else {
      for (const v of (rule.type === 'boolean' ? [true, false] : rule.opts)) option(String(v), display(t, key, v));
    }
    mode.value = row.override === null ? '' : number ? 'custom' : String(row.override);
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
      let v;
      if (timeKey(key)) {
        if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(raw)) return undefined;
        v = Number(raw.slice(0, 2)) * 60 + Number(raw.slice(3));
      } else {
        if (!/^\d+$/.test(raw)) return undefined;
        v = Number(raw);
      }
      return uint(v) && v >= rule.min && v <= rule.max ? v : undefined;
    }
    const submit = button(t('保存', 'Save'), () => {
      const v = read();
      if (v !== undefined && v !== row.override) return save(v);
    }, 'save', true);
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
    return { box, mode };
  }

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
      info.append(node('p', 'subtle', server.userId ? t(`当前身份：${server.userId}`, `Current identity: ${server.userId}`) : t('未登录', 'Not signed in')));
    }
    return info;
  }

  async function renderPolicy(ctx) {
    const p = mount(ctx);
    if (!p) return;
    const { t, body, node, button, message, current } = p;
    const server = ctx.standalone ? null : ctx.server;
    const scope = server ? { scope: 'server', serverId: server.id } : { scope: 'global' };
    if (!ctx.native) {
      body.append(scopeInfo(p, server), message(t('未连接原生宿主，无法读取或保存本机策略。', 'Native host unavailable. Device policies cannot be read or saved.')));
      return;
    }
    let model, editing = null, draft = null, busy = false;
    const sections = new Map();
    const opened = new Map([['desktop', !server], ['sync', Boolean(server)]]);
    const reloadLabel = t('重新读取设置', 'Reload settings');
    async function load() {
      if (!current() || busy) return;
      busy = true;
      body.replaceChildren(message(t('正在读取本机设置…', 'Reading device settings…')));
      try {
        const data = await ctx.call('policy.get', scope);
        if (!current()) return;
        model = snapshot(data, scope);
        if (draft) {
          const row = model.rows.get(draft.key);
          if (row && (draft.value === null || validValue(row.rule, draft.value))) editing = draft.key;
          else draft = null;
        }
        draw();
      } catch (e) {
        if (current()) problem(p, e, load, reloadLabel);
      } finally { busy = false; }
    }
    async function change(patch, confirmText) {
      if (!current() || busy) return;
      busy = true;
      try {
        if (confirmText) {
          const confirmed = await ctx.confirm(...confirmText);
          if (!current() || !confirmed) return;
        }
        const expectedRevision = model.revision;
        const args = { ...scope, expectedRevision };
        if (patch) args.patch = patch;
        body.replaceChildren(message(t('正在保存本机设置…', 'Saving device settings…')));
        const reply = await ctx.call(patch ? 'policy.set' : 'policy.reset', args);
        if (!current()) return;
        const saved = snapshot(reply, scope);
        if (saved.revision <= expectedRevision) throw invalidReply();
        model = saved;
        draft = null;
        ctx.onSettings?.(reply.settings);
        const focusKey = editing;
        editing = null;
        draw(focusKey);
        if (!server && (!patch || Object.keys(patch).some(k => appearance.includes(k))) && appearance.every(k => saved.rows.has(k))) {
          ctx.onAppearance(Object.fromEntries(appearance.map(k => [k, saved.rows.get(k).value])));
        }
        if (current()) ctx.notify('本机设置已保存。', 'Device settings saved.');
      } catch (e) {
        if (e?.code === 'revisionConflict' && editing && patch && own(patch,editing)) draft={key:editing,value:patch[editing]};
        editing = null;
        if (current()) problem(p, e, load, reloadLabel);
      } finally { busy = false; }
    }
    function draw(focusKey) {
      for (const [id, section] of sections) opened.set(id, section.open);
      sections.clear();
      const nodes = [scopeInfo(p, server)];
      if (model.blockedReasons.length) nodes.push(message(t('当前后台限制：', 'Current background restrictions: ') + reasonText(t, model.blockedReasons)));
      let focus;
      for (const [id, zh, en, fields] of groups) {
        if (!fields.some(([key]) => model.rows.has(key))) continue;
        const section = node('details', 'setting-group');
        section.open = opened.get(id) === true;
        sections.set(id, section);
        section.append(node('summary', '', t(zh, en)));
        for (const [key, zhLabel, enLabel] of fields) {
          const r = model.rows.get(key);
          if (!r) continue;
          const label = ctx.standalone && own(singleLabels,key) ? t(...singleLabels[key]) : t(zhLabel, enLabel), value = display(t, key, r.value);
          const item = node('div', 'setting-row'), info = node('div', 'setting-info');
          const valueLine = node('div', 'actions');
          const source = ctx.standalone ? r.source === 'builtin' ? t('内置默认','Built-in default') : t('已保存','Saved') : server && r.override === null ? t('继承全局', 'Device default (inherited)') : t(...sources[r.source]);
          valueLine.append(node('span', '', t(`当前值：${value}`, `Effective value: ${value}`)), node('span', server && r.override !== null ? 'tag selected' : 'tag', source));
          if (!ctx.standalone && !server && r.scope === 'globalOnly') valueLine.append(node('small', 'subtle', t('仅本机全局', 'Device only')));
          info.append(node('strong', '', label), valueLine);
          if (r.override !== null && r.override !== r.value) info.append(node('p', 'subtle', t(`已保存的覆盖：${display(t, key, r.override)}`, `Saved override: ${display(t, key, r.override)}`)));
          if (sync.has(key)) {
            const state = r.active ? t('策略允许', 'Allowed by policy') : r.value === true ? t('策略暂停', 'Paused by policy') : t('策略关闭', 'Off by policy');
            const why = r.blockedReasons.length ? reasonText(t, r.blockedReasons) : '';
            info.append(node('p', 'subtle', why ? `${state}: ${why}` : state));
          } else if (r.blockedReasons.length || (!r.active && r.value !== false)) {
            info.append(node('p', 'subtle', t('当前受限', 'Restricted') + (r.blockedReasons.length ? ': ' + reasonText(t, r.blockedReasons) : '')));
          }
          if (key === 'allowApprove') info.append(node('p', 'subtle', t('不授予审批权限。批准仍须在线核权和原生确认。', 'Does not grant approval rights. Approval still requires online authorization and native confirmation.')));
          item.append(info);
          if (key.startsWith('soundTone')) {
            const kind=key.slice('soundTone'.length).toLowerCase();
            const preview=button(t('试听'+zhLabel,'Preview '+enLabel),async()=>{
              if (busy || preview.disabled || !current()) return;
              preview.disabled=true;
              try {
                const result=await ctx.call('sound.preview',server?{serverId:server.id,kind}:{kind});
                if(!current())return;
                const states={played:['已播放试听音。','Preview played.'],muted:['提醒已静音。','Alerts are muted.'],busy:['另一个提醒正在播放。','Another sound is playing.'],unavailable:['当前无法播放提醒。','Alert playback is unavailable.']};
                if(!own(states,result?.status))throw invalidReply();
                ctx.notify(...states[result.status]);
              }catch(e){if(current()){const text=ctx.error(e);ctx.notify(text,text);}}
              finally{if(current())preview.disabled=false;}
            },'radio-tower',false,true);
            item.append(preview);
          }
          section.append(item);
          if (editing === key) {
            const editField = r.rule.type === 'shortcut' ? globalThis.NFShortcuts.editor : editor;
            const ed = editField(p, key, r, server, v => change({ [key]: v }), () => { if (!busy) { editing = null; draft=null; draw(key); } }, model.rows);
            section.append(ed.box);
            focus = ed.mode;
            if (draft?.key === key) {
              const attempted=draft.value;
              const pending=node('div','actions');
              pending.append(node('span','subtle',t('未保存：','Unsaved: ')+(attempted===null?ctx.standalone?t('恢复默认','Use default'):t('恢复继承','Inherit'):display(t,key,attempted))));
              pending.append(button(t('应用此草稿','Apply this draft'),()=>change({[key]:attempted}),'save'));
              section.append(pending);
            }
          } else {
            const edit = button(ctx.standalone ? t(`编辑${label}`,`Edit ${label}`) : t(`编辑${zhLabel}`, `Edit ${enLabel}`), () => { if (!busy) { editing = key; draw(); } }, 'pencil', false, true);
            edit.disabled = editing !== null;
            item.append(edit);
            if (server && r.override !== null) {
              const inherit=button(t('恢复继承：'+zhLabel,'Restore inheritance: '+enLabel),()=>change({[key]:null}),'rotate-ccw',false,true);
              inherit.disabled=editing!==null;item.append(inherit);
            }
            if (focusKey === key) focus = edit;
          }
        }
        nodes.push(section);
      }
      if (model.unknown) nodes.push(message(t('包含此版本不认识的设置。为保留这些设置，不能重置整个范围。', 'Some settings are not recognized by this version. Reset is unavailable to preserve them.')));
      const overrides = [...model.rows].filter(([, r]) => r.override !== null).map(([key]) => ctx.standalone && own(singleLabels,key) ? singleLabels[key] : labels.get(key));
      const reset = button(ctx.standalone ? t('恢复默认设置','Restore default settings') : server ? t('重置此 NF 的覆盖', 'Reset server overrides') : t('重置全局覆盖', 'Reset device overrides'), () => {
        const zh = overrides.map(x => x[0]).join('、'), en = overrides.map(x => x[1]).join(', ');
        return change(null, [
          (ctx.standalone ? '将以下设置恢复为内置默认值？这会同时影响受管服务与本机工作台。' : server ? `清除“${server.name}”的以下覆盖，恢复继承全局值？` : '清除以下全局覆盖，恢复内置默认值？继承这些值的 NF 也将随之更改。') + `\n\n${zh}\n\n保留凭证、网站数据、缓存以及会话固定和静音设置。`,
          (ctx.standalone ? 'Restore these settings to built-in defaults for the managed service and local workspace?' : server ? `Remove these overrides for ${server.name} and inherit device values?` : 'Restore these device defaults to built-in values? Servers inheriting them will also change.') + `\n\n${en}\n\nCredentials, site data, caches, pins and muted sessions are kept.`
        ]);
      }, 'rotate-ccw');
      reset.disabled = !overrides.length || model.unknown || editing !== null;
      const actions = node('div', 'actions');
      actions.append(reset);
      nodes.push(actions);
      body.replaceChildren(...nodes);
      if (focus) focus.focus();
    }
    await load();
  }

  const kinds = { done: ['完成提醒', 'Completion alert'], waiting: ['等待提醒', 'Waiting alert'], chat: ['聊天提醒', 'Chat alert'], review: ['审核提醒', 'Review alert'] };
  async function renderInbox(ctx) {
    const p = mount(ctx);
    if (!p) return;
    const { t, body, node, button, message } = p;
    const s = ctx.server;
    if (!ctx.native || !s) {
      body.append(message(!ctx.native ? t('未连接原生宿主，收件箱不可用。', 'Native host unavailable. The inbox cannot be read.') : t('请选择一个 NF 查看收件箱。', 'Select a server to view its inbox.')));
      return;
    }
    const { id, userId, authEpoch } = s;
    const current = () => p.current() && ctx.server?.id === id && ctx.server.userId === userId && ctx.server.authEpoch === authEpoch;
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
          if (!record(r) || !opaque(r.actionId) || typeof r.kind !== 'string' || !own(kinds, r.kind) || typeof r.read !== 'boolean' || typeof r.resolved !== 'boolean') throw invalidReply();
          return { actionId: r.actionId, kind: r.kind, read: r.read, resolved: r.resolved, uncertain: r.writeState === 'uncertain' || r.writeState === 'unknown' };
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
            info.append(node('strong', '', t(...kinds[item.kind])), node('span', 'tag', item.read ? t('已读', 'Read') : t('未读', 'Unread')));
            if (item.uncertain) info.append(node('p', 'subtle', t('操作回执未确认，请到原站核对。', 'The action receipt is unconfirmed. Check the original site.')));
            const check = button(t('查看', 'View'), () => {
              if (!current() || busy) return;
              if (previous && previous !== slot) previous.replaceChildren();
              previous = slot;
              return view(item, slot);
            }, 'book-open');
            check.setAttribute('aria-label', t(`查看${kinds[item.kind][0]}`, `View ${kinds[item.kind][1]}`));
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

  globalThis.NFPolicy = Object.freeze({ renderPolicy, renderInbox });
})();
