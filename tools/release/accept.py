"""Verify historical signed candidates against per-target lab records. Never accepts CI artifacts."""
import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

from release_policy import LEGACY_SIGNER_WORKFLOW, ROOT, SOURCE, TARGETS, VERSION, checked, digest, dump, existing_root, load, must

CHANNELS = {'windows-x64':('standard','offline'), 'windows-arm64':('standard','offline'),
            'android-arm64':('apk',), 'harmony-arm64':('hap',)}


def index_files(directory):
    index = directory / 'SHA256SUMS'
    must(not index.is_symlink() and index.is_file() and index.stat().st_size < 10000, 'invalid checksum index')
    hashes = {}
    for line in index.read_text(encoding='ascii').splitlines():
        m = re.fullmatch(r'([a-f0-9]{64})  ([A-Za-z0-9][A-Za-z0-9._-]{0,149})',line)
        must(m and m[2] != index.name and m[2].lower() not in {x.lower() for x in hashes}, 'unsafe or duplicate checksum path')
        hashes[m[2]] = m[1]
    must(5 <= len(hashes) <= 20 and {x.name for x in directory.iterdir()} == {*hashes, index.name}, 'missing or extra candidate files')
    for name, sha in hashes.items():
        f = directory / name
        must(f.is_file() and not f.is_symlink() and 0 < f.stat().st_size <= 1024 ** 3 and digest(f) == sha, 'candidate file changed: ' + name)
    return hashes


