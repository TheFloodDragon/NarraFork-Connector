#!/usr/bin/env python3
"""Build release inventories from resolved graphs and reviewed inputs. Python 3.11+."""
import argparse
import base64
import collections
import datetime as dt
import hashlib
import json
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from dataclasses import dataclass, field
from urllib.parse import quote, urlsplit
import uuid


ROOT = Path(__file__).resolve().parents[2]
PLATFORMS = {
    'windows': ('apps/windows/shell/Cargo.toml', 'x86_64-pc-windows-msvc', {
        'windows-sdk': 'build', 'webview2-bootstrapper': 'distributed', 'webview2-redistributable': 'distributed', 'webview2-loader': 'distributed', 'nsis': 'build',
        'nsis-plugin': 'distributed', 'tauri-bundler': 'build', 'rust-stdlib': 'distributed'}),
    'android': ('crates/connector-app/Cargo.toml', 'aarch64-linux-android', {
        'android-sdk': 'build', 'android-build-tools': 'build', 'android-ndk': 'build', 'cmake': 'build',
        'gradle': 'build', 'jdk': 'build', 'android-gradle-plugin': 'build', 'rust-stdlib': 'distributed'}),
    'harmony': ('crates/connector-app/Cargo.toml', 'aarch64-unknown-linux-ohos', {
        'harmony-sdk': 'build', 'ark-compiler': 'build', 'hvigor': 'build', 'hvigor-ohos-plugin': 'build',
        'ohpm': 'build', 'node': 'build', 'rust-stdlib': 'distributed'}),
}
APPROVAL = {'distributed': 'redistribution-approved', 'build': 'build-use-approved', 'system': 'system-use-reviewed'}
REGISTRY = 'registry+https://github.com/rust-lang/crates.io-index'
VERIFIER_GAV = 'org.rustls:rustls-platform-verifier:0.2.0'
VERIFIER_CRATE = 'cargo:rustls-platform-verifier-android@0.2.0'
VERIFIER_BASE = ('https://raw.githubusercontent.com/rustls/rustls-platform-verifier/1aa691352a5e0c215210dfc9a3c2f2078639dc91'
                 '/android-release-support/maven/org/rustls/rustls-platform-verifier/0.2.0')
VERIFIER_SHA = 'aa021794230fbc2f0be355999e2cf67398dd563de066a2e17001ffbd0b69101b'
NAMES = ('THIRD-PARTY-NOTICES.txt', 'sbom.spdx.json', 'sbom.cdx.json')
SHA = re.compile(r'[0-9a-f]{64}\Z')
ID = re.compile(r'[a-zA-Z0-9][a-zA-Z0-9._+@:/-]*\Z')
PLACEHOLDERS = {'none', 'noassertion', 'unknown', 'unlicensed', 'tbd', 'todo', 'placeholder', 'example'}
# Conservative subset, not a free-form license-name parser. For other reviewed
# terms use a *document-local* LicenseRef with complete extracted licensing text.
LICENSES = set('''0BSD AFL-3.0 Apache-2.0 Artistic-2.0
BSD-2-Clause BSD-3-Clause BSD-3-Clause-Clear BSL-1.0 CC-BY-3.0 CC-BY-4.0 CC0-1.0
CDLA-Permissive-2.0 CDDL-1.0 EPL-2.0 GPL-2.0-only GPL-2.0-or-later GPL-3.0-only
GPL-3.0-or-later ICU ISC LGPL-2.1-only LGPL-2.1-or-later LGPL-3.0-only LGPL-3.0-or-later
MIT MIT-0 MPL-2.0 NCSA OFL-1.1 OpenSSL Python-2.0 Unicode-3.0 Unicode-DFS-2016
Unlicense WTFPL Zlib zlib-acknowledgement'''.split())
EXCEPTIONS = {'LLVM-exception', 'Classpath-exception-2.0', 'GCC-exception-3.1', 'OpenSSL-exception'}


class Gate(ValueError):
    pass


def check(ok, message):
    if not ok:
        raise Gate(message)


def pairs(seq):
    result = {}
    for key, value in seq:
        check(key not in result, f'duplicate key: {key}')
        result[key] = value
    return result


def obj(x, context):
    check(isinstance(x, dict), f'{context}: expected object')
    return x


def array(x, context, nonempty=False):
    check(isinstance(x, list) and (x or not nonempty), f'{context}: missing/invalid list')
    return x


def string(x, context):
    check(isinstance(x, str) and 0 < len(x) <= 2048 and x == x.strip() and
          x.lower() not in PLACEHOLDERS and all(ord(c) >= 32 and ord(c) != 127 for c in x), f'{context}: missing/invalid value')
    return x


def ident(x, context):
    check(ID.fullmatch(string(x, context)), f'{context}: invalid identifier')
    return x


def url(x, context):
    u = urlsplit(string(x, context))
    # A public Evergreen numeric link ID is not a signed URL. Arbitrary URL queries are never published.
    public_link_id = (u.hostname == 'go.microsoft.com' and u.path.rstrip('/').lower() in ('/fwlink', '/fwlink/p') and
                      re.fullmatch(r'(?i)linkid=[1-9][0-9]{0,11}', u.query))
    query_ok = not u.query or public_link_id
    if public_link_id:
        u = u._replace(query='')
    check(query_ok and u.port in (None, 443) and u.scheme == 'https' and u.hostname and '.' in u.hostname and not u.username and not u.password and
          not u.query and not u.fragment and not any(c in x for c in ' \\<>') and
          not any(u.hostname == h or u.hostname.endswith('.' + h) for h in ('localhost', 'invalid', 'example', 'example.com', 'example.org', 'example.net')),
          f'{context}: expected a reviewed public HTTPS origin without credentials/query/fragment')
    return x


def unique(rows, get, context):
    result = {}
    for row in rows:
        key = get(row)
        check(key not in result, f'{context}: duplicate {key}')
        result[key] = row
    return result


def jread(path):
    return obj(json.loads(path.read_text(encoding='utf-8-sig'), object_pairs_hook=pairs), path.name)


def ohread(path):
    # OHPM emits JSON with comments/trailing commas. Accept common JSON5 keys
    # and single-quoted strings without evaluating any project code.
    text = path.read_text(encoding='utf-8-sig')
    pattern = r'''\s+|//[^\r\n]*|/\*[\s\S]*?\*/|"(?:\\.|[^"\\\r\n])*"|'(?:\\.|[^'\\\r\n])*'|[a-zA-Z_$][\w$-]*|[\[\]{},:]|[^\s\[\]{},:"'/]+'''
    tokens, end = [], 0
    for m in re.finditer(pattern, text):
        check(m.start() == end, f'{path.name}: unsupported JSON5 token')
        end, t = m.end(), m.group()
        if not t.isspace() and not t.startswith(('//', '/*')):
            tokens.append(t)
    check(end == len(text), f'{path.name}: unsupported JSON5 syntax')
    parts = []
    for i, t in enumerate(tokens):
        nxt = tokens[i + 1] if i + 1 < len(tokens) else None
        if t == ',' and nxt in (']', '}'):
            continue
        if t.startswith("'"):
            t = '"' + re.sub(r'''\\'|\\.|"''', lambda m: "'" if m[0] == "\\'" else '\\"' if m[0] == '"' else m[0], t[1:-1]) + '"'
        elif nxt == ':' and re.fullmatch(r'[a-zA-Z_$][\w$-]*', t):
            t = json.dumps(t)
        parts.append(t)
    return obj(json.loads(' '.join(parts), object_pairs_hook=pairs), path.name)


