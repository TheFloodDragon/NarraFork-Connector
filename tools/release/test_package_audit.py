"""Inert container/PE/ELF fixtures. No artifact code or signer is run."""
import contextlib
import hashlib
import io
import json
import os
import shutil
import stat
import struct
import sys
import tempfile
import unittest
import warnings
import zipfile
import zlib
from pathlib import Path
from unittest import mock

try:
    from . import package_audit as a
except ImportError:
    import package_audit as a

NOTICE = b'Fixture components and their licenses.\n'
NOTICE_H = 'resources/rawfile/'+a.NOTICE
NOTICE_A = 'assets/licenses/'+a.NOTICE
MOD = b'{"app":{"bundleName":"org.narrafork.connector"},"module":{"type":"entry"}}'
ABC = b'PANDA\0\0\0' + bytes(56)


def elf(align=16384, arch=183):
    ident = b'\x7fELF\x02\x01\x01'+bytes(9)
    return (ident + struct.pack('<HHIQQQI6H', 3, arch, 1, 0, 64, 0, 0, 64, 56, 1, 64, 0, 0)
            + struct.pack('<II6Q', 1, 5, 0, 0, 0, 120, 120, align))


def pe(arch='x64', marker=1):
    m = {'x86': 0x14c, **a.MACHINE}[arch]
    data = bytearray(1024)
    off, opt = 128, 224 if arch == 'x86' else 240
    data[:2] = b'MZ'
    struct.pack_into('<I', data, 60, off)
    struct.pack_into('<4sHHIIIHH', data, off, b'PE\0\0', m, 1, 0, 0, 0, opt, 2)
    struct.pack_into('<H', data, off+24, 0x10b if arch == 'x86' else 0x20b)
    struct.pack_into('<II', data, off+24+opt+16, 512, 512)
    data[-1] = marker
    return bytes(data)


def nsis(cert=False):
    header = struct.pack('<I16sII', 0, b'\xef\xbe\xad\xdeNullsoftInst', 128, 32)
    data = bytearray(pe('x86')) + header + bytes(4)
    if cert:
        p = 128+24+96
        struct.pack_into('<I', data, p-4, 16)
        struct.pack_into('<II', data, p+32, len(data), 16)
        data.extend(struct.pack('<IHH8s', 16, 0x200, 2, b'inert!!!'))
    return bytes(data)


def manifest(package='dev.narrafork.connector', debug=False):
    strings = ['manifest', 'package', package, 'application', 'debuggable']
    raw, offsets = bytearray(), []
    for s in strings:
        offsets.append(len(raw))
        raw.extend(bytes((len(s), len(s))) + s.encode() + bytes(1))
    raw += bytes(-len(raw) % 4)
    start = 28 + len(strings)*4
    pool = (struct.pack('<HHI5I', 1, 28, start+len(raw), len(strings), 0, 0x100, start, 0)
            + struct.pack('<5I', *offsets) + raw)
    none = 0xffffffff
    def node(kind, tag, attrs=()):
        body = struct.pack('<II', none, tag)
        if kind == 0x102:
            body += struct.pack('<6H', 20, 20, len(attrs), 0, 0, 0)
            for key, typ, val in attrs:
                body += struct.pack('<IIIHBBI', none, key, none, 8, 0, typ, val)
        return struct.pack('<HHIII', kind, 16, 16+len(body), 1, none) + body
    body = pool + node(0x102, 0, [(1, 3, 2)]) + node(0x102, 3, [(4, 0x12, 0xffffffff)] if debug else [])
    body += node(0x103, 3) + node(0x103, 0)
    return struct.pack('<HHI', 3, 8, len(body)+8) + body


def dex():
    data = bytearray(112)
    data[:8] = b'dex\n035\0'
    struct.pack_into('<III', data, 32, len(data), 112, 0x12345678)
    data[12:32] = hashlib.sha1(data[32:]).digest()
    struct.pack_into('<I', data, 8, zlib.adler32(data[12:]))
    return bytes(data)


def archive(entries, align=False, compression=zipfile.ZIP_STORED):
    entries = entries.items() if isinstance(entries, dict) else entries
    out = io.BytesIO()
    with warnings.catch_warnings(), zipfile.ZipFile(out, 'w', compression=compression) as z:
        warnings.simplefilter('ignore', UserWarning)
        for name, data in entries:
            info = name if isinstance(name, zipfile.ZipInfo) else zipfile.ZipInfo(name)
            info.compress_type = compression
            if align and info.filename.endswith('.so'):
                pad = -(out.tell()+30+len(info.filename)) % 16384
                if pad:
                    if pad < 6:
                        pad += 16384
                    info.extra = struct.pack('<HHH', 0xd935, pad-4, 16384)+bytes(pad-6)
            z.writestr(info, data)
    return out.getvalue()


