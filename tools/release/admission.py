"""Hosted admission check. Runner group/ref restrictions must also be configured in GitHub."""
import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import urlencode

from release_policy import SOURCE, TARGETS, VERSION, must

RUNNERS = {'windows-x64': 'nf-windows-x64', 'windows-arm64': 'nf-windows-arm64',
           'android-arm64':'nf-android-linux', 'harmony-arm64':'nf-commercial-harmony7'}


def gh(endpoint):
    p = subprocess.run(['gh', 'api', endpoint], check=True, stdout=subprocess.PIPE, timeout=60)
    return json.loads(p.stdout)


def admit(mode, selected, version, source, candidate_run, env, api):
    repo, branch, ref = env['GITHUB_REPOSITORY'], env['NF_DEFAULT_BRANCH'], env['GITHUB_REF']
    must(env['GITHUB_EVENT_NAME'] == 'workflow_dispatch' and env['GITHUB_REF_PROTECTED'] == 'true' and
         ref == 'refs/heads/' + branch and re.fullmatch('[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', repo), 'protected default-branch manual dispatch required')
    must(VERSION.fullmatch(version) and SOURCE.fullmatch(source), 'invalid version or source commit')
    must(selected == 'all' or selected in TARGETS, 'invalid release target')
    if mode == 'build':
        must(env['GITHUB_SHA'] == source, 'dispatch commit does not match build source')
        # A preview is admitted on its own required jobs, never on an unrelated target's pass.
        selected_targets = TARGETS if selected == 'all' else (selected,)
        by_target = {'windows-x64':'Windows x64 native candidate (unsigned)',
                     'windows-arm64':'Windows arm64 native candidate (unsigned)',
                     'android-arm64':'Android arm64 development APK (not signed for release)'}
        required = {'Locked Rust and release gates'} | {by_target[t] for t in selected_targets if t in by_target}
        query = urlencode({'head_sha':source,'branch':branch,'status':'completed','event':'push','per_page':100})
        runs = api(f'repos/{repo}/actions/workflows/ci.yml/runs?{query}').get('workflow_runs', [])
        for r in runs:
            if (r.get('head_sha'),r.get('event'),r.get('head_branch'),r.get('head_repository',{}).get('full_name')) != (source,'push',branch,repo):
                continue
            jobs = api(f'repos/{repo}/actions/runs/{int(r["id"])}/jobs?filter=latest&per_page=100').get('jobs',[])
            if required <= {j.get('name') for j in jobs if j.get('conclusion') == 'success'}:
                break
        else:
            raise ValueError('missing successful protected-branch CI jobs for requested target(s)')
    else:
        must(re.fullmatch(r'[1-9][0-9]{0,19}', candidate_run), 'invalid candidate run ID')
        run = api(f'repos/{repo}/actions/runs/{candidate_run}')
        must(run.get('event') == 'workflow_dispatch' and run.get('head_sha') == source and run.get('head_branch') == branch and
             run.get('path') == '.github/workflows/signed-candidate.yml' and run.get('head_repository',{}).get('full_name') == repo,
             'not a candidate from the trusted workflow, source and repository')
        # One platform may be independently accepted even if another job is blocked; the immutable
        # artifact and the path/ref/source-pinned attestation are verified below by the QA job.
    return {'include':[{'target':t, 'runner':RUNNERS[t]} for t in TARGETS if selected in ('all',t)]}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('mode', choices=('build','accept'))
    a = p.parse_args()
    try:
        e = os.environ
        m = admit(a.mode, e['NF_SELECTED'], e['NF_VERSION'], e['NF_SOURCE_SHA'], e.get('NF_CANDIDATE_RUN',''), e, gh)
        with Path(e['GITHUB_OUTPUT']).open('a',encoding='utf-8',newline='\n') as f:
            f.write('matrix=' + json.dumps(m,separators=(',',':')) + '\n')
    except (KeyError, ValueError, OSError, TypeError, subprocess.SubprocessError) as e:
        print(f'Admission blocked: {e}',file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