def bind(directory, target, version, source, run_id, attempt, repo, ref, policy_hash):
    files = index_files(directory)
    header = load(directory / 'candidate.json')
    must(header['schema'] == 1 and header['stage'] == 'signed-candidate-not-accepted' and header['target'] == target
         and header['version'] == version and header['source_sha'] == source and header['run_id'] == run_id and header['run_attempt'] == attempt
         and header['repository'] == repo and header['ref'] == ref and header['approved_policy_sha256'] == checked(policy_hash), 'candidate identity or policy differs')
    channels = CHANNELS[target]
    entries = header['artifacts']
    signer = checked(header['signer_sha256'])
    must(set(channels) == set(entries), 'incomplete platform or mixed architectures')
    expected = {'candidate.json','sbom.spdx.json','sbom.cdx.json','THIRD-PARTY-NOTICES.txt'}
    artifacts = []
    for ch in channels:
        rec = entries[ch]
        sig = rec['signature']
        filename = rec['file']
        ending = {'standard':'setup.exe','offline':'offline.zip','apk':'arm64.apk','hap':'arm64.hap'}[ch]
        must(filename == (f'narrafork-{version}-{target}-{ending}' if ch in ('standard','offline') else f'narrafork-{version}-{target.split("-")[0]}-{ending}'), 'noncanonical product filename')
        must(rec['size_report'] == ch + '-size-report.json' and files.get(filename) == checked(rec['sha256']) and
             rec['bytes'] == (directory / filename).stat().st_size, 'unsigned or substituted product record')
        size = load(directory / rec['size_report'])
        must(size['kind'] == (target + '-' + ch if target.startswith('windows-') else target) and
             size['status'] == 'pass' and size['signature_status'] == 'verified' and size['signature'] == sig
             and size['components']['notices']['sha256'] == files['THIRD-PARTY-NOTICES.txt']
             and size['sha256'] == rec['sha256'] and size['bytes'] == rec['bytes'] and sig['status'] == 'verified'
             and sig['cert_sha256'] == signer and sig['sha256'] == rec['sha256'], 'failed package, signature or notices gate')
        sbom_file = 'offline.spdx.json' if ch == 'offline' else 'primary.spdx.json'
        must(rec['sbom'] == sbom_file, 'wrong delivery SBOM')
        bom = load(directory / sbom_file)
        must(bom['packages'][0]['checksums'] == [{'algorithm':'SHA256','checksumValue':rec['sha256']}] and
             bom['externalDocumentRefs'][0]['checksum'] == {'algorithm':'SHA256','checksumValue':files['sbom.spdx.json']}, 'SBOM subject or dependency inventory differs')
        expected.update((filename,rec['size_report'],sbom_file))
        if ch == 'offline':
            must(sig['manifest'] == filename + '.sha256' and sig['detached_signature'] == filename + '.sha256.p7s', 'offline media signature missing')
            parts, inner = size['components'], sig['baseline']
            anchor = entries['standard']
            must(size['standard_budget_reference'] == {'bytes': anchor['bytes'], 'sha256': anchor['sha256']}, 'offline size budget used another standard installer')
            must(parts['baseline']['path'] == filename.removesuffix('-offline.zip') + '-baseline.exe' and
                 inner['status'] == 'verified' and inner['timestamped'] is True and inner['cert_sha256'] == signer and
                 inner['sha256'] == parts['baseline']['sha256'] and inner['application']['sha256'] == parts['app']['sha256'] and
                 inner['application']['status'] == 'verified' and inner['application']['timestamped'] is True and inner['application']['cert_sha256'] == signer and
                 'bootstrapper' not in parts and all(parts[r]['sha256'] == header['external_sources'][r]['sha256'] for r in ('loader', 'runtime')),
                 'offline entry or its authenticated payloads do not match the audit')
            expected.update((sig['manifest'],sig['detached_signature']))
        artifacts += ['--artifact', f'{ch}={rec["sha256"]}']
    must(set(files) == expected, 'unclassified distribution files')
    return artifacts


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--target',choices=TARGETS,required=True)
    p.add_argument('--version',required=True)
    p.add_argument('--source-sha',required=True)
    p.add_argument('--candidate-run',required=True)
    p.add_argument('--candidate-attempt',required=True)
    p.add_argument('--candidate-dir',type=Path,required=True)
    p.add_argument('--output',type=Path,required=True)
    args = p.parse_args()
    try:
        source, target, version = args.source_sha, args.target, args.version
        must(SOURCE.fullmatch(source) and VERSION.fullmatch(version) and re.fullmatch('[1-9][0-9]{0,19}',args.candidate_run)
             and re.fullmatch('[1-9][0-9]{0,5}',args.candidate_attempt), 'bad candidate selector')
        repo, ref = os.environ['GITHUB_REPOSITORY'], os.environ['GITHUB_REF']
        must(os.environ['GITHUB_EVENT_NAME'] == 'workflow_dispatch' and os.environ['GITHUB_REF_PROTECTED'] == 'true', 'QA requires protected dispatch')
        # Provenance is cryptographically checked for the checksum index BEFORE trusting any of its contents.
        cmd = ['gh','attestation','verify',str(args.candidate_dir / 'SHA256SUMS'),'--repo',repo,'--signer-workflow',
               repo + '/' + LEGACY_SIGNER_WORKFLOW,'--source-digest',source,'--signer-digest',source,'--source-ref',ref]
        subprocess.run(cmd,check=True,timeout=120)
        artifacts = bind(args.candidate_dir,target,version,source,args.candidate_run,args.candidate_attempt,repo,ref,os.environ['NF_POLICY_SHA256'])
        lab = existing_root(os.environ.get('NF_EVIDENCE_ROOT'))
        bundle = (lab / source / target).resolve(strict=True)
        must(bundle.is_dir() and bundle.is_relative_to(lab), 'approved read-only device evidence missing')
        family, arch = target.split('-')
        opts = []
        for letter in 'AB':
            locked = ROOT / 'evidence/routes' / f'inventory-{letter}.json'
            opts += ['--inventory', letter + '=' + digest(locked)]
        if family == 'windows':
            versions = os.environ.get('NF_WINDOWS_VERSIONS','').split(',')
            must(all(v.strip() and len(v) <= 80 for v in versions), 'explicit supported Windows versions missing')
            for v in versions:
                opts += ['--windows-version',v.strip()]
        cmd = [sys.executable,str(ROOT/'tools/release/evidence.py'),'verify','--bundle',str(bundle),'--platform',family,
               '--arch','arm64-v8a' if family == 'android' else arch,'--version',version,'--source-sha',source,*artifacts,*opts]
        proc = subprocess.run(cmd,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=300)
        try:
            record = json.loads(proc.stdout)
        except (UnicodeError, ValueError):
            record = {}
        # Keep raw lab data in the lab. Never relay command lines, local evidence paths or screens.
        result = {'schema':1,'target':target,'version':version,'source_sha':source,'candidate_run':args.candidate_run,'candidate_attempt':args.candidate_attempt,
                  'checksums_sha256':digest(args.candidate_dir/'SHA256SUMS'),'device_gate':record.get('status','blocked'),
                  'status':'accepted' if proc.returncode == 0 and record.get('status') == 'passed' else 'blocked'}
        if result['status'] == 'accepted':
            result['evidence_matrix_sha256'] = checked(record.get('matrix_sha256'))
            must(result['evidence_matrix_sha256'] == digest(bundle / 'matrix.json'), 'lab evidence index changed during verification')
        dump(args.output,result)
        must(result['status'] == 'accepted', 'device, route or performance evidence missing/failed; inspect private QA report locally')
    except (KeyError, OSError, TypeError, ValueError, subprocess.SubprocessError) as error:
        # Receipt is public metadata; never export input paths, raw lab errors or evidence logs.
        dump(args.output, {'schema':1, 'target':args.target, 'status':'blocked','reason':'candidate-or-lab-verification-incomplete'})
        print(f'Acceptance blocked ({type(error).__name__}); inspect the protected QA workspace.',file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
