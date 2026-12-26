import { describe, expect, test } from 'bun:test';
import { checkedManagementMount, dispatchManagement, ManagementBridge, MANAGEMENT_BACK_SCRIPT, MANAGEMENT_ORIGIN, validManagementName } from '../entry/src/main/ets/host/ManagementBridge';
import type { Connector, Server } from '../entry/src/main/ets/host/Connector';

const ID = 'a'.repeat(32), PROFILE = 'b'.repeat(32);
const row = (patch: Partial<Server> = {}): Server => ({ id: ID, profile: PROFILE, name: 'NF', url: 'https://nf.example/team/',
  warnHttp: false, selected: true, authEpoch: 4, userId: 'account', cleanup: null,
  loginMode: 'native', loginState: 'verified', verifiedAt: 1000, ...patch });
function fixture(overrides: Partial<Connector> = {}) {
  const state = { rows: [row()], calls: [] as string[], navigation: [] as [string, string][] };
  const core = {
    list: async () => { state.calls.push('list'); return state.rows; },
    add: async (url: string, name: string) => { state.calls.push('add'); return row({ url, name: name || 'NF' }); },
    rename: async (id: string, name: string) => { state.calls.push('rename:' + id + ':' + name); },
    select: async (id: string, selected: boolean) => { state.calls.push('select:' + id + ':' + selected); },
    inspectHttp: async (url: string) => { state.calls.push('inspect:' + url); return true; },
    policy: async (id: string = '') => { state.calls.push('policy:' + id); return { scope: id ? 'server' : 'global', serverId: id || null }; },
    ...overrides
  } as unknown as Connector;
  return { core, state };
}

