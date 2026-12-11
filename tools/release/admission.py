"""Historical signed-candidate admission only; current CI cannot admit release builds."""
import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

from release_policy import LEGACY_SIGNER_WORKFLOW, SOURCE, TARGETS, VERSION, must

RUNNERS = {'windows-x64': 'nf-windows-x64', 'windows-arm64': 'nf-windows-arm64',
           'android-arm64':'nf-android-linux', 'harmony-arm64':'nf-commercial-harmony7'}


def gh(endpoint):
    p = subprocess.run(['gh', 'api', endpoint], check=True, stdout=subprocess.PIPE, timeout=60)
    return json.loads(p.stdout)


def admit(mode, selected, version, source, candidate_run, env, api):
    must(mode == 'accept', 'hosted release build admission was retired; CI artifacts are not signed candidates')
    repo, branch, ref = env['GITHUB_REPOSITORY'], env['NF_DEFAULT_BRANCH'], env['GITHUB_REF']
    must(env['GITHUB_EVENT_NAME'] == 'workflow_dispatch' and env['GITHUB_REF_PROTECTED'] == 'true' and
         ref == 'refs/heads/' + branch and re.fullmatch('[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', repo), 'protected default-branch manual dispatch required')
    must(VERSION.fullmatch(version) and SOURCE.fullmatch(source), 'invalid version or source commit')
    must(selected == 'all' or selected in TARGETS, 'invalid release target')
    must(re.fullmatch(r'[1-9][0-9]{0,19}', candidate_run), 'invalid candidate run ID')
    run = api(f'repos/{repo}/actions/runs/{candidate_run}')
    must(run.get('event') == 'workflow_dispatch' and run.get('head_sha') == source and run.get('head_branch') == branch and
         run.get('path') == LEGACY_SIGNER_WORKFLOW and run.get('head_repository', {}).get('full_name') == repo,
         'not a historical signed candidate from the pinned workflow, source and repository')
    # Old artifacts still need independent attestation and lab-evidence verification.
    return {'include': [{'target': t, 'runner': RUNNERS[t]} for t in TARGETS if selected in ('all', t)]}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('mode', choices=('accept',))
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
