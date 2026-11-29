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
            check(not re.search(r"registerJavaScriptProxy|javaScriptProxy\s*\(|runJavaScript(?:Ext)?\s*\(|deleteAllData\s*\(|clearAllCookies\s*\(|\bWeb\s*\(", source), f'production has unqualified browser access: {p.name}')
    if probe:
        check(not manifest.get('requestPermissions'), 'diagnostic must stay offline')
        check(app['multiAppMode']['maxCount'] == 1 and app['multiAppMode']['multiAppModeType'] == 'appClone', 'expected one user-managed clone')
        check((resources / 'rawfile/probe.html').is_file() and (resources / 'rawfile/persistent_probe.html').is_file(), 'missing synthetic fixtures')
    else:
        check('multiAppMode' not in app, 'production must not enable probe clone')
        check(not list(resources.glob('rawfile/*probe*')), 'probe content inside release resources')
        check(not list(code.rglob('*Probe*.ets')), 'probe page inside release module')
        check((root / 'entry/src/main/cpp/types/libnf_host/Index.d.ts').is_file(), 'unresolved native type package')
    print(f'{bundle}: {len(pages)} registered page(s), {imports} local imports resolved; source only')

if __name__ == '__main__':
    project(ROOT, 'org.narrafork.connector', False)
    project(ROOT / 'probe', 'org.narrafork.connector.m0probe', True)