describe('Harmony Apps management bridge allowlist', () => {
  test('returns only the supported Harmony capabilities and rejects unimplemented operations', async () => {
    const { core } = fixture();
    expect(await dispatchManagement(core, { op: 'edition' }, { navigate: () => {} })).toEqual({ standalone: false,
      mobile: { platform: 'harmony', web: false, tabs: false, downloads: false, nativeNavigation: true } });
    await expect(dispatchManagement(core, { op: 'open', serverId: ID }, { navigate: () => {} })).rejects.toThrow('operationNotAllowed');
    await expect(dispatchManagement(core, { op: 'policy.set', scope: 'global', expectedRevision: 1, patch: {} },
      { navigate: () => {} })).rejects.toThrow('operationNotAllowed');
  });

  test('requires exact operation argument shapes and a canonical credential-free mount', async () => {
    const { core, state } = fixture();
    await expect(dispatchManagement(core, { op: 'list', extra: true }, { navigate: () => {} })).rejects.toThrow('invalidRequest');
    await expect(dispatchManagement(core, { op: 'add', url: 'https://user@nf.example/team/' }, { navigate: () => {} })).rejects.toThrow('invalidMount');
    await expect(dispatchManagement(core, { op: 'connect', serverId: ID, allow: true }, { navigate: () => {} })).rejects.toThrow('invalidRequest');
    expect(state.calls).toEqual([]);
  });

  test('uses desktop-compatible display-name and canonical mount checks', () => {
    expect(checkedManagementMount('HTTPS://NF.example:443/team')).toBe('https://nf.example/team/');
    expect(checkedManagementMount('http://nf.example:8080/team/')).toBe('http://nf.example:8080/team/');
    for (const address of ['https://user@nf.example/team/', 'https://nf.example/team?q=1', 'https://nf.example/a/../b',
      'https://nf.example:65536/team/', 'https://nf.example//team/']) expect(() => checkedManagementMount(address)).toThrow('invalidMount');
    expect(validManagementName('', true)).toBe(true);
    expect(validManagementName('Safe name', false)).toBe(true);
    expect(validManagementName('bad\u202eName', false)).toBe(false);
    expect(validManagementName('x'.repeat(97), false)).toBe(false);
  });

  test('projects private identity fields and routes only validated native destinations', async () => {
    const { core, state } = fixture();
    state.rows = [row({ loginState: 'mismatch', verifiedAt: 1000 })];
    const list = await dispatchManagement(core, { op: 'list' }, { navigate: () => {} }) as Server[];
    expect(list[0].userId).toBeNull();
    expect(list[0].verifiedAt).toBeNull();
    const navigation: [string, string][] = [];
    const result = await dispatchManagement(core, { op: 'mobile.navigate', page: 'management', serverId: ID },
      { navigate: (page, id) => navigation.push([page, id || '']) });
    expect(result).toBeNull();
    expect(navigation).toEqual([['management', ID]]);
    await expect(dispatchManagement(core, { op: 'mobile.navigate', page: 'home' },
      { navigate: (page, id) => navigation.push([page, id || '']) })).resolves.toBeNull();
    expect(navigation).toEqual([['management', ID], ['home', '']]);
    await expect(dispatchManagement(core, { op: 'mobile.navigate', page: 'home', serverId: ID },
      { navigate: () => {} })).rejects.toThrow('invalidRequest');
    await expect(dispatchManagement(core, { op: 'mobile.navigate', page: 'remote', serverId: ID },
      { navigate: () => {} })).rejects.toThrow('operationNotAllowed');
    await expect(dispatchManagement(core, { op: 'mobile.navigate', page: 'auth' }, { navigate: () => {} })).rejects.toThrow('invalidRequest');
  });

  test('native back lets the shared page handle dialogs and list state before leaving', async () => {
    const { core } = fixture();
    const scripts: string[] = [];
    let handled = 'true', homes = 0;
    const controller = { getUrl: () => MANAGEMENT_ORIGIN, getLastJavascriptProxyCallingFrameUrl: () => MANAGEMENT_ORIGIN,
      runJavaScript: (script: string) => { scripts.push(script); return Promise.resolve(handled); } };
    const bridge = new ManagementBridge(controller, () => core, () => true, { navigate: () => {} });
    bridge.requestBack(() => homes++);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(homes).toBe(0);
    handled = 'false';
    bridge.requestBack(() => homes++);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(homes).toBe(1);
    expect(scripts).toEqual([MANAGEMENT_BACK_SCRIPT, MANAGEMENT_BACK_SCRIPT]);
  });

  test('a late unhandled-back reply cannot leave after document teardown', async () => {
    const { core } = fixture();
    let finish!: (value: string) => void, homes = 0;
    const controller = { getUrl: () => MANAGEMENT_ORIGIN, getLastJavascriptProxyCallingFrameUrl: () => MANAGEMENT_ORIGIN,
      runJavaScript: (_script: string) => new Promise<string>(resolve => { finish = resolve; }) };
    const bridge = new ManagementBridge(controller, () => core, () => true, { navigate: () => {} });
    bridge.requestBack(() => homes++);
    bridge.close(); finish('false');
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(homes).toBe(0);
  });

  test('proxy answers only while the exact packaged management document is current', async () => {
    const { core, state } = fixture();
    let page = MANAGEMENT_ORIGIN, visible = true;
    const scripts: string[] = [];
    let frame = 'https://fixture.invalid/';
    const controller = { getUrl: () => page, getLastJavascriptProxyCallingFrameUrl: () => frame,
      runJavaScript: (script: string) => { scripts.push(script); return Promise.resolve('true'); } };
    const bridge = new ManagementBridge(controller, () => core, () => visible, { navigate: () => {} });
    const message = JSON.stringify({ id: '1', command: 'connector', request: { op: 'list' } });
    bridge.postMessage(message);
    frame = MANAGEMENT_ORIGIN;
    expect(bridge.ready).toBe(false);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(state.calls).toEqual([]);
    bridge.postMessage(message);
    bridge.postMessage(message);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(state.calls).toEqual(['list']);
    expect(scripts).toHaveLength(1);
    expect(bridge.ready).toBe(true);
    page = 'resource://rawfile/ui/other.html';
    bridge.postMessage(message);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(state.calls).toEqual(['list']);
    expect(scripts).toHaveLength(1);
  });

  test('native navigation waits for the originating JavaScript reply before unmounting', async () => {
    const { core } = fixture();
    const scripts: string[] = [], destinations: string[] = [];
    let release!: (value: string) => void, visible = true;
    const controller = { getUrl: () => MANAGEMENT_ORIGIN, getLastJavascriptProxyCallingFrameUrl: () => MANAGEMENT_ORIGIN,
      runJavaScript: (script: string) => { scripts.push(script); return new Promise<string>(resolve => { release = resolve; }); } };
    const bridge = new ManagementBridge(controller, () => core, () => visible,
      { navigate: page => { destinations.push(page); visible = false; } });
    bridge.postMessage(JSON.stringify({ id: '10', command: 'connector', request: { op: 'mobile.navigate', page: 'home' } }));
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(scripts).toHaveLength(1); expect(destinations).toEqual([]);
    expect(scripts[0]).toContain('window.__nfMobileReply');
    release('true');
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(destinations).toEqual(['home']);
  });

  test('a failed or retired reply cannot commit an otherwise valid native destination', async () => {
    for (const retire of ['failure', 'close', 'leave', 'replace', 'hidden']) {
      const { core } = fixture();
      let release!: (value: string) => void, owner = core, page = MANAGEMENT_ORIGIN, visible = true;
      const destinations: string[] = [];
      const controller = { getUrl: () => page, getLastJavascriptProxyCallingFrameUrl: () => MANAGEMENT_ORIGIN,
        runJavaScript: (_script: string) => new Promise<string>(resolve => { release = resolve; }) };
      const bridge = new ManagementBridge(controller, () => owner, () => visible, { navigate: page => destinations.push(page) });
      bridge.postMessage(JSON.stringify({ id: '11', command: 'connector', request: { op: 'mobile.navigate', page: 'home' } }));
      await new Promise(resolve => setTimeout(resolve, 0));
      if (retire === 'close') bridge.close();
      if (retire === 'leave') page += '#retired';
      if (retire === 'replace') owner = fixture().core;
      if (retire === 'hidden') visible = false;
      release(retire === 'failure' ? 'false' : 'true');
      await new Promise(resolve => setTimeout(resolve, 0));
      expect(destinations).toEqual([]);
    }
  });

  test('only one native transition may be pending and readiness needs a delivered list', async () => {
    const { core } = fixture();
    const scripts: string[] = [], destinations: string[] = [];
    const controller = { getUrl: () => MANAGEMENT_ORIGIN, getLastJavascriptProxyCallingFrameUrl: () => MANAGEMENT_ORIGIN,
      runJavaScript: (script: string) => { scripts.push(script); return Promise.resolve('true'); } };
    const bridge = new ManagementBridge(controller, () => core, () => true, { navigate: page => destinations.push(page) });
    bridge.postMessage(JSON.stringify({ id: '12', command: 'connector', request: { op: 'mobile.navigate', page: 'home' } }));
    bridge.postMessage(JSON.stringify({ id: '13', command: 'connector', request: { op: 'mobile.navigate', page: 'settings' } }));
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(destinations).toEqual(['home']); expect(scripts.some(script => script.includes('hostBusy'))).toBe(true);
    const stalled = new ManagementBridge({ ...controller, runJavaScript: () => Promise.resolve('false') }, () => core, () => true,
      { navigate: () => {} });
    stalled.postMessage(JSON.stringify({ id: '14', command: 'connector', request: { op: 'list' } }));
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(stalled.ready).toBe(false);
  });

  test('repeated Back does not consume multiple history entries while its reply is pending', async () => {
    const { core } = fixture();
    const scripts: string[] = [];
    let release!: (value: string) => void, homes = 0;
    const controller = { getUrl: () => MANAGEMENT_ORIGIN, getLastJavascriptProxyCallingFrameUrl: () => MANAGEMENT_ORIGIN,
      runJavaScript: (script: string) => { scripts.push(script); return new Promise<string>(resolve => { release = resolve; }); } };
    const bridge = new ManagementBridge(controller, () => core, () => true, { navigate: () => {} });
    bridge.requestBack(() => homes++); bridge.requestBack(() => homes++);
    expect(scripts).toEqual([MANAGEMENT_BACK_SCRIPT]);
    release('true'); await new Promise(resolve => setTimeout(resolve, 0));
    expect(homes).toBe(0);
    bridge.requestBack(() => homes++); release('false');
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(homes).toBe(1); bridge.close();
  });

  test('a request that finishes after screen lock cannot return private data', async () => {
    let finish: (rows: Server[]) => void = () => {};
    const { core } = fixture({ list: () => new Promise(resolve => { finish = resolve; }) } as Partial<Connector>);
    let visible = true;
    const scripts: string[] = [];
    const controller = { getUrl: () => MANAGEMENT_ORIGIN, getLastJavascriptProxyCallingFrameUrl: () => MANAGEMENT_ORIGIN,
      runJavaScript: (script: string) => { scripts.push(script); return Promise.resolve('true'); } };
    const bridge = new ManagementBridge(controller, () => core, () => visible, { navigate: () => {} });
    bridge.postMessage(JSON.stringify({ id: '2', command: 'connector', request: { op: 'list' } }));
    await Promise.resolve();
    visible = false;
    finish([row()]);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(scripts).toEqual([]);
  });
  test('a late server lookup cannot navigate after a document or host is retired', async () => {
    for (const retire of ['close', 'replace', 'leave']) {
      let finish!: (rows: Server[]) => void;
      const { core } = fixture({ list: () => new Promise(resolve => { finish = resolve; }) });
      let owner = core, url = MANAGEMENT_ORIGIN;
      const callbacks: string[] = [];
      const controller = { getUrl: () => url, getLastJavascriptProxyCallingFrameUrl: () => MANAGEMENT_ORIGIN,
        runJavaScript: (script: string) => { callbacks.push(script); return Promise.resolve('true'); } };
      const bridge = new ManagementBridge(controller, () => owner, () => true, { navigate: page => callbacks.push(page) });
      bridge.postMessage(JSON.stringify({ id: '3', command: 'connector', request: { op: 'mobile.navigate', page: 'auth', serverId: ID } }));
      await Promise.resolve();
      if (retire === 'close') bridge.close();
      if (retire === 'replace') owner = fixture().core;
      if (retire === 'leave') url += '#other';
      finish([row()]);
      await new Promise(resolve => setTimeout(resolve, 0));
      expect(callbacks).toEqual([]);
    }
  });
});
