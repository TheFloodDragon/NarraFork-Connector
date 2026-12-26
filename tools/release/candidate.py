"""Archived signer implementation; the only current workflow cannot invoke this build."""
import argparse
import hashlib
import os
import platform
import re
import shutil
import ssl
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

from release_policy import (LEGACY_SIGNER_WORKFLOW, ROOT, SOURCE, TARGETS, VERSION, GateError, approved_url, baseline_args,
                            checked, digest, dump, external_tool, load, must, pinned, policy_for, unique)

HERE = Path(__file__).resolve().parent
BINDING = 'crates/connector-app/Cargo.toml'
TRIPLES = {'windows-x64': 'x86_64-pc-windows-msvc', 'windows-arm64': 'aarch64-pc-windows-msvc',
           'android-arm64': 'aarch64-linux-android', 'harmony-arm64': 'aarch64-unknown-linux-ohos'}
NOTICES = 'THIRD-PARTY-NOTICES.txt'
SBOMS = ('sbom.spdx.json', 'sbom.cdx.json')


def run(*args, cwd=ROOT, capture=False, quiet=False):
    p = subprocess.run(list(map(str, args)), cwd=cwd, check=False, stdin=subprocess.DEVNULL,
                       stdout=subprocess.PIPE if capture else subprocess.DEVNULL if quiet else None,
                       stderr=subprocess.STDOUT if capture else subprocess.DEVNULL if quiet else None,
                       timeout=5400)
    must(p.returncode == 0, f'{Path(str(args[0])).name} failed (exit {p.returncode})')
    return (p.stdout or b'').decode('utf-8', 'replace').strip() if capture else None


def parse_apk_verification(text, expected):
    checked(expected)
    fingerprints = re.findall(r'^Signer #(\d+) certificate SHA-256 digest: ([0-9a-fA-F:]+)\s*$', text, re.M)
    must(len(fingerprints) == 1 and fingerprints[0][0] == '1' and fingerprints[0][1].replace(':', '').lower() == expected, 'APK publisher mismatch or ambiguous signers')
    must(re.search(r'^Verified using v(?:2|3(?:\.1)?) scheme \([^\n]*\): true\s*$', text, re.M), 'APK lacks verified APK Signature Scheme v2/v3')
    must(not re.search(r'(?i)CN\s*=\s*Android Debug\b', text), 'Android debug signer forbidden')


def apk_identity(text, version):
    lines = text.splitlines()
    package = next((line for line in lines if line.startswith('package: ')), '')
    must(re.search(r"\bname='dev\.narrafork\.connector'(?: |$)", package) and f"versionName='{version}'" in package, 'wrong Android application id/version')
    must(not any(line.startswith(('application-debuggable', 'application-testOnly')) for line in lines), 'debug/test APK forbidden')
    must([x for x in lines if x.startswith('native-code:')] == ["native-code: 'arm64-v8a'"], 'not an arm64-only APK')


def leaf_der_hash(data):
    # Both PEM chain and one DER certificate are supported. Never trust a claimed text fingerprint.
    m = re.search(b'-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----', data, re.S)
    if m:
        data = ssl.PEM_cert_to_DER_cert(m[0].decode('ascii'))
    else:
        must(data.startswith(b'\x30') and 64 < len(data) <= 65536, 'unrecognized certificate chain export')
    return hashlib.sha256(data).hexdigest()


def hap_identity(file, version):
    import json
    with zipfile.ZipFile(file) as z:
        infos = [i for i in z.infolist() if i.filename == 'module.json']
        must(len(infos) == 1 and 0 < infos[0].file_size <= 1024 * 1024, 'invalid production HAP manifest')
        app = json.loads(z.read(infos[0]), object_pairs_hook=unique)['app']
    must(app['bundleName'] == 'org.narrafork.connector' and app['versionName'] == version, 'signed HAP identity/version differs from candidate')