def safe_rel(x):
    string(x, 'relative path')
    p = PurePosixPath(x)
    check(not p.is_absolute() and not PureWindowsPath(x).drive and '\\' not in x and ':' not in x and
          all(part not in ('', '.', '..') and not part.endswith(('.', ' ')) and
              not re.fullmatch(r'(?i)(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\..*)?', part) for part in x.split('/')),
          f'unsafe relative path: {x}')
    return p


def file_at(root, relative):
    p = root / safe_rel(relative)
    check(p.resolve().is_relative_to(root.resolve()) and p.is_file(), f'missing or escaping file: {relative}')
    return p


def digest(path, algo='sha256'):
    with path.open('rb') as f:
        return hashlib.file_digest(f, algo).hexdigest()


def hexsha(x, context):
    check(isinstance(x, str) and SHA.fullmatch(x) and len(set(x)) > 1, f'{context}: invalid SHA-256')
    return x


def measured(path, expected, context):
    value = digest(path)
    check(value == hexsha(expected, context), f'{context}: actual SHA-256 differs from reviewed/locked bytes')
    return value


def run(cmd, cwd):
    cp = subprocess.run(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    # Do not publish environment, paths or potentially authenticated resolver URLs.
    check(cp.returncode == 0, f'{cmd[0]} {cmd[1]} failed (exit {cp.returncode}); run the locked resolver on this build host for details')
    return cp.stdout.decode('utf-8', 'strict').strip()


def expr(value):
    value = string(value, 'license expression')
    # Old Cargo manifests use slash for OR. Only accept slash between bare IDs.
    if re.fullmatch(r'[\w.-]+(?:\s*/\s*[\w.-]+)+', value):
        value = ' OR '.join(part.strip() for part in value.split('/'))
    if re.fullmatch(r'LicenseRef-[A-Za-z0-9.-]+', value):
        check(value.split('-', 1)[1].lower() not in PLACEHOLDERS, 'unknown LicenseRef')
        return value
    words = re.findall(r'[a-zA-Z0-9.+-]+|[()]', value)
    check(''.join(words) == ''.join(value.split()), f'unsupported license expression: {value}')
    def atom(i):
        check(i < len(words), f'incomplete license expression: {value}')
        if words[i] == '(':
            i = expression(i + 1)
            check(i < len(words) and words[i] == ')', f'unbalanced license expression: {value}')
            return i + 1
        check(words[i] in LICENSES, f'unrecognized license ID: {words[i]}; review actual terms')
        if words[i + 1:i + 2] == ['WITH']:
            check(i + 2 < len(words) and words[i + 2] in EXCEPTIONS, f'unknown license exception: {value}')
            return i + 3
        return i + 1
    def expression(i):
        i = atom(i)
        while i < len(words) and words[i] in ('AND', 'OR'):
            i = atom(i + 1)
        return i
    check(expression(0) == len(words), f'malformed license expression: {value}')
    return value


@dataclass(frozen=True)
class Text:
    name: str
    kind: str
    content: str


def legal(data, name, kind):
    check(kind in ('license', 'notice'), f'{name}: expected license or notice')
    check(0 < len(data) <= 16 * 1024 * 1024, f'{name}: invalid legal document size')
    text = data.decode('utf-8-sig').replace('\r\n', '\n').replace('\r', '\n').strip()
    check(text and all(c in '\n\t' or ord(c) >= 32 for c in text) and not re.search(r'-----BEGIN [^-]*PRIVATE KEY-----', text),
          f'{name}: not public license text')
    if kind == 'license':
        prose = '\n'.join(line for line in text.splitlines() if not line.startswith(('SPDX-License-Identifier:', 'http://', 'https://')))
        check(len(prose) >= 100 and len(prose.split()) >= 12 and
              not re.match(r'(?i)^(TODO|TBD|PLACEHOLDER|LICENSE GOES HERE)\b', prose),
              f'{name}: license abbreviation/link is not full redistribution terms')
    return Text(name, kind, text)


def sidecars(review, root):
    result = []
    for t in array(review.get('texts', []), 'texts'):
        obj(t, 'text'); path = file_at(root, t.get('path'))
        data = path.read_bytes()
        check(hashlib.sha256(data).hexdigest() == hexsha(t.get('sha256'), path.name), f'{path.name}: legal text SHA-256 mismatch')
        result.append(legal(data, str(safe_rel(t['path'])), t.get('kind')))
    return result


def accepted(review, scope, context):
    obj(review, context)
    check(scope in APPROVAL and review.get('approval') == APPROVAL[scope], f'{context}: missing {scope} authorization')
    return expr(review.get('license'))


@dataclass
class Component:
    key: str
    name: str
    version: str
    source: str
    sha: str = ''
    license: str = 'NOASSERTION'
    texts: list = field(default_factory=list)
    scope: str = 'distributed'
    purl: str = ''
    delivery: str = ''


class Inventory:
    def __init__(self, facts):
        self.facts, self.items, self.edges = facts, {}, set()

    def add(self, c):
        check(c.key not in self.items, f'duplicate component: {c.key}')
        if c.sha:
            check(c.license != 'NOASSERTION' and any(t.kind == 'license' for t in c.texts), f'{c.key}: missing complete license text')
        self.items[c.key] = c

    def edge(self, left, right, build=False):
        if left != right:
            self.edges.add((left, right, bool(build)))


def static_components(inv, catalog, input_dir, platform):
    rows = array(catalog.get('components'), 'reviewed independent components', True)
    roles = collections.defaultdict(list)
    for r in rows:
        obj(r, 'independent component')
        role = ident(r.get('role'), 'component role'); scope = r.get('scope')
        name = string(r.get('name'), role); version = ident(r.get('version'), name)
        source = url(r.get('source'), name); license_id = accepted(r, scope, name)
        artifact = obj(r.get('artifact'), name + ' artifact')
        sha = measured(file_at(input_dir, artifact.get('path')), artifact.get('sha256'), name)
        key = 'external:' + ident(r.get('id'), name + ' ID')
        delivery = {'webview2-bootstrapper': 'embedded-in-standard-bootstrapper', 'webview2-redistributable': 'offline-kit-only-runtime'}.get(role, scope)
        inv.add(Component(key, name, version, source, sha, license_id, sidecars(r, input_dir), scope, delivery=delivery))
        inv.edge('release', key, scope == 'build'); roles[role].append((scope, version))
    for role, scope in PLATFORMS[platform][2].items():
        check(any(s == scope for s, _ in roles[role]), f'missing reviewed independent material: {role} ({scope})')
    return roles


def role_version(roles, role, value):
    check(any(v == value for _, v in roles.get(role, [])), f'{role}: reviewed version does not match measured build version {value}')


def rust_graph(metadata, expected, package, host):
    tables = {}
    for target, doc in metadata.items():
        packages = unique(array(doc.get('packages'), 'Cargo packages', True), lambda r: r['id'], 'Cargo package IDs')
        nodes = unique(array(obj(doc.get('resolve'), 'Cargo resolve').get('nodes'), 'Cargo resolve.nodes', True), lambda r: r['id'], 'Cargo nodes')
        roots = [p['id'] for p in packages.values() if Path(p['manifest_path']).resolve() == expected.resolve() and
                 (not package or p['name'] == package) and p['id'] in doc['workspace_members']]
        check(len(roots) == 1, f'Cargo did not resolve production root {expected.name} for {target}')
        tables[target] = (packages, nodes, roots[0])
    used, edges = {}, set()
    for target in metadata:
        if target == host and len(metadata) > 1:
            continue
        todo = [(tables[target][2], False)]; seen = set()
        while todo:
            pkgid, is_build = todo.pop()
            if (pkgid, is_build) in seen:
                continue
            seen.add((pkgid, is_build))
            pkgs, nodes, _ = tables[host if is_build else target]
            check(pkgid in pkgs and pkgid in nodes, 'incomplete Cargo dependency graph')
            p = pkgs[pkgid]
            used[pkgid] = (p, is_build and used.get(pkgid, (None, True))[1])
            for dep in array(nodes[pkgid].get('deps'), 'Cargo resolve node deps'):
                child = dep['pkg']; kinds = array(dep.get('dep_kinds'), 'Cargo dep_kinds', True)
                for kind in kinds:
                    k = kind.get('kind'); check(k in (None, 'build', 'dev'), f'unknown Cargo dependency kind: {k}')
                    if k == 'dev':
                        continue
                    check(child in pkgs, 'Cargo graph references a missing package')
                    proc = any('proc-macro' in t['kind'] for t in pkgs[child]['targets'])
                    child_build = is_build or k == 'build' or proc
                    edges.add((pkgid, child, child_build)); todo.append((child, child_build))
    return used, edges, tables[next(iter(metadata))][2]


def crate_texts(p, sha, review, input_dir):
    name, version = p['name'], p['version']; tag = f'{name}-{version}'
    src = Path(p['manifest_path']).resolve().parent
    check(src.name == tag and src.parent.parent.name == 'src' and src.parent.parent.parent.name == 'registry',
          f'{tag}: unsupported source replacement; cannot verify compiled crate against its registry archive')
    archive = src.parent.parent.parent / 'cache' / src.parent.name / (tag + '.crate')
    measured(archive, sha, tag)
    wanted = {str(safe_rel(k)): v for k, v in obj(review.get('archiveTexts', {}), tag + ' archiveTexts').items()}
    ignored_texts = obj(review.get('excludedNonTerms', {}), tag + ' excludedNonTerms')
    check(not (wanted.keys() & ignored_texts.keys()), f'{tag}: ambiguous archive legal-text review')
    result, seen, marked = sidecars(review, input_dir), set(), set()
    with tarfile.open(archive, 'r|gz') as tf:
        for member in tf:
            rel = safe_rel(member.name); check(rel.parts[0] == tag, f'{tag}: malformed crate prefix')
            if member.isdir():
                continue
            check(member.isfile() and len(rel.parts) > 1, f'{tag}: unsupported non-file archive entry')
            key = PurePosixPath(*rel.parts[1:]).as_posix()
            check(key not in seen, f'{tag}: duplicate archive entry'); seen.add(key)
            label = rel.name.casefold()
            if (re.match(r'^(?:licen[cs]e|copying|notice|copyright|patents|third[-_]party[-_](?:notices|licenses))(?:[._-]|$)', label)
                    or any(s.casefold() in ('licenses', 'licences') for s in rel.parts[1:-1])):
                marked.add(key)
            actual = file_at(src, key)
            # SemVer and a lock checksum do not authenticate an edited unpacked source cache.
            with tf.extractfile(member) as f:
                if key in wanted:
                    data = f.read(16 * 1024 * 1024 + 1)
                    result.append(legal(data, key, wanted[key])); member_sha = hashlib.sha256(data).hexdigest()
                else:
                    member_sha = hashlib.file_digest(f, 'sha256').hexdigest()
            check(actual.stat().st_size == member.size and digest(actual) == member_sha, f'{tag}: modified cached source file: {key}')
            if key in ignored_texts:
                exclusion = obj(ignored_texts[key], tag + ' legal review exclusion')
                string(exclusion.get('reason'), 'reason for not reproducing original')
                check(hexsha(exclusion.get('sha256'), key) == member_sha and any(t.name == exclusion.get('replacement') for t in result),
                      f'{tag}/{key}: missing reviewed replacement for a legal document')
    check(wanted.keys() <= seen, f'{tag}: reviewed archive license/notice absent')
    check(marked <= (wanted.keys() | ignored_texts.keys()) and ignored_texts.keys() <= marked,
          f'{tag}: unresolved archive legal documents: {sorted(marked - wanted.keys() - ignored_texts.keys())}')
    for path in src.rglob('*'):
        if path.is_file():
            key = path.relative_to(src).as_posix()
            check(key in seen or key == '.cargo-ok', f'{tag}: unexpected unpacked cargo source file: {key}')
    return result


def collect_rust(inv, catalog, input_dir, repo, platform, args, locks):
    expected = file_at(repo, PLATFORMS[platform][0]); manifest = file_at(repo, args.manifest) if args.manifest else expected
    ws = expected.parent if platform == 'windows' else repo
    check(manifest in (expected, ws / 'Cargo.toml'), 'Cargo manifest is not the production entry or its workspace')
    if manifest != expected:
        check(args.package, 'a virtual workspace manifest requires the production --package')
    locks[(ws / 'Cargo.toml').relative_to(repo).as_posix()] = digest(ws / 'Cargo.toml')
    inv.facts['cargoManifest'] = manifest.relative_to(repo).as_posix()
    lock = file_at(ws, 'Cargo.lock'); locks[lock.relative_to(repo).as_posix()] = digest(lock)
    lock_rows = unique(tomllib.loads(lock.read_text(encoding='utf-8'))['package'], lambda r: (r['name'], r['version'], r.get('source')), 'Cargo.lock')
    rustv = run(['rustc', '-vV'], ws); cargo_version = run(['cargo', '--version'], ws)
    vals = dict(line.split(': ', 1) for line in rustv.splitlines() if ': ' in line)
    host, rust_ver = ident(vals.get('host'), 'rustc host'), ident(vals.get('release'), 'rustc version')
    toolchain = file_at(repo, 'rust-toolchain.toml'); locks['rust-toolchain.toml'] = digest(toolchain)
    channel = tomllib.loads(toolchain.read_text(encoding='utf-8'))['toolchain']['channel']
    check(channel == rust_ver and cargo_version.startswith('cargo ' + channel + ' '), f'rustc/cargo do not match pinned {channel}')
    inv.facts['tools'].update({'cargo': cargo_version, 'rustc': rust_ver, 'rustc-host': host})
    metadata = {}
    for target in dict.fromkeys([*args.target, host]):
        cmd = ['cargo', 'metadata', '--locked', '--format-version', '1', '--manifest-path', str(manifest), '--filter-platform', target]
        if args.features:
            cmd += ['--features', ','.join(args.features)]
        if args.no_default_features:
            cmd += ['--no-default-features']
        doc = json.loads(run(cmd, ws), object_pairs_hook=pairs)
        check(Path(doc['workspace_root']).resolve() == ws.resolve(), f'{target}: wrong Cargo workspace/lockfile')
        metadata[target] = doc
    used, edges, root_id = rust_graph(metadata, expected, args.package, host)
    inv.facts['cargoPackage'] = used[root_id][0]['name']
    check(used[root_id][0]['version'] == args.version, 'Cargo production entry and release version differ')
    owned = obj(catalog.get('firstPartyCargo'), 'exact first-party Cargo manifest allowlist')
    shared_doc = tomllib.loads(file_at(repo, 'Cargo.toml').read_text(encoding='utf-8'))['workspace']
    shared = {m.resolve() / 'Cargo.toml' for g in shared_doc['members'] for m in repo.glob(g)}
    shared -= {m.resolve() / 'Cargo.toml' for g in shared_doc.get('exclude', []) for m in repo.glob(g)}
    reviews = obj(catalog.get('cargo'), 'reviewed crates.io licenses'); consumed, ids = set(), {}
    for pkgid, (p, build_only) in sorted(used.items()):
        name = ident(p['name'], 'Cargo name'); ver = ident(p['version'], 'Cargo version')
        source = p.get('source'); lk = (name, ver, source)
        check(lk in lock_rows, f'{name}@{ver}: not in the build workspace lockfile')
        if source is None:
            path = Path(p['manifest_path']).resolve()
            check(path.is_relative_to(repo), f'{name}: unknown outside-repository path source')
            rel = path.relative_to(repo).as_posix()
            check(owned.get(rel) == name and not {'vendor', 'vendorized', 'third-party', 'third_party'} & {s.lower() for s in path.relative_to(repo).parts},
                  f'{name}: path source not explicitly reviewed as first-party: {rel}')
            check(path == file_at(repo, rel) and (rel == 'apps/windows/shell/Cargo.toml' or (path in shared and re.fullmatch(r'crates/[\w-]+/Cargo\.toml', rel))),
                  f'{name}: unknown first-party package location: {rel}')
            key = 'local:' + rel; locks[rel] = digest(path)
            component = Component(key, name, ver, 'NOASSERTION', scope='build' if build_only else 'distributed')
        else:
            check(source == REGISTRY, f'{name}@{ver}: unsupported/unreviewed Cargo source')
            tag = f'{name}@{ver}'; key = 'cargo:' + tag; consumed.add(tag)
            r = obj(reviews.get(tag), f'missing crates.io legal review: {tag}')
            sha = hexsha(lock_rows[lk].get('checksum'), tag + ' lock')
            check(hexsha(r.get('sha256'), tag) == sha, f'{tag}: legal review not for this locked archive')
            scope = 'build' if build_only and r.get('approval') == APPROVAL['build'] else 'distributed'
            license_id = accepted(r, scope, tag)
            if p.get('license'):
                check(license_id == expr(p['license']), f'{tag}: declared license differs from reviewed terms')
            else:
                check(p.get('license_file') or r.get('texts'), f'{tag}: missing upstream license declaration and evidence')
            uri = f'https://static.crates.io/crates/{name}/{name}-{ver}.crate'
            component = Component(key, name, ver, uri, sha, license_id, crate_texts(p, sha, r, input_dir),
                                  'build' if build_only else 'distributed', f'pkg:cargo/{quote(name)}@{quote(ver)}')
        ids[pkgid] = key; inv.add(component)
    check(consumed == reviews.keys(), 'Cargo legal catalog does not exactly match this release graph')
    check(set(owned) == {c[6:] for c in ids.values() if c.startswith('local:')}, 'first-party Cargo allowlist does not match this release graph')
    inv.edge('release', ids[root_id])
    for left, right, build in edges:
        inv.edge(ids[left], ids[right], build)
    return rust_ver


def reachable(roots, children, context):
    seen, pending = set(), list(roots)
    while pending:
        node = pending.pop()
        check(node in children, f'{context}: unknown selected component: {node}')
        if node not in seen:
            seen.add(node); pending.extend(children[node])
    check(seen == children.keys(), f'{context}: unreachable component or missing root')


def android_components(inv, catalog, input_dir, report, roles):
    g = jread(report)
    check(g.get('schemaVersion') == 1 and g.get('configuration') == 'releaseRuntimeClasspath' and g.get('project') == ':app',
          'not a releaseRuntimeClasspath resolver report')
    for k in ('sourceId', 'buildId'):
        check(g.get(k) == inv.facts[k], f'stale Gradle report: {k}')
    tools = obj(g.get('tools'), 'measured Gradle tools')
    for k in ('gradle', 'jdk', 'android-sdk', 'android-build-tools', 'android-ndk', 'android-gradle-plugin', 'cmake'):
        version = ident(tools.get(k), 'Gradle resolved ' + k); role_version(roles, k, version)
        inv.facts['tools'][k] = version
    levels = obj(g.get('sdkLevels'), 'Android SDK levels')
    check(all(type(levels.get(k)) is int and levels[k] > 0 for k in ('min', 'target')), 'missing Android min/target SDK levels')
    inv.facts['tools']['androidSdkLevels'] = levels
    rows = unique(array(g.get('components'), 'resolved Maven components', True), lambda r: string(r.get('coordinate'), 'GAV'), 'resolved GAV')
    reviews = obj(catalog.get('maven'), 'reviewed Maven artifact/terms catalog')
    check(rows.keys() == reviews.keys(), 'Maven GAV set differs from reviewed release runtime closure')
    children = {k: array(r.get('dependencies'), k + ' dependencies') for k, r in rows.items()}
    roots = array(g.get('roots'), 'Gradle graph roots', True); reachable(roots, children, 'Gradle')
    file_keys = {}
    check(VERIFIER_GAV in roots and any(k.startswith('androidx.webkit:webkit:') for k in roots), 'production WebKit/verifier runtime edge missing')
    check(VERIFIER_CRATE in inv.items and inv.items[VERIFIER_CRATE].sha == 'eec689c0bc40ff2458a5977b6619cb718087084a18e02a131c599b62d05e1a5f',
          'verifier AAR must correspond to the pinned crate in the production Android Cargo graph')
    for gav, row in rows.items():
        parts = gav.split(':'); check(len(parts) == 3 and all(re.fullmatch(r'[A-Za-z0-9_.+-]+', s) for s in parts), f'invalid actual GAV: {gav}')
        group, name, version = parts
        r = obj(reviews[gav], gav)
        files = obj(r.get('files'), gav + ' reviewed artifact hashes')
        actual = unique(array(row.get('artifacts'), gav + ' resolved files', True), lambda a: a.get('name'), gav + ' files')
        check(actual.keys() == files.keys(), f'{gav}: mismatched Maven files')
        base = url(r.get('source'), gav).rstrip('/')
        suffix = '/' + group.replace('.', '/') + '/' + name + '/' + version
        if gav == VERIFIER_GAV:
            check(base == VERIFIER_BASE and files == {'rustls-platform-verifier-0.2.0.aar': VERIFIER_SHA}, 'unreviewed local Android AAR')
        else:
            check(base.endswith(suffix) and base[:-len(suffix)] in ('https://dl.google.com/dl/android/maven2', 'https://repo.maven.apache.org/maven2'),
                  f'{gav}: unknown Maven repository or coordinate path')
        docs = sidecars(r, input_dir); file_keys[gav] = []
        for filename, a in actual.items():
            check(str(safe_rel(filename)) == PurePosixPath(filename).name, f'{gav}: invalid Maven filename')
            path = Path(string(a.get('path'), gav + ' resolved path'))
            check(path.is_absolute() and path.is_file() and path.name == filename, f'{gav}: missing live Gradle artifact')
            sha = measured(path, files[filename], gav + '/' + filename)
            check(a.get('sha256') == sha, f'{gav}: stale Gradle artifact bytes')
            usage = a.get('usage'); check(usage in ('runtime', 'metadata'), f'{gav}: unresolved Maven artifact usage')
            check(usage != 'metadata' or filename.endswith('.pom'), f'{gav}: non-POM declared metadata-only')
            scope = 'build' if usage == 'metadata' else 'distributed'
            license_id = accepted(r, 'distributed' if r.get('approval') == APPROVAL['distributed'] else scope, gav)
            key = 'maven:' + gav + '/' + filename; file_keys[gav].append(key)
            inv.add(Component(key, name, version, base + '/' + quote(filename), sha, license_id, docs, scope,
                              f'pkg:maven/{quote(group)}/{quote(name)}@{quote(version)}?type={quote(path.suffix[1:])}'))
    inv.edge(VERIFIER_CRATE, file_keys[VERIFIER_GAV][0])
    for parent, deps in [('release', roots), *children.items()]:
        for child in deps:
            for left in (['release'] if parent == 'release' else file_keys[parent]):
                for right in file_keys[child]:
                    inv.edge(left, right, inv.items[right].scope == 'build')


def oh_deps(manifest):
    for group in ('dependencies', 'dynamicDependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies'):
        for name, spec in obj(manifest.get(group, {}), 'OHPM ' + group).items():
            yield name, string(spec, name + ' OHPM specifier')


def harmony_components(inv, catalog, input_dir, repo, roles, locks):
    base = repo / 'apps/harmony'
    def read(path):
        rel = path.relative_to(repo).as_posix(); path = file_at(repo, rel)
        locks[rel] = digest(path); return ohread(path)
    profile = read(base / 'build-profile.json5')
    products = array(obj(profile.get('app'), 'Harmony app profile').get('products'), 'Harmony products', True)
    product = next((p for p in products if p.get('name') == 'default'), None)
    check(product and product.get('runtimeOS') == 'HarmonyOS', 'missing commercial HarmonyOS default product')
    for k in ('compileSdkVersion', 'targetSdkVersion', 'compatibleSdkVersion'):
        inv.facts['tools']['harmony:' + k] = string(str(product[k]), k)
    sdk = inv.facts['tools']['harmony:compileSdkVersion']
    check(any(v == sdk or v.startswith(sdk + '.') for _, v in roles['harmony-sdk']), 'Harmony SDK review does not match compileSdkVersion')
    modules = [base]
    for module in array(profile.get('modules'), 'Harmony modules', True):
        rel = string(module.get('srcPath'), 'Harmony module').removeprefix('./')
        path = (base / safe_rel(rel)).resolve()
        check(path.is_relative_to(base.resolve()), 'Harmony module escapes source tree'); modules.append(path)
    declarations = []; locked = {}; aliases = collections.defaultdict(set)
    local = obj(catalog.get('firstPartyOh', {}), 'exact local OHPM type-module allowlist')
    local_paths = {file_at(repo, k).parent.resolve(): str(safe_rel(k)) for k in local}
    local_keys = {}; seen_reviews = set(); graph = collections.defaultdict(set); package_deps = []
    reviews = obj(catalog.get('ohpm'), 'OHPM package reviews')
    for directory in modules:
        declarations.extend((directory, name, spec, 'release') for name, spec in oh_deps(read(directory / 'oh-package.json5')))
        lockfile = directory / 'oh-package-lock.json5'
        if directory != base and not lockfile.exists():
            continue  # OHPM workspace may use its single root lock for all modules.
        doc = read(lockfile)
        check(str(doc.get('lockfileVersion')) in ('2', '3', '4'), 'unsupported OHPM lockfileVersion')
        for selector, result in obj(doc.get('specifiers'), 'OHPM lock specifiers').items():
            aliases[selector].add(string(result, 'OHPM resolved selector'))
        for pkg_key, p in obj(doc.get('packages'), 'OHPM lock packages').items():
            obj(p, pkg_key); name = string(p.get('name'), 'OHPM package name'); ver = ident(p.get('version'), name)
            check(re.fullmatch(r'(?:@[\w.-]+/)?[a-zA-Z0-9][\w.-]*', name), 'invalid OHPM package name')
            if p.get('registryType') == 'local':
                raw = string(p.get('resolved'), name + ' local resolution').removeprefix('file:').removeprefix('./')
                folder = (directory / safe_rel(raw)).resolve()
                check(folder in local_paths and '/src/main/cpp/types/' in '/' + local_paths[folder], f'{name}: unreviewed local OHPM source')
                rel = local_paths[folder]; key = 'local:' + rel; manifest = read(folder / 'oh-package.json5')
                check(local[rel] == name == manifest.get('name') and ver == manifest.get('version'), f'{name}: local OHPM identity mismatch')
                check(folder not in local_keys or key == local_keys[folder], 'ambiguous local OHPM package'); local_keys[folder] = key
                if key not in inv.items:
                    inv.add(Component(key, name, ver, 'NOASSERTION'))
                    declarations.extend((folder, n, s, key) for n, s in oh_deps(manifest))
            else:
                check(p.get('registryType') == 'ohpm', f'{name}: unknown OHPM registry type')
                source = url(p.get('resolved'), name + ' OHPM lock origin'); tag = name + '@' + ver; key = 'ohpm:' + tag
                r = obj(reviews.get(tag), 'missing OHPM legal review: ' + tag); seen_reviews.add(tag)
                check(r.get('source') == source, f'{tag}: OHPM source does not match lock')
                a = obj(r.get('artifact'), tag + ' archive'); path = file_at(input_dir, a.get('path'))
                sha = measured(path, a.get('sha256'), tag); integrity = string(p.get('integrity'), tag + ' OHPM integrity')
                m = re.fullmatch(r'(sha256|sha384|sha512)-([A-Za-z0-9+/]+={0,2})', integrity)
                check(m and base64.b64encode(bytes.fromhex(digest(path, m[1]))).decode() == m[2], f'{tag}: OHPM lock integrity differs from actual HAR')
                if key not in inv.items:
                    inv.add(Component(key, name, ver, source, sha, accepted(r, 'distributed', tag), sidecars(r, input_dir)))
                else:
                    check(inv.items[key].sha == sha and inv.items[key].source == source, f'{tag}: conflicting OHPM locks')
            check(pkg_key not in locked or locked[pkg_key] == key, 'conflicting OHPM package key'); locked[pkg_key] = key
            aliases[name + '@' + ver].add(pkg_key)
            package_deps.extend((directory, n, s, key) for n, s in oh_deps(p))
    check(seen_reviews == reviews.keys(), 'OHPM review differs from locked registry packages')
    check(local_paths.keys() == local_keys.keys(), 'unused or missing local OHPM type package review')
    for directory, name, spec, parent in [*declarations, *package_deps]:
        if spec.startswith('file:'):
            raw = spec[5:].removeprefix('./'); folder = (directory / safe_rel(raw)).resolve()
            check(folder in local_keys, f'{name}: local OHPM dependency not in lock'); child = local_keys[folder]
            check(inv.items[child].name == name, f'{name}: local OHPM specifier names a different module')
        else:
            selector = name + '@' + spec
            candidates = {s for s in (aliases.get(selector, set()) | {selector, spec}) if s in locked}
            keys = {locked[s] for s in candidates}
            check(len(keys) == 1, f'{name}: unresolved/ambiguous locked OHPM specifier {spec}')
            child = keys.pop(); check(inv.items[child].name == name, f'{name}: locked alias resolves a different package')
        graph[parent].add(child); inv.edge(parent, child)
    reachable(graph.get('release', set()), {k: graph.get(k, set()) for k in locked.values()}, 'OHPM')
    hvigor = read(base / 'hvigor/hvigor-config.json5')
    for name, version in oh_deps(hvigor):
        check(any(c.name == name and c.version == version and c.scope == 'build' and k.startswith('external:') for k, c in inv.items.items()),
              f'{name}: unreviewed/unpinned Hvigor build plugin')
    for directory in modules:
        for filename in ('package-lock.json', 'pnpm-lock.yaml', 'npm-shrinkwrap.json', 'yarn.lock'):
            check(not (directory / filename).exists(), 'additional npm build graph requires independent resolver support: ' + filename)


def record_locks(repo, platform, catalog, locks):
    paths = {'windows': ['apps/windows/shell/tauri.conf.json', 'apps/windows/shell/installer/hooks.nsh',
        'apps/windows/shell/installer/baseline.nsh', 'apps/windows/shell/installer/notification.nsh',
        'apps/windows/shell/tauri.standalone.conf.json', 'apps/windows/shell/tauri.standalone-baseline.conf.json',
        'apps/windows/shell/installer/standalone.nsh', 'apps/windows/shell/installer/standalone-baseline.nsh'], 'android': ['apps/android/prepare-verifier.py',
        'apps/android/app/build.gradle.kts', 'apps/android/settings.gradle.kts', 'apps/android/gradle/wrapper/gradle-wrapper.properties'],
        'harmony': ['apps/harmony/hvigorfile.ts', 'apps/harmony/entry/hvigorfile.ts']}[platform]
    if platform == 'android':
        for extra in ('app/gradle.lockfile', 'gradle.lockfile', 'gradle/verification-metadata.xml', 'gradle/libs.versions.toml'):
            if (repo / 'apps/android' / extra).is_file():
                paths.append('apps/android/' + extra)
    for path in paths + array(catalog.get('additionalRepositoryLocks', []), 'additionalRepositoryLocks'):
        locks[path] = digest(file_at(repo, path))


def dumps(value):
    return json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True, allow_nan=False) + '\n'


