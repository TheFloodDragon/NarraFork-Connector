"""Offline shortcut walk in Edge. No live server, remote credentials, or native WebView2 IPC.

python apps/ui/tests/shortcuts_walk.py [--channel msedge]
"""
import argparse
import json
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

UI = Path(__file__).resolve().parents[1]
PAGE = (UI.parent / 'windows/shell/src/native/shortcut_page.js').read_text(encoding='utf-8')
BASE = 'https://fixture.invalid/sub/'
KEYS = ['Ctrl+S', 'Ctrl+F', 'Ctrl+Tab', 'Ctrl+Shift+Tab', 'Ctrl+W', 'Ctrl+J']
NAME = '__shortcut_fixture'
SETTINGS = '''<main><button id="neutral">Focus</button><input id="ordinary"><input id="numeric" type="number">
<input id="password" type="password"><form><input id="credential"><input type="password"></form>
<input id="otp" autocomplete="one-time-code"><textarea id="editor"></textarea>
<div class="xterm"><input id="terminal"></div><div class="monaco-editor"><input id="code"></div>
<div id="editable" contenteditable></div><dialog><input id="modal"></dialog>
<iframe srcdoc="<button>Child</button>"></iframe></main>
<div class="mantine-Affix-root"><button class="mantine-Button-root" id="save">Enregistrer</button></div>'''
SEARCH = '''<header><input id="header"></header><main><button id="neutral">Focus</button>
<div class="mantine-TextInput-wrapper"><div class="mantine-TextInput-section" data-position="left"><svg class="tabler-icon-search"></svg></div>
<input class="mantine-TextInput-input" id="query"></div></main>'''