def nsis_signing_inputs(root, component_policy, records, arch, tier, verify):
    # Tauri timestamps the generated uninstaller and several plugin DLLs at bundle
    # time. Fresh timestamps cannot match independently approved final byte hashes.
    from package_audit import auxiliary_refs
    members = auxiliary_refs(component_policy, arch, tier)
    signed_plugins = {'system.dll', 'startmenu.dll', 'nsdialogs.dll', 'nsis_tauri_utils.dll'}
    required = {m for m in members if m.rsplit('/', 1)[-1].lower() in signed_plugins | {'uninstall.exe'}}
    must(isinstance(records, list) and len(records) == len(required), 'missing separately approved NSIS signing inputs')
    rows, seen, hashes = [], set(), set()
    for rec in records:
        name = rec['member']
        must(name in required and name not in seen, 'wrong tier or duplicate pre-signed NSIS member')
        seen.add(name)
        file = pinned(root, rec)
        raw = checked(rec['unsigned_sha256'])
        leaf = name.rsplit('/', 1)[-1].lower()
        must(file.name.lower() == leaf and raw not in hashes and rec['sha256'] == members[name] and raw != rec['sha256'],
             'pre-signed NSIS file does not match approved member or unsigned input')
        hashes.add(raw)
        verify(file)  # Authenticode publisher/leaf, chain, timestamp, not just SHA.
        rows.append({'leaf':leaf, 'unsigned_sha256':raw, 'sha256':rec['sha256'], 'source':str(file)})
    return {'members':rows}


def runtime_version(value):
    must(isinstance(value, str) and re.fullmatch(r'[0-9]{1,5}(?:\.[0-9]{1,5}){3}', value) and
         tuple(map(int, value.split('.'))) >= (132, 0, 0, 0), 'reviewed standalone runtime below minimum or invalid')
    return value


def make_kit(out, baseline):
    must(out.suffix == '.zip' and not out.exists(), 'new offline output required')
    must(out.name.endswith('-offline.zip') and baseline.name == out.name.removesuffix('-offline.zip') + '-baseline.exe', 'wrong Baseline filename')
    with zipfile.ZipFile(out, 'x', compression=zipfile.ZIP_STORED, allowZip64=False) as z:
        z.write(baseline, arcname=baseline.name)
        z.writestr('SHA256SUMS', f'{digest(baseline)}  {baseline.name}\n')


