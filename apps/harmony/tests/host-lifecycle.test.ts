import { describe, expect, test } from 'bun:test';
import { checkedManagementMount, validManagementName } from '../entry/src/main/ets/host/ManagementBridge';

// Execute the actual lifecycle method with injected local ports, not the Harmony SDK or a device.
function method(source: string, name: string): string {
  let start = source.indexOf(`  private async ${name}(`);
  if (start < 0) start = source.indexOf(`  private ${name}(`);
  expect(start).toBeGreaterThanOrEqual(0);
  const open = source.indexOf('{', start);
  let end = open + 1, depth = 1;
  while (depth && end < source.length) {
    if (source[end] === '{') depth++;
    else if (source[end] === '}') depth--;
    end++;
  }
  expect(depth).toBe(0);
  return source.slice(start, end);
}

async function fixture(stage: 'subscribe' | 'recheck' | 'none') {
  const source = await Bun.file(new URL('../entry/src/main/ets/host/SessionHost.ets', import.meta.url)).text();
  let release!: () => void, entered!: () => void;
  const waiting = new Promise<void>(resolve => { release = resolve; });
  const started = new Promise<void>(resolve => { entered = resolve; });
  const instances: FakeCore[] = [];
  class FakeCore {
    starts = 0;
    stops = 0;
    constructor() { instances.push(this); }
    async start(_dir: string) { this.starts++; }
    async stop() { this.stops++; }
  }
  const js = new Bun.Transpiler({ loader: 'ts' }).transformSync(`class HostModel {${method(source, 'create')}}`);
  const model = new Function('preferences', 'Connector', 'NativeBridge', 'SiteIsolation', 'StartupLogin', 'OsStartupVault', 'downloads', 'nfHost',
    `${js}\nreturn new HostModel();`)(
    { getPreferences: async () => ({}) }, FakeCore, class {}, class {}, class {}, class {}, { configure: () => {} }, {});
  Object.assign(model, { generation: 1, beginning: Promise.resolve(), core: null, context: null,
    subscribe: async () => { if (stage === 'subscribe') { entered(); await waiting; } },
    recheck: async () => { if (stage === 'recheck') { entered(); await waiting; } }, obscure: () => {} });
  return { model, instances, release, started };
}

describe('Harmony host startup ownership', () => {
  test('a close while subscribing cannot return a stopped connector', async () => {
    const { model, instances, started, release } = await fixture('subscribe');
    const pending = model.create({ filesDir: 'private-dir' }, 1);
    await started;
    model.generation++; model.core = null; model.context = null;
    release();
    await expect(pending).rejects.toThrow('HOST_UNAVAILABLE');
    expect(instances[0].stops).toBe(1); expect(model.core).toBeNull();
  });

  test('a late recheck cannot return the old connector or discard a replacement', async () => {
    const { model, instances, started, release } = await fixture('recheck');
    const pending = model.create({ filesDir: 'private-dir' }, 1);
    await started;
    const replacement = {};
    model.generation++; model.core = replacement;
    release();
    await expect(pending).rejects.toThrow('HOST_UNAVAILABLE');
    expect(instances[0].stops).toBe(1); expect(model.core).toBe(replacement);
  });

  test('the current generation returns its live connector', async () => {
    const { model, instances } = await fixture('none');
    const core = await model.create({ filesDir: 'private-dir' }, 1);
    expect(core).toBe(instances[0]); expect(model.core).toBe(core);
    expect(core.starts).toBe(1); expect(core.stops).toBe(0);
  });
});

async function mutationFixture(core: unknown) {
  const source = await Bun.file(new URL('../entry/src/main/ets/pages/Index.ets', import.meta.url)).text();
  const js = new Bun.Transpiler({ loader: 'ts' }).transformSync(`class IndexModel {${method(source, 'saveServer')}\n${method(source, 'wipe')}}`);
  const host = { core };
  const panel = new Function('host', 'downloads', 'checkedManagementMount', 'validManagementName', `${js}\nreturn new IndexModel();`)(
    host, { revoke: async () => {} }, checkedManagementMount, validManagementName);
  const pending: Promise<void>[] = [];
  Object.assign(panel, { attached: true, reveal: true, busy: false, gen: 1, viewEpoch: 1, screen: 'add',
    serverId: 'a'.repeat(32), name: 'New NF', url: 'https://nf.invalid/team/', message: '',
    servers: [{ id: 'a'.repeat(32), name: 'Old NF', url: 'https://old.invalid/', profile: '1'.repeat(32),
      selected: true, authEpoch: 4, cleanup: null, userId: 'account', loginMode: 'native' }],
    current: () => panel.servers.find(row => row.id === panel.serverId) ?? null,
    t: (zh: string) => zh, editAddress: (address: string) => { panel.url = address; },
    run: (action: (core: unknown) => Promise<void>) => { pending.push(action(core)); },
    go: (screen: string, id: string = '') => { panel.viewEpoch++; panel.screen = screen; if (id) panel.serverId = id; } });
  return { panel, pending, host };
}

describe('Harmony durable mutations do not reclaim a departed view', () => {
  test('saving after Back keeps the user on the management page', async () => {
    let release!: (row: unknown) => void;
    const core = { add: () => new Promise(resolve => { release = resolve; }) };
    const { panel, pending } = await mutationFixture(core);
    panel.saveServer(); panel.go('management');
    release({ id: 'c'.repeat(32), name: 'Saved NF' }); await pending[0];
    expect(panel.screen).toBe('management'); expect(panel.serverId).toBe('a'.repeat(32));
    expect(panel.name).toBe('New NF');
  });

  test('a current save moves to the newly created record', async () => {
    const core = { add: async () => ({ id: 'c'.repeat(32), name: 'Saved NF' }) };
    const { panel, pending } = await mutationFixture(core);
    panel.saveServer(); await pending[0];
    expect(panel.screen).toBe('details'); expect(panel.serverId).toBe('c'.repeat(32));
    expect(panel.name).toBe('Saved NF');
  });

  test('a late cleanup hides the retired identity without reopening its old panel', async () => {
    let release!: () => void;
    const wait = new Promise<void>(resolve => { release = resolve; });
    const core = { cancelAuth: async () => 0, cleanup: async (_id: string, _kind: string, marked: () => void) => { await wait; marked(); } };
    const { panel, pending } = await mutationFixture(core);
    panel.screen = 'details'; panel.wipe('remove'); panel.go('management'); release(); await pending[0];
    expect(panel.screen).toBe('management'); expect(panel.servers[0].selected).toBe(false);
    expect(panel.servers[0].cleanup).toBe('remove'); expect(panel.servers[0].userId).toBeNull();
  });

  test('cleanup navigation remains valid across its own retirement transition', async () => {
    const core = { cancelAuth: async () => 0, cleanup: async (_id: string, _kind: string, marked: () => void) => { marked(); } };
    const { panel, pending } = await mutationFixture(core);
    panel.screen = 'details'; panel.wipe('logout'); await pending[0];
    expect(panel.screen).toBe('home'); expect(panel.serverId).toBe('');
  });
});