def check_page(page):
    def install(keys=KEYS, entry=BASE):
        return page.evaluate(PAGE + f'({json.dumps(NAME)}, {json.dumps(keys)}, {json.dumps(entry)})')

    def dom(path, markup):
        page.goto(BASE + path)
        page.evaluate('html => {document.body.innerHTML=html;window.seen=[];window.used=0}', markup)
        page.evaluate('''() => {
          document.addEventListener('keydown',e=>{if(e.ctrlKey||e.altKey){seen.push([e.key,e.isTrusted]);e.preventDefault()}});
          document.getElementById('save')?.addEventListener('click',()=>used++);
        }''')
        return install()

    def take(index, mode=0):
        return page.evaluate('args => window[args[0]](args[1],args[2])', [NAME, mode, index])

    def press_at(selector, chord, index, expect_result):
        page.locator(selector).focus()
        page.keyboard.press(chord)
        actual = take(index)
        assert actual == expect_result, (selector, chord, index, actual, expect_result)
        assert take(index) == 0, 'receipt must be one-shot'

    assert dom('settings/appearance', SETTINGS) == 1
    for selector in ['#neutral', '#ordinary', '#numeric']:
        press_at(selector, 'Control+s', 0, 1)
        assert page.evaluate('document.activeElement.id') == selector[1:]
    assert page.evaluate('used') == 3
    for selector in ['#password', '#credential', '#otp', '#editor', '#terminal', '#code', '#editable']:
        press_at(selector, 'Control+s', 0, 0)
    press_at('#ordinary', 'Control+j', 5, 0)
    assert page.evaluate('seen.some(([key,trusted])=>key==="j" && trusted)')
    page.locator('#ordinary').focus()
    page.evaluate("document.activeElement.dispatchEvent(new CompositionEvent('compositionstart',{bubbles:true}))")
    page.keyboard.press('Control+s')
    assert take(0) == 0
    page.evaluate("document.activeElement.dispatchEvent(new CompositionEvent('compositionend',{bubbles:true}))")
    page.evaluate("document.querySelector('dialog').showModal()")
    press_at('#modal', 'Control+s', 0, 0)
    page.evaluate("document.querySelector('dialog').close()")
    assert page.evaluate('used') == 3
    page.frame_locator('iframe').locator('button').focus()
    page.keyboard.press('Control+j')
    assert take(5) == 0
    assert page.frames[1].evaluate(PAGE + f'({json.dumps(NAME)}, {json.dumps(KEYS)}, {json.dumps(BASE)})') == 0
    page.evaluate('''() => {const host=document.createElement('fixture-terminal');document.body.append(host);
      const input=document.createElement('input');host.attachShadow({mode:'closed'}).append(input);input.focus()}''')
    page.keyboard.press('Control+j'); assert take(5) == 0
    for shortcut, index in [('Control+Tab',2),('Control+Shift+Tab',3),('Control+w',4),('Control+j',5)]:
        press_at('#neutral', shortcut, index, 1)
    page.evaluate("window.dispatchEvent(new KeyboardEvent('keydown',{ctrlKey:true,key:'j',keyCode:74,bubbles:true}))")
    assert take(5) == 0
    page.keyboard.press('Control+j'); page.locator('#ordinary').focus()
    assert take(5) == 0
    page.locator('#neutral').focus(); page.keyboard.press('Control+j')
    page.evaluate("history.pushState({},'', '/sub/settings/gateway')")
    assert take(5) in (0,2)
    changed = list(KEYS); changed[0]='Alt+Shift+Q'; changed[5]=''
    assert install(changed) == 1
    press_at('#neutral','Control+j',5,0); press_at('#neutral','Control+s',0,0)
    press_at('#ordinary','Alt+Shift+q',0,1)
    assert page.evaluate('used') == 4
    print('  settings focus, four shell keys, composition, terminal, iframe, stale receipts and remap: PASS')

    # NF 0.11 wraps the instance actions in a Paper. Only the final button saves.
    actions = '''<div class="mantine-Affix-root"><div class="mantine-Paper-root"><div class="mantine-Group-root">
      <button class="mantine-Button-root" data-variant="subtle" onclick="window.discarded=true">A</button>
      <button class="mantine-Button-root" id="save">B</button></div></div></div>'''
    form = '<main><input id="ordinary"></main>'
    assert dom('settings/general', form + actions) == 1
    press_at('#ordinary','Control+s',0,1)
    assert page.evaluate('used === 1 && !window.discarded')
    page.locator('#save').evaluate('b => b.disabled=true')
    press_at('#ordinary','Control+s',0,2)
    assert take(0,1) == 3 and page.evaluate('used === 1 && !window.discarded')
    assert dom('settings/general', form + actions + actions.replace('id="save"', 'id="other"')) == 1
    press_at('#ordinary','Control+s',0,2)
    assert take(0,1) == 3 and page.evaluate('used === 0 && !window.discarded')
    assert dom('settings/account', form + actions) == 1
    press_at('#ordinary','Control+s',0,0)
    assert page.evaluate('used === 0 && !window.discarded')

    assert dom('settings/providers', '''<main><button id="neutral">Focus</button></main><div class="mantine-Affix-root">
      <div class="mantine-Group-root"><button class="mantine-Button-root" data-variant="subtle">A</button>
      <button class="mantine-Button-root" id="save">B</button></div></div>''') == 1
    press_at('#neutral','Control+s',0,1)
    assert page.evaluate('used') == 1
    page.locator('#save').evaluate('b => b.disabled=true')
    # The fixture's own handler prevents unsupported keys; the adapter must yield to it.
    press_at('#neutral','Control+s',0,2)
    assert take(0,1) == 3 and page.evaluate('used') == 1
    assert dom('settings/appearance', '<main><button id="neutral">Save</button></main>') == 1
    press_at('#neutral','Control+s',0,2)
    assert take(0,1) == 3 and page.evaluate('seen.some(([key])=>key==="s")')
    # Unrelated controls outside main cannot mask the reviewed floating Save.
    outside = SETTINGS + '<button data-nf-shortcut="settings-save">X</button><button data-nf-shortcut="settings-save">Y</button>'
    assert dom('settings/appearance', outside) == 1
    press_at('#neutral','Control+s',0,1)
    assert page.evaluate('used') == 1
    duplicate = SETTINGS.replace('</main>', '<button data-nf-shortcut="settings-save">X</button><button data-nf-shortcut="settings-save">Y</button></main>')
    assert dom('settings/appearance', duplicate) == 1
    press_at('#neutral','Control+s',0,2)
    assert take(0,1) == 3 and page.evaluate('used') == 0
    assert dom('settings/security', SETTINGS) == 1
    press_at('#ordinary','Control+s',0,0)
    assert dom('login',SETTINGS) == 0
    assert dom('narrators',SEARCH) == 1
    press_at('#neutral','Control+f',1,1)
    assert page.evaluate('document.activeElement.id') == 'query'
    assert take(1,1) == 2  # manager request cannot steal focus from the active search input
    assert dom('narrators/demo', '''<main><button id="neutral">focus</button><div data-testid="narrator-status-toolbar">
      <div data-toolbar-action="search"><button data-variant="subtle" id="save">Buscar</button></div></div></main>''') == 1
    press_at('#neutral','Control+f',1,1)
    assert page.evaluate('used') == 1
    page.evaluate('''() => {
      document.querySelector('#save').setAttribute('data-variant','light');
      const wrap=id=>`<div class="mantine-TextInput-wrapper"><div class="mantine-TextInput-section" data-position="left"><svg class="tabler-icon-search"></svg></div><input class="mantine-TextInput-input" id="${id}"></div>`;
      document.querySelector('main').insertAdjacentHTML('beforeend', '<section class="dv-content-container">'+wrap('unrelated')+'</section><section><div class="nf-panel-header"><div><svg class="tabler-icon-search"></svg></div></div><div>'+wrap('panel-query')+'</div></section>');
    }''')
    press_at('#neutral','Control+f',1,1)
    assert page.evaluate('document.activeElement.id') == 'panel-query' and page.evaluate('used') == 1
    assert take(5,1) == 0  # no shell action from the page callable
    hidden = SETTINGS.replace('</main>', '<button data-nf-shortcut="settings-save" hidden>Old save</button></main>')
    assert dom('settings/appearance///?tab=general#section', hidden) == 1
    press_at('#neutral','Control+s',0,1)
    assert page.evaluate('used') == 1
    disabled = SETTINGS.replace('</main>', '<button data-nf-shortcut="settings-save" disabled>Disabled save</button></main>')
    assert dom('settings/appearance', disabled) == 1
    press_at('#neutral','Control+s',0,2)
    assert take(0,1) == 3 and page.evaluate('used') == 0
    assert dom('settings/appearance', SETTINGS + '<main><button>Other region</button></main>') == 1
    press_at('#neutral','Control+s',0,2)
    assert take(0,1) == 3 and page.evaluate('used') == 0
    for change in [
        "const old=document.querySelector('#save'), fresh=old.cloneNode(true);fresh.onclick=()=>used++;old.replaceWith(fresh)",
        "document.querySelector('#save').disabled=true",
        "history.replaceState({},'',location.pathname+'?different=1')",
        "history.replaceState({},'',location.pathname+'#different')",
    ]:
        assert dom('settings/appearance', SETTINGS) == 1
        page.locator('#neutral').focus(); page.keyboard.press('Control+s')
        page.evaluate('() => {' + change + '}')
        assert take(0) == 2 and page.evaluate('used') == 0
    recorder = SETTINGS.replace('</main>', '<div data-shortcut-editor><button id="recorder">Record</button></div></main>')
    assert dom('settings/appearance', recorder) == 1
    press_at('#recorder','Control+s',0,0)
    open_search = '''<main><button id="neutral">Focus</button>
      <button id="save" data-nf-shortcut="narrator-search" aria-expanded="true">Toggle</button>
      <input id="query" data-nf-shortcut="narrator-search"></main>'''
    assert dom('narrators/demo', open_search) == 1
    press_at('#neutral','Control+f',1,1)
    assert page.evaluate('document.activeElement.id') == 'query' and page.evaluate('used') == 0
    assert dom('narrators/demo', open_search.replace('<input id="query"', '<input readonly id="query"')) == 1
    press_at('#neutral','Control+f',1,2)
    assert take(1,1) == 3 and page.evaluate('used') == 0
    assert dom('narrators/demo', open_search.replace('</main>', '<input data-nf-shortcut="narrator-search"></main>')) == 1
    press_at('#neutral','Control+f',1,2)
    assert take(1,1) == 3 and page.evaluate('used') == 0
    assert dom('tools', open_search) == 1
    press_at('#neutral','Control+f',1,0)
    assert take(1,1) == 2 and page.evaluate('used') == 0
    print('  scoped and unique targets, replaced controls, URL changes and open search: PASS')
    assert install([''] * 6) == 0 and page.evaluate('name => typeof window[name]',NAME) == 'undefined'
    assert install(entry='https://other.invalid/sub/') == 0
    print('  original-site save/search shapes, wrong mount, ambiguous controls, unknown page and disable: PASS')