def apk(override=None, **kw):
    rows = {'AndroidManifest.xml': manifest(), NOTICE_A: NOTICE, 'classes.dex': dex(),
            **{'lib/arm64-v8a/'+name: elf() for name in sorted(a.APK_LIBS)}}
    rows.update(override or {})
    return archive([(k, v) for k, v in rows.items() if v is not None], **{'align': True, **kw})


def hap(override=None, nested=False):
    inner = {'ets/modules.abc': ABC, 'libs/arm64-v8a/libnf_host.so': elf(4096)}
    rows = {'module.json': MOD, NOTICE_H: NOTICE, **({'modules.zip': archive(inner)} if nested else inner)}
    rows.update(override or {})
    return archive([(k, v) for k, v in rows.items() if v is not None])


def sha(data):
    return hashlib.sha256(data).hexdigest()


class AuditTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def write(self, name, data):
        p = self.root/name
        p.write_bytes(data)
        return p

    def cli(self, kind, path, *opts, success=True):
        dest = self.root/'result.json'
        with contextlib.redirect_stderr(io.StringIO()):
            code = a.main(['--kind', kind, '--artifact', str(path), '--output', str(dest), *map(str, opts)])
        result = json.loads(dest.read_text(encoding='utf-8'))
        self.assertEqual(code, int(not success), result)
        self.assertEqual(result['status'], 'pass' if success else 'fail')
        self.assertEqual(result['signature_status'], 'not_checked')
        return result

    def android(self, data, success=True):
        with mock.patch.object(a, 'bounded_tool', return_value=b'') as runner:
            report = self.cli('android-arm64', self.write('app.apk', data), '--zipalign', sys.executable, success=success)
        if success:
            self.assertEqual(runner.call_args.args[0][1:], ['-c', '-P', '16', '4', str(self.root/'app.apk')])
        return report

    def harmony(self, data, success=True):
        return self.cli('harmony-arm64', self.write('entry.hap', data), success=success)

    def test_mobile_content_reports_are_measured(self):
        data = apk()
        result = self.android(data)
        self.assertEqual((result['bytes'], result['sha256']), (len(data), sha(data)))
        self.assertEqual(result['components']['notices']['sha256'], sha(NOTICE))
        self.assertEqual(result['components']['libnf_connector_jni.so']['load_alignments'], [16384])
        self.assertEqual(result['components']['manifest']['application_id'], 'dev.narrafork.connector')
        for nested in (False, True):
            with self.subTest(nested=nested):
                result = self.harmony(hap(nested=nested))
                self.assertEqual(result['components']['notices']['sha256'], sha(NOTICE))
                self.assertEqual(result['components']['libnf_host.so']['machine'], 'AArch64')
                self.assertEqual(result['top10'], a.top(result['top10']))

    def test_android_accepts_only_the_exact_local_manager_asset_inventory(self):
        source = Path(__file__).resolve().parents[2]/'apps/ui'
        rows = {name: (source/name.removeprefix('assets/ui/')).read_bytes() for name in a.ANDROID_MANAGER_UI}
        result = self.android(apk(rows))
        self.assertEqual(result['entry_count'], len(a.ANDROID_MANAGER_UI) + 5)
        for name in ('assets/ui/unreviewed.js', 'assets/ui/icons/extra.svg', 'assets/not-ui/index.html'):
            with self.subTest(name=name):
                self.android(apk({name: b'unreviewed'}), False)

    def test_manager_rejects_partial_or_modified_privileged_content(self):
        source = Path(__file__).resolve().parents[2] / 'apps/ui'
        for check, package, prefix in [(self.android, apk, 'assets/ui/'), (self.harmony, hap, 'resources/rawfile/ui/')]:
            rows = {prefix + name: (source / name).read_bytes() for name in a.MANAGER_UI_FILES}
            for file in ('icons/server.svg', 'mobile-host.js', 'index.html'):
                key = prefix + file
                self.assertIn('mismatch', check(package({**rows, key: rows[key] + b' '}), False)['error'])
            self.assertIn('incomplete', check(package({**rows, prefix + 'model.js': None}), False)['error'])

    def test_wrong_android_arch_alignment_release_identity_or_missing_bridge(self):
        n = 'lib/arm64-v8a/libnf_connector_jni.so'
        for change in ({n: elf(16384, 62)}, {n: elf(4096)}, {n: pe()}, {n: None}, {NOTICE_A: None},
                       {'lib/x86_64/libfoo.so': elf()}, {'AndroidManifest.xml': manifest(debug=True)},
                       {'AndroidManifest.xml': manifest('dev.narrafork.probe.android')}, {'classes.dex': b'dex\nnotcode'}):
            with self.subTest(key=list(change)):
                self.android(apk(change), False)
        self.assertIn('aligned', self.android(apk(align=False), False)['error'])

    def test_zipalign_failure_blocks_otherwise_valid_apk(self):
        with mock.patch.object(a, 'bounded_tool', side_effect=a.AuditError('zipalign: exit 1')):
            self.cli('android-arm64', self.write('app.apk', apk()), '--zipalign', sys.executable, success=False)

    def test_wrong_hap_abi_or_structure(self):
        for change in ({'libs/arm64-v8a/libnf_host.so': elf(4096, 62)}, {'libs/x86/libnf_host.so': elf()},
                       {'ets/modules.abc': None}, {NOTICE_H: None}, {'module.json': MOD.replace(b'connector', b'probe')},
                       {'module.json': MOD.replace(b'"type"', b'"debug":true,"type"')},
                       {'modules.zip': archive({'modules.zip': archive({'x':b''})})},
                       {'modules.zip': archive({'ets/modules.abc': ABC})}, {'modules.zip': archive({'entry.hap': hap()})}):
            with self.subTest(key=list(change)):
                self.harmony(hap(change), False)

    def test_reject_embedded_debug_and_key_containers(self):
        lib = bytearray(elf())
        names = b'\0.shstrtab\0.debug_info\0'
        off = len(lib)
        lib.extend(bytes(64*3)+names)
        struct.pack_into('<Q', lib, 40, off)
        struct.pack_into('<HHH', lib, 58, 64, 3, 1)
        struct.pack_into('<II', lib, off+64, 1, 3)
        struct.pack_into('<QQ', lib, off+64+24, off+64*3, len(names))
        struct.pack_into('<I', lib, off+128, names.index(b'.debug_info'))
        self.android(apk({'lib/arm64-v8a/libnf_connector_jni.so': lib}), False)
        self.android(apk({'lib/arm64-v8a/libnf_connector_jni.so': elf()+b'libjvm.so\0'}), False)
        for key in (b'\x30\x06\x02\x01\x00\x02\x01\x01', b'\xfe\xed\xfe\xedfixture'):
            with self.assertRaisesRegex(a.AuditError, 'private key'):
                a.forbidden_bytes(key, 'resources')
        self.android(apk({'META-INF/androidx.webkit_webkit.version':b'not version metadata'}), False)
        self.harmony(hap({'resources/base/media/connector_icon.svg': b'<svg><script/></svg>'}), False)

    def test_harmony_accepts_only_the_exact_local_manager_asset_manifest(self):
        source = Path(__file__).resolve().parents[2]/'apps/ui'
        rows = {name: (source/name.removeprefix('resources/rawfile/ui/')).read_bytes() for name in a.HARMONY_MANAGER_UI}
        result = self.harmony(hap(rows))
        self.assertEqual(result['entry_count'], len(a.HARMONY_MANAGER_UI) + 4)
        for name in ('resources/rawfile/ui/unreviewed.js', 'resources/rawfile/ui/icons/extra.svg',
                     'resources/rawfile/THIRD-PARTY-NOTICES.txt.bak'):
            with self.subTest(name=name):
                self.harmony(hap({name: b'unreviewed'}), False)

    def test_hidden_keys_sdk_server_runtime_and_renamed_archives(self):
        for name, data in [('server/main.js', b'not a server'), ('resources/rawfile/shell/index.html', b'shell'),
                           ('resources/rawfile/ui/unreviewed.js', b'not an approved UI asset'),
                           ('resources/base/media/executor.png', b'no'), ('test/service', b'no'), ('libs/arm64-v8a/libnode.so', elf()),
                           ('assets/id_rsa', b'text'), (NOTICE_H, b'-----BEGIN PRIVATE KEY-----\nfixture'),
                           ('resources.index', archive({'x': b'x'})), ('resources/base/media/asset.png', a.PNG+archive({'x': b'x'})),
                           ('other.zip', archive({'x': b'x'}))]:
            with self.subTest(name=name):
                self.harmony(hap({name: data}), False)

    def test_paths_flat_and_parent_collisions(self):
        names = ('../x', '/absolute', 'X:/x', r'\path\name', 'a/../x', 'a//x', 'a/./x', 'a/b. ', 'a:b',
                 'AUX.dll', 'CON', 'nul.txt', 'a/\u202ex', 'a/\x00b', 'a/'*19+'x', 'a/?', 'a/\uff0eb')
        for name in names:
            with self.subTest(name=name), self.assertRaises(a.AuditError):
                a.safe_path(name)
        for left, right in [('a/B.txt','A/c'), ('a/B.txt', 'a/b.TXT'), ('a', 'a/file'), ('a/file', 'a'), ('x', 'x')]:
            with self.subTest(left=left, right=right), self.assertRaises(a.AuditError):
                a.zip_layout(io.BytesIO(archive([(left, b''), (right, b'')])), a.Budget(100), None)
        self.harmony(hap({'../x': b''}), False)

    def test_links_encryption_and_disguised_zip(self):
        for kind in (stat.S_IFLNK, stat.S_IFCHR, stat.S_IFIFO):
            i = zipfile.ZipInfo('x')
            i.create_system, i.external_attr = 3, (kind|0o600)<<16
            with self.assertRaisesRegex(a.AuditError, 'file type'):
                a.zip_layout(io.BytesIO(archive([(i,b'elsewhere')])), a.Budget(1024), None)
        z = bytearray(archive({'x':b'a'}))
        central = z.index(b'PK\x01\x02')
        struct.pack_into('<H', z, 6, 1)
        struct.pack_into('<H', z, central+8, 1)
        with self.assertRaisesRegex(a.AuditError, 'flags'):
            a.zip_layout(io.BytesIO(z), a.Budget(100), None)
        for raw in (b'not an archive', hap()+b'x', b'PK'+hap(), archive({'app.apk': apk()})):
            self.harmony(raw, False)

    def test_declared_caps_counts_and_deflate_actual_bytes(self):
        raw = archive({'x':b'123', 'y':b'45'}, compression=zipfile.ZIP_DEFLATED)
        with self.assertRaisesRegex(a.AuditError, 'expanded'):
            a.zip_layout(io.BytesIO(raw), a.Budget(4), None)
        with mock.patch.object(a, 'MAX_ENTRIES', 1), self.assertRaisesRegex(a.AuditError, 'entry limit'):
            a.zip_layout(io.BytesIO(raw), a.Budget(100), None)
        with mock.patch.object(a, 'MAX_RATIO', 3), self.assertRaisesRegex(a.AuditError, 'ratio'):
            a.zip_layout(io.BytesIO(archive({'x': bytes(4096)}, compression=zipfile.ZIP_DEFLATED)), a.Budget(5000), None)
        raw = bytearray(archive({'x':b'abcd'}, compression=zipfile.ZIP_DEFLATED))
        central = raw.index(b'PK\x01\x02')
        struct.pack_into('<I', raw, 22, 1)
        struct.pack_into('<I', raw, central+24, 1)
        src = io.BytesIO(raw)
        _, _, offset, info = a.zip_layout(src, a.Budget(5), None)[0]
        with self.assertRaisesRegex(a.AuditError, 'inflated'):
            list(a.zip_stream(src, offset, info))

    def test_budget_boundary_and_baseline_identity(self):
        base = dict(schema_version=1, status='pass', kind='windows-x64-standard', signing_profile='production', sha256='0'*64,
                    bytes=10*a.MIB)
        report = dict(kind=base['kind'], signing_profile='production', target_bytes=12*a.MIB, limit_bytes=20*a.MIB)
        prior = self.write('previous.json', json.dumps(base).encode())
        for size in (11*a.MIB, 10*a.MIB+1):
            a.budget_gate(dict(report, bytes=size), prior, None)
        with self.assertRaisesRegex(a.AuditError, 'growth'):
            a.budget_gate(dict(report, bytes=11*a.MIB+1), prior, None)
        a.budget_gate(dict(report, bytes=11*a.MIB+1), prior, 'new native feature')
        with self.assertRaisesRegex(a.AuditError, 'above size target'):
            a.budget_gate(dict(report, bytes=13*a.MIB), None, ' ')
        with self.assertRaisesRegex(a.AuditError, 'hard release limit'):
            a.budget_gate(dict(report, bytes=20*a.MIB+1), None, 'cannot waive cap')
        for prop in ({'kind':'windows-arm64-standard'}, {'signing_profile':'test'}, {'status':'fail'}):
            wrong = self.write('wrong.json', json.dumps({**base, **prop}).encode())
            with self.assertRaisesRegex(a.AuditError, 'same platform'):
                a.budget_gate(dict(report, bytes=100), wrong, None)

    def windows_fixture(self, arch='x64', extra=None, omit=None, changed=None, attr=None, baseline_changes=None):
        app = self.write('app.exe', pe(arch, 2))
        boot = self.write(a.BOOT, pe('x86', 3))
        standard = self.write('connector-'+arch+'-setup.exe', nsis(cert=True))
        loader = self.write(a.LOADER, pe(arch, 8))
        files = {a.APP: app.read_bytes(), a.LOADER: loader.read_bytes(), '$PLUGINSDIR/'+a.BOOT: boot.read_bytes(), a.NOTICE: NOTICE, **(extra or {})}
        if omit:
            del files[omit]
        files.update(changed or {})
        rt_name = 'MicrosoftEdgeWebView2RuntimeInstaller'+arch.upper()+'.exe'
        base_files = {k:v for k,v in files.items() if k != '$PLUGINSDIR/'+a.BOOT}
        base_files['$PLUGINSDIR/'+rt_name] = pe('x86', 4)
        for name, value in (baseline_changes or {}).items():
            if value is None:
                del base_files[name]
            else:
                base_files[name] = value
        def seven(args, cwd, cap, timeout=60, sink=None):
            self.assertIn('-tNsis', args)
            self.assertIn('-spd', args)
            view = Path(args[args.index('--')+1])
            self.assertEqual(view.parent, Path(cwd))
            self.assertEqual(view.read_bytes(), nsis(cert=True)[:-16])
            members = base_files if view.name == 'baseline-nsis.exe' else files
            if args[1] == 'l':
                rows = ['Type = Nsis', '----------']
                for name, data in members.items():
                    rows.extend(['Path = '+name, 'Size = '+str(len(data)), 'Attributes = '+(attr or 'A'), ''])
                return '\n'.join(rows).encode()
            self.assertEqual(args[1:3], ['x', '-so'])
            data = members[args[-1]]
            if sink:
                sink(data)
                return b''
            return data
        opts = ['--seven-zip', sys.executable, '--bootstrapper', boot, '--verified-app', app, '--loader', loader]
        return standard, opts, seven

    def test_windows_x86_stub_is_not_the_app_x64_or_arm64(self):
        for arch in ('x64', 'arm64'):
            standard, opts, seven = self.windows_fixture(arch)
            with self.subTest(arch=arch), mock.patch.object(a, 'bounded_tool', side_effect=seven):
                r = self.cli('windows-'+arch+'-standard', standard, *opts)
                self.assertEqual((r['nsis_stub_machine'], r['components']['app']['machine']), ('x86', arch))
                self.assertEqual(r['components']['bootstrapper']['sha256'], sha(pe('x86', 3)))
                self.assertEqual(r['components']['notices']['sha256'], sha(NOTICE))
                self.assertEqual(r['target_bytes'], 12*a.MIB)
                self.assertEqual(r['limit_bytes'], 20*a.MIB)
            for change in (dict(changed={a.APP:pe('x86')}), dict(changed={a.APP:pe(arch, 100)}),
                           dict(omit='$PLUGINSDIR/'+a.BOOT), dict(changed={'$PLUGINSDIR/'+a.BOOT:pe('x86', 9)}),
                           dict(extra={'MicrosoftEdgeWebView2RuntimeInstallerX64.exe':pe()}), dict(attr='A L'),
                           dict(extra={'$INSTDIR/'+a.APP:pe(arch, 2)}), dict(extra={'../'+a.APP:pe()}),
                           dict(changed={a.NOTICE:b'-----BEGIN RSA PRIVATE KEY-----'})):
                p, opts, seven = self.windows_fixture(arch, **change)
                with self.subTest(arch=arch, case=list(change)), mock.patch.object(a, 'bounded_tool', side_effect=seven):
                    self.cli('windows-'+arch+'-standard', p, *opts, success=False)

    def test_only_approved_exact_nsis_auxiliary_bytes(self):
        aux = '$PLUGINSDIR/nsis_tauri_utils.dll'
        payload = pe('x86', 10)
        p, opts, seven = self.windows_fixture(extra={aux:payload})
        with mock.patch.object(a, 'bounded_tool', side_effect=seven):
            self.cli('windows-x64-standard', p, *opts, success=False)
            for name, digest, ok in ((aux, sha(payload), True), (aux, '0'*64, False), (a.APP, sha(payload), False),
                                     ('$PLUGINSDIR/Server.dll', sha(payload), False), ('uninstall.exe', sha(payload), False)):
                policy = self.write('policy.json', json.dumps(dict(schema_version=1, kind='windows-x64-standard', members={name:digest})).encode())
                self.cli('windows-x64-standard', p, *opts, '--nsis-components', policy, success=ok)
        bmp = '$PLUGINSDIR/modern-wizard.bmp'
        pixels = b'BM'+struct.pack('<III', 58, 0, 54)+bytes(44)
        p, opts, seven = self.windows_fixture(extra={bmp:pixels})
        policy = self.write('bitmap.json', json.dumps(dict(schema_version=1, kind='windows-x64-standard', members={bmp:sha(pixels)})).encode())
        with mock.patch.object(a, 'bounded_tool', side_effect=seven):
            self.cli('windows-x64-standard', p, *opts, success=False)
            self.cli('windows-x64-standard', p, *opts, '--nsis-components', policy)

    def test_arbitrary_pe_zip_and_unlisted_nsis_tail_are_not_installers(self):
        p, opts, _ = self.windows_fixture()
        for raw in (pe(), archive({'Windows.exe':pe()}), nsis()+b'unlisted', nsis(cert=True)+b'extra'):
            with mock.patch.object(a, 'bounded_tool', side_effect=AssertionError('unexpected 7z call')):
                self.cli('windows-x64-standard', self.write(p.name, raw), *opts, success=False)

    def test_offline_exact_references_manifest_and_dynamic_cap(self):
        for arch in ('x64', 'arm64'):
            p, opts, seven = self.windows_fixture(arch)
            rt = self.write('MicrosoftEdgeWebView2RuntimeInstaller'+arch.upper()+'.exe', pe('x86', 4))
            entry = self.write('connector-'+arch+'-baseline.exe', nsis(cert=True))
            opts += ['--standard', p, '--runtime', rt, '--baseline-app', self.root/'app.exe', '--baseline-installer', entry]
            sums = f'{sha(entry.read_bytes())}  {entry.name}\r\n'.encode()
            rows = {entry.name:entry.read_bytes(), a.SUMS:sums}
            def run(rows, ok):
                return self.cli('windows-'+arch+'-offline', self.write('connector-'+arch+'-offline.zip', archive(rows)), *opts, success=ok)
            with self.subTest(arch=arch), mock.patch.object(a, 'bounded_tool', side_effect=seven):
                r = run(rows, True)
                self.assertEqual(r['limit_bytes'], p.stat().st_size+rt.stat().st_size+5*a.MIB)
                self.assertEqual(r['components']['runtime']['sha256'], sha(rt.read_bytes()))
                self.assertEqual(r['components']['loader']['machine'], arch)
                self.assertNotIn('bootstrapper', r['components'])
                self.assertEqual(r['components']['notices']['sha256'], sha(NOTICE))
                self.assertEqual(r['nested_baseline']['nsis_stub_machine'], 'x86')
                for changes in ({a.SUMS:b'junk'}, {a.SUMS:sums+sums}, {rt.name:pe('x86', 77)},
                                {entry.name:nsis()}, {'extra.jar':b'inert'}, {a.SUMS:sums.replace(b'  ', b' ../')}):
                    run({**rows, **changes}, False)
                run({entry.name:rows[entry.name]}, False)
                run({p.name:p.read_bytes(), rt.name:rt.read_bytes(), a.SUMS:sums}, False)
            for change in ({'$PLUGINSDIR/'+a.BOOT:pe('x86', 3)}, {a.LOADER:None}, {a.LOADER:pe('x86', 8)},
                           {a.APP:pe('x86', 2)}, {'$PLUGINSDIR/'+rt.name:None}, {'$PLUGINSDIR/'+rt.name:pe('x86', 77)}):
                _, _, seven = self.windows_fixture(arch, baseline_changes=change)
                with self.subTest(arch=arch, change=list(change)), mock.patch.object(a, 'bounded_tool', side_effect=seven):
                    run(rows, False)

    def test_streamed_tool_output_remains_bounded_and_mismatch_fails(self):
        command = [sys.executable, '-c', "import sys; sys.stdout.buffer.write(b'x'*200000)"]
        chunks = []
        self.assertEqual(a.bounded_tool(command, self.root, 200000, sink=lambda block: chunks.append(len(block))), b'')
        self.assertEqual(sum(chunks), 200000)
        self.assertLessEqual(max(chunks), a.CHUNK)
        with self.assertRaisesRegex(a.AuditError, 'output limit'):
            a.bounded_tool(command, self.root, 100, sink=lambda _: None)
        with self.assertRaisesRegex(a.AuditError, 'different'):
            a.bounded_tool(command, self.root, 200000, sink=lambda block: a.require(block == b'y', 'different'))

    def test_trusted_process_output_nonzero_timeout_and_limit(self):
        self.assertEqual(a.bounded_tool([sys.executable, '-c', "print('ok')"], self.root, 8).strip(), b'ok')
        for command, cap, timeout, text in [("print('X'*100000)", 64, 10, 'output limit'),
                                             ('raise SystemExit(3)', 64, 10, 'exit 3'), ('import time; time.sleep(20)', 64, .05, 'timed out')]:
            with self.assertRaisesRegex(a.AuditError, text):
                a.bounded_tool([sys.executable, '-c', command], self.root, cap, timeout)

    def test_signature_block_framing_never_claims_a_signature(self):
        def with_gap(raw, gap):
            end = bytearray(raw[-22:])
            cd = struct.unpack_from('<I', end, 16)[0]
            struct.pack_into('<I', end, 16, cd+len(gap))
            return raw[:cd]+gap+raw[cd:-22]+end
        value = b'inert structural fixture'
        pairs = struct.pack('<QI', 4+len(value), 0x7109871a)+value
        size = struct.pack('<Q', len(pairs)+24)
        gap = size+pairs+size+b'APK Sig Block 42'
        self.android(with_gap(apk(), gap))
        self.android(with_gap(apk(), b'x'+gap), False)
        gapsize = 44+len(value)
        gap = struct.pack('<III', 0x20000000, len(value), 12)+value+struct.pack('<IQ16sI', 1, gapsize, b'<hap sign block>', 3)
        self.harmony(with_gap(hap(), gap))
        self.harmony(with_gap(hap(), b'unlisted'+gap), False)
        self.harmony(with_gap(hap(), b'PK'+hap()), False)

    @unittest.skipUnless(shutil.which('unzip'), 'external unzip not installed')
    def test_external_unzip_checks_synthetic_mobile_containers(self):
        for name, data in [('app.apk', apk()), ('entry.hap', hap(nested=True))]:
            p = self.write(name, data)
            a.bounded_tool([shutil.which('unzip'), '-tqq', str(p)], self.root, 1024)

    def test_existing_python_pe_machine(self):
        if os.name != 'nt':
            self.skipTest('requires a real Windows interpreter PE')
        import platform
        path = Path(sys.executable)
        with path.open('rb') as src:
            machine = a.pe(src.read(a.MIB), path.stat().st_size)
        expected = {'amd64': 'x64', 'arm64':'arm64', 'x86':'x86'}.get(platform.machine().lower())
        if expected and struct.calcsize('P') == 8:
            self.assertEqual(a.PE_NAMES[machine], expected)

    @unittest.skipUnless(shutil.which('zipalign'), 'Android SDK zipalign not installed')
    def test_real_android_build_tools_zipalign(self):
        src, out = self.write('unaligned.apk', apk(align=False)), self.root/'aligned.apk'
        za = shutil.which('zipalign')
        a.bounded_tool([za, '-f', '-P', '16', '4', str(src), str(out)], self.root, 4096)
        self.cli('android-arm64', out, '--zipalign', za)

    def test_other_product_stops_setup_before_webview2_or_file_copy(self):
        hooks = Path(__file__).resolve().parents[2]/'apps/windows/shell/installer/hooks.nsh'
        preinstall = hooks.read_text(encoding='utf-8').split('!macro NSIS_HOOK_PREINSTALL', 1)[1].split('!macroend', 1)[0]
        before_engine = preinstall.split('!insertmacro NF_CheckEngine', 1)[0]
        guard = before_engine.split(r'${If} ${FileExists} "$INSTDIR\${NF_OTHER_APP}"', 1)[1].split('${EndIf}', 1)[0]
        self.assertNotIn('File "', before_engine)
        self.assertRegex(guard, r'IfSilent \+2 0\s+MessageBox [^\n]+\s+SetErrorLevel 1603\s+Abort')

    @unittest.skipUnless(shutil.which('makensis') and (shutil.which('7z') or shutil.which('7zz')),
                         'makensis and a full NSIS-capable 7z not installed')
    def test_real_compiled_nsis_with_7z_stdout(self):
        app, boot = self.write(a.APP, pe('x64', 2)), self.write(a.BOOT, pe('x86', 3))
        loader = self.write(a.LOADER, pe('x64', 8))
        self.write(a.NOTICE, NOTICE)
        body = '\n'.join(['Name "Fixture"', 'OutFile "setup.exe"', 'RequestExecutionLevel user',
                          'SetCompressor /SOLID lzma', 'Section', 'SetOutPath "$INSTDIR"',
                          *[f'File "{name}"' for name in (a.APP, a.BOOT, a.LOADER, a.NOTICE)], 'SectionEnd', ''])
        script = self.write('fixture.nsi', body.encode())
        a.bounded_tool([shutil.which('makensis'), str(script)], self.root, a.MIB)
        self.cli('windows-x64-standard', self.root/'setup.exe', '--seven-zip', shutil.which('7z') or shutil.which('7zz'),
                 '--verified-app', app, '--bootstrapper', boot, '--loader', loader)

        # Compile the actual release hooks with inert input bytes, not a mock of the
        # NSIS preprocessor. Deliberately withhold the other tier's runtime entirely.
        hooks = self.root/'installer'
        shutil.copytree(Path(__file__).resolve().parents[2]/'apps/windows/shell/installer', hooks)
        inputs = self.root/'release-inputs'; inputs.mkdir()
        shutil.copyfile(self.root/a.NOTICE, inputs/a.NOTICE)
        seven = shutil.which('7z') or shutil.which('7zz')
        for arch in ('x64', 'arm64'):
            (inputs/a.LOADER).write_bytes(pe(arch, 8))
            rt = 'MicrosoftEdgeWebView2RuntimeInstaller'+arch.upper()+'.exe'
            for tier, hook, payload, absent in [('baseline', 'baseline.nsh', rt, a.BOOT),
                                                ('standard', 'hooks.nsh', a.BOOT, rt),
                                                ('standalone-baseline', 'standalone-baseline.nsh', rt, a.BOOT),
                                                ('standalone', 'standalone.nsh', a.BOOT, rt)]:
                with self.subTest(arch=arch, tier=tier):
                    (inputs/absent).unlink(missing_ok=True)
                    (inputs/payload).write_bytes(pe('x86', 4 if payload == rt else 3))
                    exe = tier+'-'+arch+'.exe'
                    standalone = tier.startswith('standalone')
                    binary, other = (a.STANDALONE_APP, a.APP) if standalone else (a.APP, a.STANDALONE_APP)
                    self.write(binary, pe(arch, 2))
                    body = '\n'.join(['Unicode true', 'Name "Hook fixture"', f'OutFile "{exe}"', 'RequestExecutionLevel user',
                        '!include LogicLib.nsh', '!include x64.nsh', '!include WordFunc.nsh',
                        f'!include "installer/{hook}"', f'!define ARCH "{arch}"',
                        '!define PRODUCTNAME "NarraFork Connector Standalone"' if standalone else '!define PRODUCTNAME "NarraFork Connector"',
                        '!define BUNDLEID "app.narrafork.connector.standalone"' if standalone else '!define BUNDLEID "app.narrafork.connector"',
                        f'!define MAINBINARYNAME "{Path(binary).stem}"', '!define INSTALLWEBVIEW2MODE ""',
                        '!define MINIMUMWEBVIEW2VERSION ""', 'Var AppStartMenuFolder', 'Section',
                        '!insertmacro NSIS_HOOK_PREINSTALL', f'!if "${{NF_OTHER_APP}}" != "{other}"',
                        '!error "Wrong conflicting application"', '!endif', 'File "${MAINBINARYNAME}.exe"',
                        '!insertmacro NSIS_HOOK_POSTINSTALL', r'WriteUninstaller "$INSTDIR\uninstall.exe"',
                        'SectionEnd', 'Section "Uninstall"', '!insertmacro NSIS_HOOK_PREUNINSTALL', 'SectionEnd', ''])
                    script.write_text(body, encoding='utf-8')
                    a.bounded_tool([shutil.which('makensis'), str(script)], self.root, a.MIB)
                    opts = ['-tNsis', '-sccUTF-8', '-bd', '-bsp0', '-spd', '--', str(self.root/exe)]
                    listing = a.parse_slt(a.bounded_tool([seven, 'l', '-slt', *opts], self.root, a.MIB))
                    names = {r['Path'].replace('\\', '/') for r in listing}
                    member = '$PLUGINSDIR/'+payload
                    self.assertIn(member, names)
                    self.assertFalse(any(n.split('/')[-1] in (absent, other) for n in names))
                    for name in (binary, a.LOADER, a.NOTICE):
                        self.assertTrue(names.intersection({name, '$INSTDIR/'+name}), name)
                    raw = next(r['Path'] for r in listing if r['Path'].replace('\\', '/') == member)
                    self.assertEqual(a.bounded_tool([seven, 'x', '-so', *opts, raw], self.root, a.MIB), (inputs/payload).read_bytes())


if __name__ == '__main__':
    unittest.main()