class Build:
    def __init__(self, target, version, out, temp):
        workflow = f"{os.environ.get('GITHUB_REPOSITORY')}/{LEGACY_SIGNER_WORKFLOW}@{os.environ.get('GITHUB_REF')}"
        must(os.environ.get('GITHUB_WORKFLOW_REF') == workflow and
             os.environ.get('GITHUB_EVENT_NAME') == 'workflow_dispatch' and os.environ.get('GITHUB_REF_PROTECTED') == 'true',
             'historical protected signer workflow required; CI builds cannot sign candidates')
        self.target, self.version = target, version
        self.platform, self.arch = target.split('-')
        self.triple = TRIPLES[target]
        self.root, self.policy = policy_for(target, version)
        self.out = out.resolve()
        self.temp = temp
        self.docs = self.temp / 'inventory'
        self.docs.mkdir()
        self.source = os.environ.get('GITHUB_SHA', '')
        self.run_id = os.environ.get('GITHUB_RUN_ID', '')
        self.attempt = os.environ.get('GITHUB_RUN_ATTEMPT', '')
        must(SOURCE.fullmatch(self.source) and run('git', 'rev-parse', 'HEAD', capture=True) == self.source, 'checkout differs from dispatch commit')
        must(self.run_id.isdecimal() and self.attempt.isdecimal(), 'workflow run/attempt missing')
        import tomllib
        channel = tomllib.loads((ROOT / 'rust-toolchain.toml').read_text(encoding='utf-8'))['toolchain']['channel']
        must(re.fullmatch(r'\d+\.\d+\.\d+', channel) and run('rustc', '--version', capture=True).startswith(f'rustc {channel} '), 'wrong pinned Rust toolchain')
        self.build_id = self.run_id + '.' + self.attempt
        self.signer = self.policy['signer_sha256']
        self.products = {}
        self.sources = {}
        self.locks = {}
        self.notices = self.docs / NOTICES
        self.out.mkdir(parents=True, exist_ok=False)

    def tool(self, key):
        return external_tool(self.policy, key)

    def require_tool_test(self, method, tools):
        # unittest decorators inspect PATH on import. A missing real platform tool is a release failure.
        import unittest
        approved = {name:Path(self.tool(key)) for name, key in tools.items()}
        extra = list(dict.fromkeys(str(path.parent) for path in approved.values()))
        os.environ['PATH'] = os.pathsep.join([*extra, os.environ['PATH']])
        for name, path in approved.items():
            must((shutil.which(name) and Path(shutil.which(name)).resolve() == path), 'platform tool shadowed: ' + name)
        suite = unittest.defaultTestLoader.loadTestsFromName('test_package_audit.AuditTests.' + method)
        result = unittest.TextTestRunner(verbosity=1).run(suite)
        must(result.testsRun == 1 and result.wasSuccessful() and not result.skipped, 'required platform tool integration did not pass')

    def inventory(self, extra=()):
        manifest = 'apps/windows/shell/Cargo.toml' if self.platform == 'windows' else BINDING
        run(sys.executable, HERE / 'inventory.py', '--platform', self.platform, '--source-id', self.source,
            '--build-id', self.build_id, '--version', self.version, '--target', self.triple,
            '--cargo-manifest', manifest, '--out', self.docs, *extra)
        for filename in (NOTICES, *SBOMS):
            path = self.docs / filename
            must(path.is_file() and path.stat().st_size > 0, 'missing inventory/redistribution notices')
            shutil.copyfile(path, self.out / filename)
        import json
        graph = load(self.docs / 'sbom.spdx.json', limit=16 * 1024 * 1024)
        self.input_locks = json.loads(graph['packages'][0]['sourceInfo'])['locksSha256']
        self.check_build_inputs()

    def check_build_inputs(self):
        from release_policy import member
        must(self.input_locks and all(digest(member(ROOT, name)) == checked(sha)
                                     for name, sha in self.input_locks.items()), 'resolved build input changed since inventory')

    def collect(self, channel, filename, form, options, signatures):
        report = self.out / (channel + '-size-report.json')
        run(sys.executable, HERE / 'package_audit.py', '--kind', form, '--artifact', filename, '--output', report,
            '--signing-profile', self.signer, *options, *baseline_args(self.root, self.policy, form))
        audit = load(report)
        actual = digest(filename)
        must(audit['status'] == 'pass' and audit['kind'] == form and audit['sha256'] == actual, 'package audit did not verify these bytes')
        must(audit['components']['notices']['sha256'] == digest(self.notices), 'packaged notices differ from resolved license inventory')
        must(signatures.get('status') == 'verified' and signatures.get('sha256') == actual and signatures.get('cert_sha256') == self.signer, 'no verified signature for these bytes')
        if self.platform == 'windows':
            parts = audit['components']
            signed = signatures if channel == 'standard' else signatures['baseline']
            if channel == 'offline':
                must(signed['sha256'] == parts['baseline']['sha256'] and signed['cert_sha256'] == self.signer,
                     'offline media does not contain the separately signed Baseline')
            roles = ('loader', 'bootstrapper' if channel == 'standard' else 'runtime')
            must(parts['app']['sha256'] == signed['application']['sha256'] and
                 all(parts[role]['sha256'] == self.sources[role]['sha256'] for role in roles),
                 'application or Microsoft components differ from the authenticated inputs')
        # The standalone scanner does not verify signatures. Join its report with independent native-tool verification.
        audit['signature_status'] = 'verified'
        audit['signature'] = signatures
        audit['runtime_accounting'] = {'external_distributions':self.sources,
            'measured_first_start_runtime_download_bytes':None, 'measured_clean_private_install_bytes':None,
            'status':'physical-machine-measurement-required', 'notice':'Embedded/offline container bytes are not download traffic or installed footprint.'}
        dump(report, audit)
        from delivery_sbom import delivery_document
        sbom = self.out / ('offline.spdx.json' if channel == 'offline' else 'primary.spdx.json')
        dump(sbom, delivery_document(filename, self.version, channel, audit, self.out / 'sbom.spdx.json'))
        self.products[channel] = {'file': filename.name, 'bytes': filename.stat().st_size, 'sha256': actual,
                                  'size_report': report.name, 'sbom': sbom.name, 'signature': signatures}

    def authenticode(self, file, cert=None, microsoft=False):
        output = run('powershell.exe', '-NoProfile', '-NonInteractive', '-File', HERE / 'authenticode.ps1',
                     '-Mode', 'Verify', '-File', file, '-ExpectedCert', cert or self.signer,
                     *(['-Microsoft'] if microsoft else []), capture=True)
        import json
        record = json.loads(output.splitlines()[-1])
        must(record.get('status') == 'verified' and record.get('timestamped') is True and record['sha256'] == digest(file)
             and record['cert_sha256'] == (cert or self.signer), 'native signature report does not match')
        return record

    def windows(self):
        must(os.name == 'nt' and platform.machine().lower() in ({'amd64','x86_64'} if self.arch == 'x64' else {'arm64','aarch64'}), 'native Windows runner required (no cross-emulation evidence)')
        shell = ROOT / 'apps/windows/shell'
        cfg = load(shell / 'tauri.conf.json')
        must(cfg['version'] == self.version, 'Tauri application version differs')
        self.locks['windows-shell'] = digest(shell / 'Cargo.lock')
        must(re.fullmatch(r'(?:tauri-cli|cargo-tauri) 2\.13\.0', run('cargo', 'tauri', '--version', capture=True)), 'tauri-cli 2.13.0 required')
        self.require_tool_test('test_real_compiled_nsis_with_7z_stdout', {'7z':'sevenzip','makensis':'makensis'})
        self.inventory()
        inputs = shell / 'release-inputs'
        inputs.mkdir(exist_ok=True)
        shutil.copyfile(self.notices, inputs / NOTICES)
        os.environ['NF_VERIFIED_SIGNTOOL'] = self.tool('signtool')
        os.environ['NF_WINDOWS_CERT_STORE_SHA1'] = self.policy['cert_store_sha1']
        must(re.fullmatch('[0-9a-fA-F]{40}', os.environ['NF_WINDOWS_CERT_STORE_SHA1']), 'invalid certificate store selector')
        os.environ['NF_WINDOWS_TIMESTAMP_URL'] = approved_url(self.policy['timestamp_url'])
        os.environ['NF_EXPECTED_CERT_SHA256'] = self.signer
        from package_audit import BOOT, LOADER, MACHINE, MIB, pe
        names = {'bootstrapper': BOOT, 'runtime': 'MicrosoftEdgeWebView2RuntimeInstaller' + self.arch.upper() + '.exe', 'loader': LOADER}
        refs = {}
        for role, name in names.items():
            d = self.policy[role]
            file = pinned(self.root, d)
            must(file.name == name and d['arch'] == ('any' if role == 'bootstrapper' else self.arch), 'wrong WebView2 distribution kind/architecture')
            source = approved_url(d['source_url'], microsoft=True)
            sig = self.authenticode(file, checked(d['cert_sha256']), microsoft=True)
            with file.open('rb') as src:
                machine = pe(src.read(MIB), file.stat().st_size)
            must(role != 'loader' or machine == MACHINE[self.arch], 'wrong app-local WebView2Loader.dll machine')
            must(role != 'runtime' or machine in (0x14c, MACHINE[self.arch]), 'wrong standalone runtime wrapper machine')
            self.sources[role] = {**sig, 'source_url':source, 'bytes':file.stat().st_size, 'arch':d['arch'], 'name':name}
            if role == 'runtime':
                # Microsoft wrappers may be x86 and have an Edge Update file version instead of the engine version.
                # The pinned redistribution review binds the actual payload architecture and engine version to these bytes.
                self.sources[role]['version'] = runtime_version(d['version'])
            refs[role] = file
            shutil.copyfile(file, inputs / name)
        must(len({s['sha256'] for s in self.sources.values()}) == len(names), 'Microsoft input roles must use distinct files')
        must(cfg['bundle']['windows']['webviewInstallMode'] == {'type': 'skip'} and
             not cfg['bundle']['windows'].get('minimumWebview2Version') and
             cfg['bundle']['windows']['nsis']['installMode'] == 'currentUser', 'unexpected Tauri runtime, updater or elevation mode')
        target_dir = self.temp / 'tauri-target'
        os.environ['CARGO_TARGET_DIR'] = str(target_dir)
        name = f'narrafork-{self.version}-{self.target}'
        standard, baseline = self.out / (name + '-setup.exe'), self.temp / (name + '-baseline.exe')
        app_refs, signatures = {}, {}
        policies = {tier: pinned(self.root, self.policy[key]) for tier, key in
                    [('standard', 'nsis_components'), ('baseline', 'baseline_nsis_components')]}
        for tier, dest in [('standard', standard), ('baseline', baseline)]:
            config = self.temp / (tier + '.json')
            app_ref = self.temp / (tier + '-app.exe')
            os.environ['NF_SIGNED_APP_REFERENCE'] = str(app_ref)
            mapping = self.temp / (tier + '-signing-inputs.json')
            dump(mapping, nsis_signing_inputs(self.root, policies[tier], self.policy['nsis_presigned'][tier],
                                               self.arch, tier, self.authenticode))
            os.environ['NF_PRESIGNED_NSIS_MAP'] = str(mapping)
            windows = {'signCommand': {'cmd': 'powershell.exe', 'args': ['-NoProfile', '-NonInteractive', '-File',
                       str(HERE / 'authenticode.ps1'), '-Mode', 'Sign', '-File', '%1']}}
            if tier == 'baseline':
                windows['nsis'] = {'installerHooks': str(shell / 'installer/baseline.nsh')}
            dump(config, {'bundle': {'windows': windows}})
            opts = ['--config', config, '--target', self.triple, '--bundles', 'nsis']
            if tier == 'standard':
                run('cargo', 'tauri', 'build', *opts, '--', '--locked', cwd=shell)
            else:
                # Re-bundle the same locked native build, not a second application build.
                run('cargo', 'tauri', 'bundle', *opts, cwd=shell)
            installers = list((target_dir / self.triple / 'release/bundle/nsis').glob('*-setup.exe'))
            must(len(installers) == 1, 'expected exactly one freshly built NSIS installer')
            shutil.move(str(installers[0]), dest)
            app_refs[tier] = app_ref
            signatures[tier] = {**self.authenticode(dest), 'application': self.authenticode(app_ref)}
        opts = ['--seven-zip', self.tool('sevenzip'), '--verified-app', app_refs['standard'], '--bootstrapper', refs['bootstrapper'],
                '--loader', refs['loader'], '--nsis-components', pinned(self.root, self.policy['nsis_components'])]
        self.collect('standard', standard, self.target + '-standard', opts, signatures['standard'])
        offline = self.out / (name + '-offline.zip')
        make_kit(offline, baseline)
        cms = run('powershell.exe','-NoProfile','-NonInteractive','-File',HERE/'offline_signature.ps1','-Mode','Sign',
                  '-Archive',offline,'-ExpectedCert',self.signer,capture=True)
        import json
        kit_sig = json.loads(cms.splitlines()[-1])
        kit_sig['manifest'] = offline.name + '.sha256'
        kit_sig['detached_signature'] = offline.name + '.sha256.p7s'
        kit_sig['baseline'] = signatures['baseline']
        self.collect('offline', offline, self.target + '-offline', [*opts, '--standard', standard, '--runtime', refs['runtime'],
                     '--baseline-installer', baseline, '--baseline-app', app_refs['baseline'],
                     '--baseline-nsis-components', pinned(self.root, self.policy['baseline_nsis_components'])], kit_sig)

    def android(self):
        must(os.name == 'posix', 'controlled Linux Android build image required')
        self.require_tool_test('test_real_android_build_tools_zipalign', {'zipalign':'zipalign'})
        android = ROOT / 'apps/android'
        wrapper = android / 'gradlew'
        self.locks['gradle-wrapper'] = digest(android / 'gradle/wrapper/gradle-wrapper.properties')
        gradle_report = self.temp / 'gradle-inventory.json'
        # Inventory resolution is separate from packaging; pass notices only to assemble.
        run('bash', wrapper, '--no-daemon','-I',HERE / 'inventory.gradle',':app:nfReleaseInventory',
            f'-PnfInventoryOutput={gradle_report}',f'-PnfInventorySourceId={self.source}',
            f'-PnfInventoryBuildId={self.build_id}',cwd=android)
        self.inventory(['--gradle-report', gradle_report])
        notices_dir = self.temp / 'notice-input'
        notices_dir.mkdir()
        shutil.copyfile(self.notices, notices_dir / NOTICES)
        run('bash',wrapper,'--no-daemon','-PnfAbis=arm64-v8a',':app:assembleRelease',f'-PnfNoticesDir={notices_dir}',cwd=android)
        unsigned = android / 'app/build/outputs/apk/release/app-release-unsigned.apk'
        zipalign = self.tool('zipalign')
        aligned = self.temp / 'aligned.apk'
        run(zipalign,'-f','-P','16','4',unsigned,aligned)
        apk = self.out / f'narrafork-{self.version}-android-arm64.apk'
        # Site-specific approved HSM/remote signing client. No exportable keystores or secrets in this pipeline.
        signed = self.temp / 'signed.apk'
        run(self.tool('android_sign_client'), 'sign-apk', '--input', aligned, '--output', signed, quiet=True)
        shutil.copyfile(signed, apk)
        verifier = [self.tool('java'),'-jar',self.tool('apksigner_jar')]
        text = run(*verifier,'verify','--verbose','--print-certs','-Werr',apk,capture=True)
        parse_apk_verification(text, self.signer)
        apk_identity(run(self.tool('aapt'),'dump','badging',apk,capture=True), self.version)
        self.collect('apk', apk, self.target, ['--zipalign', zipalign],
                     {'status':'verified','cert_sha256':self.signer,'sha256':digest(apk),'mechanism':'apksigner-v2-or-v3'})

    def harmony(self):
        must(os.name == 'nt', 'commercial HarmonyOS Windows image required')
        project = ROOT / 'apps/harmony'
        app = load(project / 'AppScope/app.json5')['app']
        must(app['bundleName'] == 'org.narrafork.connector' and app['versionName'] == self.version, 'wrong commercial application or version')
        self.inventory()
        rawfile = project / 'entry/src/main/resources/rawfile'
        rawfile.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(self.notices, rawfile / NOTICES)
        os.environ['NF_RELEASE_PROFILE_SHA256'] = checked(self.policy['profile_sha256'])
        os.environ['NF_HARMONY_CERT_SHA256'] = self.signer
        run('powershell.exe','-NoProfile','-NonInteractive','-File',project / 'scripts/build-hap.ps1','-Mode','Signed')
        hap = self.out / f'narrafork-{self.version}-harmony-arm64.hap'
        shutil.copyfile(project / 'build/artifacts/entry-release-arm64-signed.hap', hap)
        hap_identity(hap, self.version)
        cert, profile = self.temp / 'release.cer', self.temp / 'release.p7b'
        verifier = [self.tool('java'), '-jar', self.tool('hap_sign_tool')]
        run(*verifier,'verify-app','-inFile',hap,'-outCertchain',cert,'-outProfile',profile,quiet=True)
        run(*verifier,'verify-profile','-inFile',profile,'-outFile',self.temp/'profile.json',quiet=True)
        must(0 < cert.stat().st_size <= 1024 * 1024 and leaf_der_hash(cert.read_bytes()) == self.signer, 'commercial HAP publisher mismatch')
        must(digest(profile) == self.policy['profile_sha256'], 'commercial release profile differs from independent approval')
        self.collect('hap', hap, self.target, [], {'status':'verified','cert_sha256':self.signer,'sha256':digest(hap),
            'mechanism':'commercial-sdk-verify-app-and-profile','profile_sha256':digest(profile)})

    def execute(self):
        getattr(self, self.platform)()
        self.check_build_inputs()
        self.locks['rust-workspace'] = digest(ROOT / 'Cargo.lock')
        self.locks['rust-toolchain'] = digest(ROOT / 'rust-toolchain.toml')
        report = {'schema':1, 'stage':'signed-candidate-not-accepted', 'target':self.target, 'version':self.version,
                  'source_sha':self.source, 'repository':os.environ['GITHUB_REPOSITORY'],'ref':os.environ['GITHUB_REF'],
                  'workflow':os.environ['GITHUB_WORKFLOW_REF'], 'run_id':self.run_id, 'run_attempt':self.attempt,
                  'rust_target':self.triple,'locks':self.locks,'approved_policy_sha256':os.environ['NF_POLICY_SHA256'],
                  'signer_sha256':self.signer,'artifacts':self.products,'external_sources':self.sources}
        dump(self.out / 'candidate.json', report)
        expected = {'candidate.json', NOTICES, *SBOMS}
        for channel, item in self.products.items():
            expected.update((item['file'], item['size_report'], item['sbom']))
            if channel == 'offline':
                expected.update((item['signature']['manifest'], item['signature']['detached_signature']))
        files = sorted(self.out.iterdir())
        must({x.name for x in files} == expected and all(x.is_file() and not x.is_symlink() for x in files), 'unexpected candidate output')
        (self.out / 'SHA256SUMS').write_text(''.join(f'{digest(x)}  {x.name}\n' for x in files), encoding='ascii', newline='\n')


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--target', choices=TARGETS, required=True)
    p.add_argument('--version', required=True)
    p.add_argument('--out', type=Path, required=True, help='new output directory; never reuse candidates')
    a = p.parse_args()
    try:
        must(VERSION.fullmatch(a.version), 'invalid candidate version')
        with tempfile.TemporaryDirectory(prefix='nf-candidate-') as td:
            Build(a.target, a.version, a.out, Path(td)).execute()
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as e:
        print(f'BLOCKED: {e}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