def verify_windows(inv, catalog, root, platform_target, roles):
    # This is the *same* public per-target policy used by candidate.py, not a second list of binary hashes.
    arch = {'x86_64-pc-windows-msvc': 'x64', 'aarch64-pc-windows-msvc': 'arm64'}[platform_target]
    target = 'windows-' + arch
    file = file_at(root, target + '.json')
    measured(file, os.environ.get('NF_POLICY_SHA256'), 'protected Windows release policy')
    policy = jread(file)
    check(policy['target'] == target and policy['version'] == inv.facts['version'] and
          policy['inventory_sha256'] == inv.facts['review']['catalogSha256'], 'Windows target policy does not authorize this catalog')
    inv.facts['review']['targetPolicySha256'] = digest(file)
    for policy_role, role, file_arch in [('bootstrapper', 'webview2-bootstrapper', 'any'), ('runtime', 'webview2-redistributable', arch),
                                         ('loader', 'webview2-loader', arch)]:
        pinned = policy[policy_role]; check(pinned.get('arch') == file_arch, f'{role}: wrong architecture')
        items = [inv.items['external:' + r['id']] for r in catalog['components'] if r['role'] == role]
        check(len(items) == 1, f'{role}: expected exactly one independently reviewed binary')
        c = items[0]
        check(c.sha == measured(file_at(root, pinned['file']), pinned['sha256'], role) and c.source == pinned['source_url'],
              f'{role}: binary or original public source differs from packaging inputs')
        if policy_role == 'runtime':
            check(c.version == pinned['version'], 'standalone runtime version differs from the redistribution review')
    declared = unique([r for r in catalog['components'] if r.get('role') in ('nsis-plugin', 'webview2-loader')],
                      lambda r: string(r.get('member'), 'installer DLL member name'), 'installer DLL members')
    variants = ([('standalone', 'standalone_nsis_components'), ('standalone-baseline', 'standalone_baseline_nsis_components')]
                if inv.facts.get('windowsVariant') in ('standalone', 'standalone-baseline')
                else [('standard', 'nsis_components'), ('baseline', 'baseline_nsis_components')])
    for tier, key in variants:
        aux = policy[key]; aux_file = file_at(root, aux['file']); measured(aux_file, aux['sha256'], 'NSIS component policy')
        spec = jread(aux_file); check(spec.get('kind') == target + '-' + tier and spec.get('schema_version') == 1, 'wrong NSIS member policy')
        dlls = {k: hexsha(v, k) for k, v in obj(spec.get('members'), 'NSIS packaging members').items() if k.lower().endswith('.dll')}
        plugins = {k for k in dlls if k.lower().startswith('$pluginsdir/')}
        check(plugins and declared.keys() == dlls.keys(), 'review did not cover every actual NSIS/WebView2 auxiliary DLL')
        for member, row in declared.items():
            check(row['scope'] == 'distributed' and row['role'] == ('nsis-plugin' if member in plugins else 'webview2-loader') and
                  inv.items['external:' + row['id']].sha == dlls[member], f'{member}: packaging policy and license review do not describe the same DLL')
    tauri = run(['cargo', 'tauri', '--version'], ROOT / 'apps/windows/shell')
    m = re.fullmatch(r'(?:tauri-cli|cargo-tauri) ([\w.+-]+)', tauri)
    check(m, 'could not measure cargo-tauri version'); role_version(roles, 'tauri-bundler', m[1]); inv.facts['tools']['tauri-bundler'] = m[1]