def check_manager(page):
    page.goto(BASE + 'manager')
    page.add_script_tag(path=str(UI / 'shortcuts.js'))
    page.add_style_tag(path=str(UI / 'workbench.css'))
    page.add_style_tag(path=str(UI / 'shortcuts.css'))
    page.evaluate('''() => {
      document.body.innerHTML='<main id="settings"></main>'; window.writes=[];window.commands=[];
      const node=(tag,cls,txt)=>{const n=document.createElement(tag);n.className=cls||'';n.textContent=txt||'';return n};
      const p={node,t:(_,en)=>en,button:(label,fn)=>{const b=node('button','btn',label);b.type='button';b.onclick=fn;return b}};
      const rows = new Map(Object.entries(NFShortcuts.defaults).map(([k,value])=>[k,{value}]));
      let current='Ctrl+Shift+Q';
      function draw(){const v=current??'Ctrl+S';rows.set('keySave',{value:v});
        settings.replaceChildren(NFShortcuts.editor(p,'keySave',{value:v,parentValue:'Ctrl+S',override:current},true,
          value=>{current=value;writes.push(value);draw()},()=>draw(),rows).box)}
      draw();document.addEventListener('keydown',e=>{const action=NFShortcuts.match(e,NFShortcuts.defaults);if(action)commands.push(action)});
    }''')
    r = page.get_by_title('Record shortcut'); save = page.get_by_role('button',name='Save', exact=True)
    r.click(); page.keyboard.press('Control+f')
    expect(page.get_by_role('status')).to_contain_text('Already used for Search narrators')
    expect(save).to_be_disabled()
    r.click(); page.keyboard.press('Control+c')
    expect(page.get_by_role('status')).to_contain_text('reserved')
    page.keyboard.press('Escape'); r.click(); page.keyboard.press('Alt+Shift+q'); save.click()
    expect(r).to_contain_text('AltShiftQ')
    page.get_by_role('button',name='Unbind').click(); save.click()
    expect(r).to_have_text('Unbound')
    page.get_by_role('button',name='Inherit device value').click(); save.click()
    expect(page.get_by_role('status')).to_contain_text('Inherits the device setting')
    assert page.evaluate('writes') == ['Alt+Shift+Q','',None]
    r.click(); page.keyboard.press('Tab')
    expect(r).to_have_attribute('aria-pressed','false')
    assert page.evaluate('commands') == []
    page.set_viewport_size({'width':320,'height':640})
    assert page.evaluate('document.querySelector(".shortcut-editor").scrollWidth <= document.querySelector(".shortcut-editor").clientWidth')
    print('  manager recorder, conflicts, cancel, unbind, inherit, keyboard exit and narrow layout: PASS')


