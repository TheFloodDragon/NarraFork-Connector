"""Release control-plane tests. All bytes and source identities are inert fixtures."""
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import accept
import admission
import candidate
import delivery_sbom
from release_policy import GateError, approved_url, baseline_args, digest, dump, external_tool, load, member

SOURCE = 'a' * 40
SIGNER = 'b' * 64
POLICY = 'c' * 64
REPO = 'public/example'
REF = 'refs/heads/main'
ENV = dict(GITHUB_REPOSITORY=REPO, NF_DEFAULT_BRANCH='main', GITHUB_REF=REF,
           GITHUB_EVENT_NAME='workflow_dispatch', GITHUB_REF_PROTECTED='true', GITHUB_SHA=SOURCE)


class ReleaseControls(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.temp = Path(tmp.name)

    def test_pr_fork_ref_and_wrong_workflow_never_admitted(self):
        valid = {'event':'workflow_dispatch','head_sha':SOURCE,'head_branch':'main',
                 'head_repository':{'full_name':REPO},'path':'.github/workflows/signed-candidate.yml'}
        self.assertEqual(len(admission.admit('accept','all','1.0.0',SOURCE,'123',ENV,lambda _:valid)['include']),4)
        for field, value in [('event','pull_request'),('head_sha','d'*40),('head_branch','other'),('path','.github/workflows/ci.yml'),('head_repository',{'full_name':'fork/test'})]:
            with self.subTest(field=field),self.assertRaises(GateError):
                admission.admit('accept','all','1.0.0',SOURCE,'123',ENV,lambda _:dict(valid,**{field:value}))
        for k,v in [('GITHUB_REF','refs/heads/test'),('GITHUB_EVENT_NAME','pull_request_target'),('GITHUB_REF_PROTECTED','false')]:
            with self.subTest(k=k),self.assertRaises(GateError):
                admission.admit('accept','all','1.0.0',SOURCE,'123',dict(ENV,**{k:v}),lambda _:valid)

    def test_preview_does_not_attest_other_arch_and_skipped_is_not_pass(self):
        def api(endpoint):
            if '/jobs?' in endpoint:
                return {'jobs':[{'name':name,'conclusion':status} for name,status in
                                [('Locked Rust and release gates','success'),('Windows x64 native candidate (unsigned)','success'),
                                 ('Windows arm64 native candidate (unsigned)','skipped')]]}
            return {'workflow_runs':[{'id':1, 'head_sha':SOURCE,'event':'push','head_branch':'main','head_repository':{'full_name':REPO}}]}
        self.assertEqual(admission.admit('build','windows-x64','1.0.0',SOURCE,'',ENV,api)['include'][0]['target'],'windows-x64')
        for scope in ('windows-arm64','all','android-arm64'):
            with self.subTest(scope=scope), self.assertRaises(ValueError):
                admission.admit('build',scope,'1.0.0',SOURCE,'',ENV,api)

    def test_wrong_and_unsigned_android_signatures(self):
        text = f'Verified using v2 scheme (APK Signature Scheme v2): true\nSigner #1 certificate SHA-256 digest: {SIGNER}\n'
        candidate.parse_apk_verification(text,SIGNER)
        for value in ('', 'DOES NOT VERIFY', text.replace('true','false'), text.replace(SIGNER,POLICY),
                      text+f'Signer #2 certificate SHA-256 digest: {SIGNER}',text+'Signer #1 certificate DN: CN=Android Debug'):
            with self.subTest(value=value[:25]), self.assertRaises(GateError):
                candidate.parse_apk_verification(value,SIGNER)
        badging="package: name='dev.narrafork.connector' versionCode='1' versionName='1.0.0'\nnative-code: 'arm64-v8a'"
        candidate.apk_identity(badging,'1.0.0')
        for value in (badging.replace('connector','probe'),badging+'\napplication-debuggable',badging.replace("'arm64-v8a'","'armeabi-v7a'")):
            with self.assertRaises(GateError): candidate.apk_identity(value,'1.0.0')

    def test_real_unsigned_authenticode_rejected_without_contacting_store(self):
        import os, subprocess
        if os.name != 'nt': self.skipTest('Windows public Authenticode adapter')
        fake = self.temp / 'unsigned.exe'; fake.write_bytes(b'inert public test data')
        # This inert public mock returns success. The independent actual OS trust check must still reject the bytes.
        tool = self._write('verify-stub.cmd',b'@exit /b 0\r\n')
        env = {**os.environ,'NF_VERIFIED_SIGNTOOL':str(tool)}
        p = subprocess.run(['powershell.exe','-NoProfile','-NonInteractive','-File',str(candidate.HERE/'authenticode.ps1'),
                            '-Mode','Verify','-File',str(fake),'-ExpectedCert',SIGNER],env=env,capture_output=True,timeout=30)
        self.assertNotEqual(p.returncode,0)

    def test_unpinned_tool_origin_or_first_release_fails(self):
        path = self.temp / 'tool'; path.write_bytes(b'inert')
        with patch.dict('os.environ',{'NF_TOOL_TEST':str(path)}):
            self.assertEqual(external_tool({'tools':{'test':{'sha256':digest(path)}}},'test'), str(path.resolve()))
            with self.assertRaises(GateError): external_tool({'tools':{'test':{'sha256':SIGNER}}},'test')
        for bad in ('../outside','C:/drive','x\\file','./name','dir//file'):
            with self.assertRaises(GateError): member(self.temp,bad)
        for reserved in ('NUL','AUX.foo'):
            with self.assertRaises(GateError): member(self.temp,reserved)
        with self.assertRaises(GateError): approved_url('https://microsoft.com.invalid/file',microsoft=True)
        with self.assertRaises(GateError): approved_url('https://download.microsoft.com/public?token=fixture',microsoft=True)
        with self.assertRaises(GateError): approved_url('https://a:b@go.microsoft.com/file',microsoft=True)
        with self.assertRaises(GateError): baseline_args(self.temp,{'baselines':{'apk':{'first_release':True}}},'apk')
        with self.assertRaises(ValueError): load(self._write('duplicate.json',b'{"ok": true, "ok": false}'))

    def _write(self,name,data):
        p = self.temp / name; p.write_bytes(data); return p

    def test_hap_version_bound_to_actual_archive(self):
        file = self.temp / 'fixture.hap'
        with zipfile.ZipFile(file,'w') as z:
            z.writestr('module.json', b'{"app":{"bundleName":"org.narrafork.connector","versionName":"1.2.3"}}')
        candidate.hap_identity(file, '1.2.3')
        with self.assertRaises(GateError): candidate.hap_identity(file, '1.2.4')

    def test_presigned_nsis_members_require_both_pins_and_native_verification(self):
        file = self._write('System.dll', b'fixture approved signed DLL')
        member = '$PLUGINSDIR/System.dll'
        policy = self.temp/'members.json'
        dump(policy, {'schema_version':1, 'kind':'windows-x64-baseline', 'members':{member:digest(file)}})
        rec = {'member':member, 'file':file.name, 'sha256':digest(file), 'unsigned_sha256':POLICY}
        seen = []
        def run(records, verify=seen.append):
            return candidate.nsis_signing_inputs(self.temp, policy, records, 'x64', 'baseline', verify)
        self.assertEqual(run([rec])['members'][0]['source'], str(file.resolve()))
        self.assertEqual(seen, [file.resolve()])
        for records in ([], [dict(rec, sha256=SIGNER)], [dict(rec, member='$PLUGINSDIR/Unknown.dll')],
                        [dict(rec, unsigned_sha256='')], [dict(rec, unsigned_sha256=digest(file))], [rec, rec]):
            with self.assertRaises(ValueError): run(records)
        def reject(_):
            raise GateError('not trusted')
        with self.assertRaisesRegex(GateError, 'not trusted'): run([rec], reject)

    def test_baseline_runtime_review_has_a_strict_minimum(self):
        for v in ('132.0.0.0', '132.0.2957.45', '150.1.2.3'):
            self.assertEqual(candidate.runtime_version(v), v)
        for v in ('131.9999.9999.9999', '150', '150.1.2.beta', '150.1.2.3 ', '999999.1.2.3', '', None):
            with self.subTest(v=v), self.assertRaises(GateError):
                candidate.runtime_version(v)

    def test_offline_kit_exact_bytes_and_delivery_scope(self):
        entry = self._write('app-x64-baseline.exe',b'fixture offline installer'); kit=self.temp/'app-x64-offline.zip'
        candidate.make_kit(kit,entry)
        with zipfile.ZipFile(kit) as z:
            self.assertEqual(set(z.namelist()),{entry.name,'SHA256SUMS'})
            self.assertEqual(z.read(entry.name),entry.read_bytes())
            self.assertEqual(z.read('SHA256SUMS'), f'{digest(entry)}  {entry.name}\n'.encode())
            self.assertTrue(all(i.compress_type == zipfile.ZIP_STORED for i in z.infolist()))
        inventory=self.temp/'sbom.spdx.json'
        dump(inventory, {'spdxVersion':'SPDX-2.3','documentDescribes':['SPDXRef-Release'],'documentNamespace':'urn:uuid:00000000-0000-0000-0000-000000000001','creationInfo':{'created':'2025-01-01T00:00:00Z'}})
        inner = {'runtime':'MicrosoftEdgeWebView2RuntimeInstallerX64.exe','app':'connector-windows.exe','loader':'WebView2Loader.dll','notices':'THIRD-PARTY-NOTICES.txt'}
        names={'baseline':entry.name, 'checksum_manifest':'SHA256SUMS', **{k:entry.name+'!/'+v for k,v in inner.items()}}
        doc=delivery_sbom.delivery_document(kit,'1.0.0','offline',{'status':'pass','sha256':digest(kit),'components':{k:{'path':v,'sha256':SIGNER} for k,v in names.items()}},inventory)
        self.assertEqual({f['fileName'] for f in doc['files']},{'./'+v for v in names.values()})
        containment = [r for r in doc['relationships'] if r['relationshipType'] == 'CONTAINS']
        self.assertEqual(sum(r['spdxElementId'] == 'SPDXRef-Delivery' for r in containment),2)
        self.assertEqual(doc['packages'][0]['checksums'][0]['checksumValue'],digest(kit))

    def test_signed_candidate_bindings_and_tamper(self):
        apk=self._write('narrafork-1.0.0-android-arm64.apk',b'inert acceptance fixture'); sha=digest(apk)
        notice=self._write('THIRD-PARTY-NOTICES.txt',b'notices')
        inv=self._write('sbom.spdx.json',b'{}'); self._write('sbom.cdx.json',b'{}')
        sig={'status':'verified','cert_sha256':SIGNER,'sha256':sha}
        audit={'kind':'android-arm64','status':'pass','signature_status':'verified','signature':dict(sig),'sha256':sha,'bytes':apk.stat().st_size,'components':{'notices':{'sha256':digest(notice)}}}
        dump(self.temp/'primary.spdx.json',{'packages':[{'checksums':[{'algorithm':'SHA256','checksumValue':sha}]}], 'externalDocumentRefs':[{'checksum':{'algorithm':'SHA256','checksumValue':digest(inv)}}]})
        rec={'file':apk.name,'size_report':'apk-size-report.json','sbom':'primary.spdx.json','sha256':sha,'bytes':apk.stat().st_size,'signature':sig}
        header={'schema':1,'stage':'signed-candidate-not-accepted','target':'android-arm64','version':'1.0.0','source_sha':SOURCE,'run_id':'123','run_attempt':'1','repository':REPO,'ref':REF,'approved_policy_sha256':POLICY,'signer_sha256':SIGNER,'artifacts':{'apk':rec}}
        def index():
            dump(self.temp/'candidate.json',header);dump(self.temp/'apk-size-report.json',audit)
            self._write('SHA256SUMS',''.join(f'{digest(p)}  {p.name}\n' for p in sorted(self.temp.iterdir()) if p.name!='SHA256SUMS').encode())
        def bind(): return accept.bind(self.temp,'android-arm64','1.0.0',SOURCE,'123','1',REPO,REF,POLICY)
        index(); self.assertEqual(bind(),['--artifact','apk='+sha])
        header['run_attempt']='2'; index()
        with self.assertRaises(GateError): bind()
        header['run_attempt']='1'; index(); apk.write_bytes(b'different')
        with self.assertRaises(GateError): bind()
        apk.write_bytes(b'inert acceptance fixture'); audit['signature_status']='not_checked'; index()
        with self.assertRaises(GateError): bind()
        audit['signature_status']='verified'; header['source_sha']='d'*40; index()
        with self.assertRaises(GateError): bind()
        header['source_sha']=SOURCE; self._write('unexpected.pfx',b'inert filename'); index()
        with self.assertRaises(GateError): bind()
        self._write('SHA256SUMS',(SIGNER+'  ../test\n').encode())
        with self.assertRaises(GateError): bind()


if __name__=='__main__':
    unittest.main()
