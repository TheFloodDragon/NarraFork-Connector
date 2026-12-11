"""Bounded, read-only access to public inputs approved outside the checkout."""
import hashlib
import json
import os
import re
from pathlib import Path
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[2]
TARGETS = ('windows-x64', 'windows-arm64', 'android-arm64', 'harmony-arm64')
# Historical provenance only: unsigned Connector CI runs must never replace this signer.
LEGACY_SIGNER_WORKFLOW = '.github/workflows/signed-candidate.yml'
SHA = re.compile(r'[0-9a-f]{64}\Z')
SOURCE = re.compile(r'[0-9a-f]{40}\Z')
VERSION = re.compile(r'(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-[0-9A-Za-z]+(?:[.-][0-9A-Za-z]+)*)?\Z')


class GateError(ValueError):
    pass


def must(condition, message):
    if not condition:
        raise GateError(message)


def digest(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def unique(items):
    obj = {}
    for key, value in items:
        must(key not in obj, 'duplicate JSON key')
        obj[key] = value
    return obj


def load(path, limit=4 * 1024 * 1024):
    path = Path(path)
    must(path.is_file() and 0 < path.stat().st_size <= limit, f'missing or oversized: {path.name}')
    return json.loads(path.read_text(encoding='utf-8-sig'), object_pairs_hook=unique,
                      parse_constant=lambda _: (_ for _ in ()).throw(GateError('non-finite JSON')))


def dump(path, value):
    Path(path).write_text(json.dumps(value, sort_keys=True, indent=2, ensure_ascii=True) + '\n', encoding='utf-8', newline='\n')


def checked(value):
    must(isinstance(value, str) and SHA.fullmatch(value), 'a pinned lowercase SHA-256 is required')
    return value


def existing_root(value):
    p = Path(value or '')
    must(p.is_absolute() and p.is_dir(), 'pre-provisioned absolute directory required')
    p = p.resolve(strict=True)
    must(not p.is_relative_to(ROOT) and not ROOT.is_relative_to(p), 'approved inputs must be isolated from checkout')
    return p


def member(root, name):
    must(isinstance(name, str) and len(name) < 200 and re.fullmatch(r'[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*', name), 'invalid approved relative path')
    parts = name.split('/')
    must(not any(x in ('.', '..') or x.endswith('.') or re.fullmatch(r'(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\..*)?', x, re.I) for x in parts), 'unsafe path component')
    path = root.joinpath(*parts).resolve(strict=True)
    must(path.is_relative_to(root.resolve(strict=True)) and path.is_file(), 'file is outside approved input directory')
    return path


def pinned(root, desc):
    path = member(root, desc['file'])
    must(digest(path) == checked(desc['sha256']), f'approved hash mismatch: {path.name}')
    return path


def approved_url(value, microsoft=False):
    u = urlsplit(value)
    must(u.scheme == 'https' and u.hostname and not u.username and not u.password and u.port in (None, 443) and not u.fragment, 'approved HTTPS origin required')
    if microsoft:
        must(u.hostname == 'go.microsoft.com' or u.hostname.endswith(('.microsoft.com', '.delivery.mp.microsoft.com')), 'not an official Microsoft origin')
        must(not u.query or (u.hostname == 'go.microsoft.com' and re.fullmatch(r'linkid=[0-9]+(?:&clcid=0x[0-9a-f]+)?',u.query,re.I)), 'use a public Microsoft download record, not a signed URL or token')
    return value


def external_tool(policy, key):
    desc = policy['tools'][key]
    path = Path(os.environ.get('NF_TOOL_' + key.upper(), ''))
    must(path.is_absolute() and path.is_file() and not path.resolve().is_relative_to(ROOT), f'preinstalled NF_TOOL_{key.upper()} required')
    must(digest(path) == checked(desc['sha256']), f'tool digest differs from approved image: {key}')
    return str(path.resolve())


def policy_for(target, version):
    base = existing_root(os.environ.get('NF_RELEASE_INPUT_ROOT'))
    platform = target.split('-')[0]
    root = (base / platform).resolve(strict=True)
    must(root.is_relative_to(base), 'invalid platform input directory')
    file = member(root, target + '.json')
    must(digest(file) == checked(os.environ.get('NF_POLICY_SHA256')), 'approved release-policy digest mismatch')
    obj = load(file)
    must(obj['schema'] == 1 and obj['target'] == target and obj['version'] == version, 'release policy scope mismatch')
    checked(obj['signer_sha256'])
    pinned(root, {'file':'inventory.json', 'sha256':obj['inventory_sha256']})
    return root, obj


def baseline_args(root, policy, kind):
    desc = policy['baselines'][kind]
    args = []
    if desc.get('first_release') is True:
        must('file' not in desc and 'sha256' not in desc and len(desc.get('review', '').strip()) >= 8, 'first release needs explicit review; no silent empty baseline')
    else:
        args.extend(['--baseline', str(pinned(root, desc))])
    if desc.get('explanation'):
        args.extend(['--explanation', desc['explanation']])
    return args