def measure_harmony(inv, roles, repo):
    sdk_home = os.environ.get('DEVECO_SDK_HOME'); check(sdk_home, 'DEVECO_SDK_HOME: licensed HarmonyOS SDK required')
    sdk = Path(sdk_home).resolve() / 'default'
    meta = next((sdk / n for n in ('sdk-pkg.json', 'sdk-package.json') if (sdk / n).is_file()), None)
    check(meta and (sdk / 'hms').is_dir(), 'missing commercial HarmonyOS SDK metadata')
    d = jread(meta)['data']; check('HarmonyOS' in d['displayName'] and 'OpenHarmony' not in d['displayName'] and
            'Release' in (d.get('stage'), d.get('releaseType')), 'not a commercial release SDK')
    version = ident(d.get('version'), 'SDK metadata version'); role_version(roles, 'harmony-sdk', version)
    inv.facts['tools']['harmony-sdk'] = version; inv.facts['tools']['harmonySdkMetadataSha256'] = digest(meta)
    for role, cmd in [('node', 'node'), ('hvigor', 'hvigorw'), ('ohpm', 'ohpm')]:
        exe = shutil.which(cmd); check(exe, f'{cmd} missing from commercial build image')
        text = run([exe, '--version'], repo / 'apps/harmony')
        versions = {v for _, v in roles[role] if re.search(r'(?<![\d.])' + re.escape(v) + r'(?![\d.])', text)}
        check(len(versions) == 1, f'{role}: version on PATH does not match the review'); inv.facts['tools'][role] = versions.pop()