def check_policy(page):
    page.goto(BASE + 'manager'); page.add_script_tag(path=str(UI / 'shortcuts.js')); page.add_script_tag(path=str(UI / 'policy.js'))
    page.evaluate('''async () => {
      const root=document.body; root.replaceChildren(); const current={}; let revision=7;
      const server={id:'a'.repeat(32),name:'Fixture',url:location.origin+'/sub/'}; window.patches=[];
      const ctx={root,server,native:true,current:()=>true,t:(_,en)=>en,notify:()=>{},error:e=>String(e),
        call:async(op,args)=>{if(op==='policy.set'){
          if(args.scope!=='server'||args.serverId!==server.id||args.expectedRevision!==revision)throw Error('wrong scope or revision');
          patches.push(args.patch); for(const [k,v] of Object.entries(args.patch)){if(v===null)delete current[k];else current[k]=v} revision++;
        }else if(op!=='policy.get')throw Error(op);
        const settings=Object.fromEntries(Object.entries(NFShortcuts.defaults).map(([k,parentValue])=>[k,{type:'shortcut',
          scope:['keySave','keySearch'].includes(k)?'both':'globalOnly',value:current[k]??parentValue,parentValue,
          override:current[k]??null,source:Object.hasOwn(current,k)?'server':'builtin',active:true,blockedReasons:[]}]));
        return {scope:'server',serverId:server.id,revision,settings,blockedReasons:[]};}};
      await NFPolicy.renderSettings({...ctx,settingsView:{group:'workspace'}});
    }''')
    page.locator('[data-setting-category="workspace"]').click()
    page.locator('.settings-advanced > summary').click()
    edit = page.get_by_role('button',name='Edit Save settings',exact=True)
    assert page.get_by_role('button',name='Edit Next tab').count() == 0
    edit.click(); page.get_by_title('Record shortcut').click(); page.keyboard.press('Control+Shift+q')
    page.get_by_role('button',name='Save',exact=True).click()
    expect(page.get_by_text('Effective value: Ctrl+Shift+Q',exact=True)).to_be_visible()
    edit.click(); page.get_by_role('button',name='Unbind').click();page.get_by_role('button',name='Save',exact=True).click()
    page.get_by_role('button',name='Restore inheritance: Save settings').click()
    expect(page.get_by_text('Effective value: Ctrl+S',exact=True)).to_be_visible()
    assert page.evaluate('patches') == [{'keySave':'Ctrl+Shift+Q'},{'keySave':''},{'keySave':None}]
    print('  real policy panel, per-server scope, revisions and three distinct patches: PASS')


if __name__ == '__main__':
    args=argparse.ArgumentParser();args.add_argument('--channel',default='msedge'); opts=args.parse_args()
    with sync_playwright() as p:
        browser=p.chromium.launch(channel=opts.channel,headless=True)
        print('Offline shortcut walk, Chromium ' + browser.version)
        context=browser.new_context(service_workers='block'); page=context.new_page()
        page.route('**/*',lambda r:r.fulfill(content_type='text/html',body='<!doctype html><meta charset="utf-8">') if r.request.url.startswith(BASE) else r.abort())
        try:
            check_page(page);check_manager(page);check_policy(page)
        finally:
            browser.close()
