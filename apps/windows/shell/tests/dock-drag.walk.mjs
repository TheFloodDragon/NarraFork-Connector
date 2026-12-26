// Offline integration walk: bun dock-drag.walk.mjs <NF 0.11 checkout with dependencies> <Chromium executable>
// Use the actual NF drop rules and its locked Dockview, without starting a server or touching a profile.
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {join, resolve} from 'node:path';

const nf = resolve(process.argv[2]);
const puppeteer = createRequire(join(nf, 'package.json'))('puppeteer-core');
const adapter = await Bun.file(new URL('../src/native/dock_drag.js', import.meta.url)).text();
const build = await Bun.build({
  entrypoints: [join(nf, 'frontend/components/dockview/useDockviewDnd.ts')],
  target: 'browser', define: {'process.env.NODE_ENV': '"production"'}
});
assert.ok(build.success, build.logs.join('\n'));
const rules = await build.outputs[0].text();
const base = 'https://fixture.invalid/nf/';
const browser = await puppeteer.launch({executablePath: process.argv[3]});
try {
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', err => errors.push(err.message));
  await page.setViewport({width:1100, height:700});
  await page.setRequestInterception(true);
  page.on('request', req => {
    if (req.url() === base + 'rules.js') return req.respond({contentType:'text/javascript', body:rules});
    if (req.url() !== base) return req.abort();
    return req.respond({contentType:'text/html', body:`<!doctype html><style>
      body{margin:0;display:flex} #dock{width:900px;height:600px}
      aside .dv-render-overlay{width:160px;height:600px;position:static}</style>
      <div data-dockview-surface="workspace:fixture"><div id="dock"></div></div>
      <aside data-dockview-surface="workspace:other"><div class="dv-render-overlay"></div></aside>`});
  });
  await page.goto(base);
  await page.addScriptTag({path:join(nf, 'node_modules/dockview-core/dist/dockview-core.js')});
  await page.evaluate(async () => {
    const {bindNativeDropPreview, dropNativePanel} = await import('./rules.js');
    const root = document.querySelector('[data-dockview-surface]');
    const api = window.api = window['dockview-core'].createDockview(root.firstChild, {
      defaultRenderer:'always', createComponent:() => ({element:document.createElement('div'), init(){}})
    });
    window.drops = 0;
    const foreign = document.querySelector('aside');
    foreign.ondragover = e => e.preventDefault();
    foreign.ondrop = () => { throw new Error('drop leaked into another surface'); };
    api.onWillDrop(e => { window.drops++; dropNativePanel(api, e); });
    bindNativeDropPreview(api, root, hit => { window.preview = hit?.variant; });
    for (const id of ['A','B']) api.addPanel({id, component:'panel', title:'Narrator '+id});
    // Simulate a host that never delivers OS dragover/drop to the page.
    window.blockSystemDrag = e => {
      if (e.isTrusted) { e.preventDefault(); e.stopImmediatePropagation(); }
    };
    window.addEventListener('dragstart', window.blockSystemDrag, true);
  });
  await page.waitForSelector('.dv-tab');
  const layout = () => page.evaluate(() => api.groups.map(group => {
    const box = group.element.getBoundingClientRect();
    return [box.x, box.y, group.panels.map(panel => panel.id).join('')];
  }).sort((a,b) => a[1]-b[1] || a[0]-b[0]).map(g => g[2]));
  async function drag(id, x, y, intent, cancel = false) {
    const tab = await page.$(`.dv-tab[data-tab-panel-id="${id}"]`);
    const box = await tab.boundingBox();
    await page.mouse.move(box.x+15, box.y+box.height/2);
    await page.mouse.down();
    await page.mouse.move(x, y, {steps:10});
    if (intent) assert.equal(await page.evaluate(() => window.preview), intent);
    if (cancel) await page.keyboard.press('Escape');
    await page.mouse.up();
    await page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
    assert.equal(await page.evaluate(() => window.preview), undefined);
    assert.deepEqual(errors, []);
    return layout();
  }
  assert.deepEqual(await drag('B', 840, 290), ['AB']);
  assert.equal(await page.evaluate(adapter + `("https://fixture.invalid/other/")`), 0);
  assert.equal(await page.evaluate(adapter + `(${JSON.stringify(base)})`), 1);
  await page.evaluate(() => {
    history.pushState({}, '', 'narrators/workspace/fixture');
    window.tabClicks = 0;
    document.addEventListener('click', e => { if (e.target.closest('.dv-tab')) window.tabClicks++; });
  });
  await page.click('.dv-tab[data-tab-panel-id="A"]');
  await page.waitForFunction(() => api.activePanel.id === 'A');
  assert.deepEqual(await drag('B', 840, 290, 'right'), ['A','B']);
  // With native DnD available, the adapter must still commit only once.
  await page.evaluate(() => window.removeEventListener('dragstart', window.blockSystemDrag, true));
  assert.deepEqual(await drag('A', 665, 310, 'swap'), ['B','A']);
  assert.deepEqual(await drag('B', 590, 230, 'merge'), ['AB']);
  assert.deepEqual(await drag('A', 430, 530, 'below', true), ['AB']);
  assert.deepEqual(await drag('A', 975, 320), ['AB']);
  await page.evaluate(() => document.addEventListener('dragstart', e => e.preventDefault(), {capture:true, once:true}));
  assert.deepEqual(await drag('A', 430, 530), ['AB'], 'a page veto must not fall through to native DnD');
  assert.deepEqual(await drag('A', 360, 18), ['BA'], 'reorder within the tab strip');
  assert.deepEqual(await drag('A', 430, 530, 'below'), ['B','A']);
  assert.equal(await page.evaluate(() => window.drops), 5);
  assert.equal(await page.evaluate(() => window.tabClicks), 1);
} finally {
  await browser.close();
}