def target_catalog(doc, platform, targets):
    permitted = {PLATFORMS[platform][1]}
    if platform == 'windows':
        permitted.add('aarch64-pc-windows-msvc')
    check(len(targets) == 1 and targets[0] in permitted, 'one supported Rust target is required per release inventory')
    sections = obj(doc.get('targets'), 'per-target review sections')
    check(set(sections) <= permitted, 'review contains targets for another platform')
    return obj(sections.get(targets[0]), 'missing review for ' + targets[0])


def make_documents(inv, version, created):
    facts = inv.facts; name = 'NarraFork Connector (' + facts['platform'] + ')'
    identity = {k: (c.version, c.sha) for k, c in inv.items.items()}
    uid = uuid.uuid5(uuid.NAMESPACE_URL, dumps([facts, identity, sorted(inv.edges)]))
    root = 'SPDXRef-Release'
    ids = {k: 'SPDXRef-' + hashlib.sha256(k.encode()).hexdigest() for k in inv.items}; ids['release'] = root
    spdx_packages = [{'SPDXID': root, 'name': name, 'versionInfo': version, 'downloadLocation': 'NOASSERTION', 'filesAnalyzed': False,
                      'licenseDeclared': 'NOASSERTION', 'licenseConcluded': 'NOASSERTION', 'copyrightText': 'NOASSERTION',
                      'sourceInfo': dumps(facts).strip()}]
    spdx = {'spdxVersion': 'SPDX-2.3', 'SPDXID': 'SPDXRef-DOCUMENT', 'dataLicense': 'CC0-1.0', 'name': name,
            'documentNamespace': 'urn:uuid:' + str(uid), 'creationInfo': {'created': created, 'creators': ['Tool: nf-release-inventory-1']},
            'documentDescribes': [root], 'packages': spdx_packages, 'relationships': []}
    cdx_root = {'type': 'application', 'bom-ref': root, 'name': name, 'version': version}
    cdx = {'bomFormat': 'CycloneDX', 'specVersion': '1.6', 'version': 1, 'serialNumber': 'urn:uuid:' + str(uid),
           'metadata': {'timestamp': created, 'component': cdx_root, 'properties': [{'name': 'nf:build-provenance', 'value': dumps(facts).strip()}]},
           'components': [], 'dependencies': []}
    notices = [name + ' ' + version, 'THIRD-PARTY NOTICES', 'Source: ' + facts['sourceId'], 'Build: ' + facts['buildId'],
               'Source/build-use metadata is not a grant of rights to first-party code.', '']
    extracted = {}; depends = collections.defaultdict(set)
    for key, c in sorted(inv.items.items()):
        sid = ids[key]; package = {'SPDXID': sid, 'name': c.name, 'versionInfo': c.version, 'downloadLocation': c.source,
                                  'licenseDeclared': c.license, 'licenseConcluded': c.license, 'copyrightText': 'NOASSERTION',
                                  'filesAnalyzed': False, 'sourceInfo': key + '; usage: ' + (c.delivery or c.scope)}
        cdx_item = {'bom-ref': sid, 'type': 'library', 'name': c.name, 'version': c.version,
                    'properties': [{'name': 'nf:identity', 'value': key}, {'name': 'nf:usage', 'value': c.scope}]}
        if c.sha:
            cdx_item['properties'].append({'name': 'nf:delivery', 'value': c.delivery or c.scope})
            package['checksums'] = [{'algorithm': 'SHA256', 'checksumValue': c.sha}]
            cdx_item.update({'hashes': [{'alg': 'SHA-256', 'content': c.sha}], 'externalReferences': [{'type': 'distribution', 'url': c.source}]})
            text_body = '\n\n'.join(t.content for t in c.texts if t.kind == 'license')
            if c.license.startswith('LicenseRef-'):
                check(c.license not in extracted or extracted[c.license] == text_body, f'{c.license}: conflicting extracted terms; use a unique LicenseRef')
                extracted[c.license] = text_body
                cdx_item['licenses'] = [{'license': {'name': c.license, 'text': {'contentType': 'text/plain', 'content': text_body}}}]
            else:
                cdx_item['licenses'] = [{'expression': c.license}]
            notices.extend(['=' * 72, key, f'{c.name} {c.version} [{c.delivery or c.scope}]', 'Source: ' + c.source, 'SHA-256: ' + c.sha, 'License: ' + c.license, ''])
            for t in c.texts:
                notices.extend([f'--- {t.kind}: {t.name} ---', t.content, ''])
        if c.purl:
            package['externalRefs'] = [{'referenceCategory': 'PACKAGE-MANAGER', 'referenceType': 'purl', 'referenceLocator': c.purl}]
            cdx_item['purl'] = c.purl
        spdx_packages.append(package); cdx['components'].append(cdx_item)
    for left, right, build in sorted(inv.edges):
        check(left in ids and right in ids, 'inventory relationship to unknown component')
        depends[ids[left]].add(ids[right])
        source, relationship, dest = (right, 'BUILD_DEPENDENCY_OF', left) if build else (left, 'DEPENDS_ON', right)
        spdx['relationships'].append({'spdxElementId': ids[source], 'relationshipType': relationship, 'relatedSpdxElement': ids[dest]})
    if extracted:
        spdx['hasExtractedLicensingInfos'] = [{'licenseId': k, 'extractedText': v} for k, v in sorted(extracted.items())]
    cdx['dependencies'] = [{'ref': i, 'dependsOn': sorted(depends[i])} for i in sorted(ids.values())]
    return dict(zip(NAMES, ('\n'.join(notices) + '\n', dumps(spdx), dumps(cdx))))


