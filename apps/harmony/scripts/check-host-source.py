"""Static release wiring checks; does not compile ArkTS, access devices or execute any JavaScript."""
import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

def config(file):
    return json.loads(file.read_text(encoding='utf-8-sig'))

def check(condition, message):
    if not condition:
        raise SystemExit(message)

def project(root, bundle, probe):
    app = config(root / 'AppScope/app.json5')['app']
    manifest = config(root / 'entry/src/main/module.json5')['module']
    pages = config(root / 'entry/src/main/resources/base/profile/main_pages.json')['src']
    resources = root / 'entry/src/main/resources'
    code = root / 'entry/src/main/ets'
    check(app['bundleName'] == bundle, 'wrong application identity')
    check(all((code / (page + '.ets')).is_file() for page in pages), 'unresolved page')
    check(len(manifest['abilities']) == 1 and manifest['abilities'][0]['launchType'] == 'singleton', 'one controller per app environment required')
    imports = 0
    for p in sorted([*code.rglob('*.ets'), *code.rglob('*.ts')]):
        source = p.read_text(encoding='utf-8-sig')
        for path in re.findall(r"from\s+['\"](\.[^'\"]+)['\"]", source):
            target = p.parent / path
            check(any(target.with_suffix(s).is_file() for s in ('.ets', '.ts')), f'{p.name}: unresolved {path}')
            imports += 1
        if not probe:
            rel = p.relative_to(code).as_posix()
            if rel == 'pages/ManagementPage.ets':
                check(source.count("import { webview } from '@kit.ArkWeb'") == 1 and source.count('Web({') == 1,
                      'management Web must stay in the isolated production component')
                check("$rawfile('ui/index.html')" in source and 'onControllerAttached' in source and
                      'registerJavaScriptProxy' in source and 'MANAGEMENT_ORIGIN' in source and
                      "'NFMobileTransport', ['postMessage'], [], MANAGEMENT_PERMISSION" in source and
                      "deleteJavaScriptRegister('NFMobileTransport')" in source and '.blockNetwork(true)' in source and
                      'controller.getLastJavascriptProxyCallingFrameUrl()' in source and
                      source.count('controller.runJavaScript(') == 1 and 'controller.runJavaScript(script)' in source,
                      'management component must attach a local page and gated proxy only')
                check('onOverrideUrlLoading' in source and 'onPageEnd' in source and
                      "request.getRequestUrl() !== MANAGEMENT_ORIGIN" in source and
                      'visibilityChanged' in source and 'unmountManager' in source and
                      'onRegisterBack' in source and 'onBackHome' in source and 'bridge.requestBack' in source,
                      'management component must check origin, close on lock and forward native back')
            elif rel == 'host/ManagementBridge.ts':
                check("resource://rawfile/ui/index.html" in source and "scheme: 'resource'" in source and
                      "host: 'rawfile'" in source and "path: '/ui/index.html'" in source and
                      'registerJavaScriptProxy' not in source and source.count('this.controller.runJavaScript(') == 2 and
                      'this.controller.getLastJavascriptProxyCallingFrameUrl() !== MANAGEMENT_ORIGIN' in source and
                      'this.controller.getUrl() !== MANAGEMENT_ORIGIN' in source and
                      source.count('this.controller.getUrl() === MANAGEMENT_ORIGIN') >= 1 and
                      'MANAGEMENT_BACK_SCRIPT' in source and "finish(handled === 'true'" in source and
                      'await this.reply(' in source and 'navigationPending' in source and
                      "this.getCore() !== originalCore" in source and 'this.isVisible()' in source,
                      'management proxy must pin origin/permission and check document, lock, back and host lifetime')
                check('nfHost' not in source and 'callNative' not in source and not re.search(r"\b(?:core|this\.core)\.(?:call|callNative)\s*\(", source) and
                      'case \'mobile.navigate\':' in source and "throw new Error('operationNotAllowed')" in source,
                      'management bridge must expose typed allowlisted operations only')
            else:
                check(not re.search(r"@kit\.ArkWeb|registerJavaScriptProxy|javaScriptProxy\s*\(|runJavaScript(?:Ext)?\s*\(|deleteAllData\s*\(|clearAllCookies\s*\(|\bWeb\s*\(", source),
                      f'production has browser access outside management component: {p.name}')
    if probe:
        check(not manifest.get('requestPermissions'), 'diagnostic must stay offline')
        check(app['multiAppMode']['maxCount'] == 1 and app['multiAppMode']['multiAppModeType'] == 'appClone', 'expected one user-managed clone')
        check((resources / 'rawfile/probe.html').is_file() and (resources / 'rawfile/persistent_probe.html').is_file(), 'missing synthetic fixtures')
    else:
        check('multiAppMode' not in app, 'production must not enable probe clone')
        check(not list(resources.glob('rawfile/*probe*')), 'probe content inside release resources')
        check(not list(code.rglob('*Probe*.ets')), 'probe page inside release module')
        check((root / 'entry/src/main/cpp/types/libnf_host/Index.d.ts').is_file(), 'unresolved native type package')
        build = config(root / 'build-profile.json5')
        sdk = build['app']['products'][0]['compileSdkVersion']
        try:
            sdk_api = int(str(sdk).split('.')[0])
        except (TypeError, ValueError):
            sdk_api = 0
        check(sdk_api >= 12, 'management proxy URL permission requires Harmony SDK API 12 or later')
        index = (code / 'pages/Index.ets').read_text(encoding='utf-8-sig')
        bridge = (code / 'host/ManagementBridge.ts').read_text(encoding='utf-8-sig')
        check("import { ManagementPage } from './ManagementPage'" in index and "@State private screen: string = 'management'" in index and
              'ManagementPage({' in index and 'onFallback:' in index and 'onRegisterBack:' in index and
              "if (page === 'home')" in index and 'returnToManagement' in index,
              'Apps management must support native home and source-aware back navigation')
        check("request.page === 'home'" in bridge and "requireArgs(request, ['page']);" in bridge and
              'window.NFMobileBack' in bridge,
              'management route must return home without a server ID and honor shared back handling')
        web_index = (ROOT.parent.parent / 'apps/ui/index.html').read_text(encoding='utf-8-sig')
        check("frame-src 'none'" in web_index and "default-src 'none'" in web_index and 'src=\"mobile-host.js\"' in web_index,
              'shared management document must disable frames and load its local bridge bootstrap')
    print(f'{bundle}: {len(pages)} registered page(s), {imports} local imports resolved; source only')

if __name__ == '__main__':
    project(ROOT, 'org.narrafork.connector', False)
    project(ROOT / 'probe', 'org.narrafork.connector.m0probe', True)