def publish(out, documents):
    out.mkdir(parents=True, exist_ok=True)
    check(all(not (out / k).exists() for k in NAMES), 'use a fresh --out; existing inventory is never overwritten')
    with tempfile.TemporaryDirectory(prefix='.inventory-', dir=out) as tmp:
        for k, data in documents.items():
            (Path(tmp) / k).write_bytes(data.encode('utf-8'))
        for k in NAMES:
            (Path(tmp) / k).replace(out / k)


def build(args, repo=ROOT):
    repo = repo.resolve(); platform = args.platform
    check(args.input_root, 'set NF_RELEASE_INPUT_ROOT or pass --input-root')
    input_root = Path(args.input_root).resolve(); input_dir = (input_root / platform).resolve()
    check(not (input_root.is_relative_to(repo) or repo.is_relative_to(input_root)) and input_dir.is_relative_to(input_root), 'review input must be isolated from the checkout')
    out = Path(args.out).resolve(); check(not out.is_relative_to(input_root), 'cannot write under read-only review input root')
    manifest = file_at(input_dir, 'inventory.json'); catalog = jread(manifest)
    check(catalog.get('schemaVersion') == 1 and catalog.get('platform') == platform, 'wrong inventory review schema/platform')
    check(re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', args.source_id), 'a full lowercase source commit ID is required')
    check(run(['git', 'rev-parse', 'HEAD'], repo) == args.source_id, 'source ID does not match build checkout HEAD')
    dirty = run(['git', 'status', '--porcelain=v1', '--untracked-files=normal'], repo)
    check(not dirty, 'release provenance requires a clean source checkout (tracked and untracked sources)')
    ident(args.build_id, 'build ID'); ident(args.version, 'version'); review = obj(catalog.get('review'), 'formal review')
    by = string(review.get('by'), 'reviewer'); reference = string(review.get('reference'), 'review record')
    check(review.get('coverage') == 'complete-resolved-and-independent-materials', 'formal review must cover every external input, its full terms and notices')
    args.target = args.target or [PLATFORMS[platform][1]]
    catalog = target_catalog(catalog, platform, args.target)
    locks = {}; facts = {'platform': platform, 'sourceId': args.source_id, 'buildId': args.build_id, 'version': args.version,
                         'rustTargets': args.target, 'cargoFeatures': args.features, 'cargoDefaultFeatures': not args.no_default_features,
                         'locksSha256': locks, 'tools': {}, 'review': {'by': by, 'reference': reference, 'catalogSha256': digest(manifest)}}
    windows_variant = getattr(args, 'windows_variant', None)
    if platform == 'windows':
        features = {feature for spec in args.features for feature in spec.split(',')}
        standalone = 'standalone' in features
        windows_variant = windows_variant or ('standalone' if standalone else 'standard')
        check(standalone == windows_variant.startswith('standalone'), 'Windows variant and Cargo standalone feature differ')
        facts['windowsVariant'] = windows_variant
    else:
        check(windows_variant is None, '--windows-variant is Windows only')
    inv = Inventory(facts); roles = static_components(inv, catalog, input_dir, platform)
    facts['tools']['reviewedMaterials'] = {r: sorted(set(v for _, v in entries)) for r, entries in roles.items()}
    rust_ver = collect_rust(inv, catalog, input_dir, repo, platform, args, locks); role_version(roles, 'rust-stdlib', rust_ver)
    record_locks(repo, platform, catalog, locks)
    if platform == 'android':
        check(args.gradle_report, 'Android requires --gradle-report from this release build')
        android_components(inv, catalog, input_dir, Path(args.gradle_report), roles)
    elif platform == 'harmony':
        harmony_components(inv, catalog, input_dir, repo, roles, locks)
        measure_harmony(inv, roles, repo)
    else:
        verify_windows(inv, catalog, input_dir, args.target[0], roles)
    check(platform == 'android' or not args.gradle_report, '--gradle-report is Android only')
    epoch = os.environ.get('SOURCE_DATE_EPOCH') or run(['git', 'show', '-s', '--format=%ct', 'HEAD'], repo)
    created = dt.datetime.fromtimestamp(int(epoch), dt.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')
    publish(out, make_documents(inv, args.version, created))
    return len(inv.items)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--platform', choices=PLATFORMS, required=True)
    p.add_argument('--source-id', required=True); p.add_argument('--build-id', required=True); p.add_argument('--version', required=True)
    p.add_argument('--input-root', default=os.environ.get('NF_RELEASE_INPUT_ROOT')); p.add_argument('--out', required=True)
    p.add_argument('--manifest', '--cargo-manifest', dest='manifest', help='repository-relative Cargo.toml used by the build')
    p.add_argument('--package', help='production Cargo package name'); p.add_argument('--target', action='append', metavar='TRIPLE')
    p.add_argument('--features', action='append', default=[]); p.add_argument('--no-default-features', action='store_true')
    p.add_argument('--windows-variant', choices=('standard', 'baseline', 'standalone', 'standalone-baseline'),
                   help='match the Cargo product feature and its independently reviewed Windows NSIS policies')
    p.add_argument('--gradle-report', help='releaseRuntimeClasspath report from inventory.gradle (Android only)')
    args = p.parse_args(argv)
    try:
        count = build(args)
    except (ValueError, OSError, KeyError, TypeError, OverflowError, tarfile.TarError) as e:
        print('INVENTORY BLOCKED: ' + str(e), file=sys.stderr); return 1
    print(f'{args.platform}: {count} components; ' + ', '.join(NAMES)); return 0


if __name__ == '__main__':
    sys.exit(main())
