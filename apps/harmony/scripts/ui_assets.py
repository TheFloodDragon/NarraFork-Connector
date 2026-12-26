#!/usr/bin/env python3
"""Validate the reviewed local UI asset manifest and staged bytes."""
from __future__ import annotations

import argparse
import json
import os
import re
import stat
import sys
import uuid
from html.parser import HTMLParser
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[3]
MANIFEST = ROOT / 'apps/harmony/scripts/ui-assets.json'
SOURCE = ROOT / 'apps/ui'
DESTINATION = ROOT / 'apps/harmony/entry/src/main/resources/rawfile/ui'
EXPECTED_SOURCE = 'apps/ui'
EXPECTED_DESTINATION = 'entry/src/main/resources/rawfile/ui'
PATH_SEGMENT = re.compile(r'[a-z0-9]+(?:[._-][a-z0-9]+)*\Z')
WINDOWS_RESERVED = {'con', 'prn', 'aux', 'nul', *(f'com{n}' for n in range(1, 10)), *(f'lpt{n}' for n in range(1, 10))}


class AssetError(ValueError):
    """A manifest or staging tree violates the approved asset contract."""


def _is_reparse(mode: os.stat_result) -> bool:
    attribute = getattr(stat, 'FILE_ATTRIBUTE_REPARSE_POINT', 0x400)
    return stat.S_ISLNK(mode.st_mode) or bool(getattr(mode, 'st_file_attributes', 0) & attribute)


def _regular_directory(path: Path, *, label: str) -> None:
    try:
        mode = path.lstat()
    except OSError as exc:
        raise AssetError(f'missing {label}: {path}') from exc
    if _is_reparse(mode) or not stat.S_ISDIR(mode.st_mode):
        raise AssetError(f'{label} is a link or non-directory: {path}')


def _regular_file(path: Path, *, label: str) -> None:
    try:
        mode = path.lstat()
    except OSError as exc:
        raise AssetError(f'missing {label}: {path}') from exc
    if _is_reparse(mode) or not stat.S_ISREG(mode.st_mode):
        raise AssetError(f'{label} is a link or non-regular file: {path}')


def _regular_tree(root: Path, *, skip_tests: bool = False) -> dict[str, Path]:
    """List ordinary files without following links or accepting special files."""
    _regular_directory(root, label='asset directory')

    files: dict[str, Path] = {}
    pending = [(root, PurePosixPath())]
    while pending:
        directory, relative = pending.pop()
        try:
            entries = sorted(os.scandir(directory), key=lambda entry: entry.name)
        except OSError as exc:
            raise AssetError(f'cannot read asset directory: {relative.as_posix()}') from exc
        for entry in entries:
            if skip_tests and entry.name == 'tests':
                continue
            child = Path(entry.path)
            rel = relative / entry.name
            try:
                info = entry.stat(follow_symlinks=False)
            except OSError as exc:
                raise AssetError(f'cannot inspect asset path: {rel.as_posix()}') from exc
            if stat.S_ISDIR(info.st_mode) and not _is_reparse(info):
                pending.append((child, rel))
            elif stat.S_ISREG(info.st_mode) and not _is_reparse(info):
                if skip_tests and rel.as_posix() == 'LICENSE':
                    continue
                files[rel.as_posix()] = child
            else:
                raise AssetError(f'asset path is a link or non-regular file: {rel.as_posix()}')
    return files


def _manifest_files(value: object) -> list[str]:
    if not isinstance(value, dict) or set(value) != {'schemaVersion', 'source', 'destination', 'files'}:
        raise AssetError('UI asset manifest has unexpected fields')
    if value['schemaVersion'] != 1 or value['source'] != EXPECTED_SOURCE or value['destination'] != EXPECTED_DESTINATION:
        raise AssetError('UI asset manifest has an unsupported source, destination, or schema version')
    files = value['files']
    if not isinstance(files, list) or not files or any(not isinstance(name, str) for name in files):
        raise AssetError('UI asset manifest files must be a non-empty string array')
    seen: set[str] = set()
    folded: set[str] = set()
    for name in files:
        path = PurePosixPath(name)
        parts = name.split('/')
        if path.is_absolute() or '\\' in name or path.as_posix() != name or any(not PATH_SEGMENT.fullmatch(part) for part in parts):
            raise AssetError(f'unsafe UI asset path: {name!r}')
        if any(part.split('.')[0].casefold() in WINDOWS_RESERVED for part in parts):
            raise AssetError(f'reserved UI asset path: {name!r}')
        if name in seen or name.casefold() in folded:
            raise AssetError(f'duplicate or case-colliding UI asset path: {name!r}')
        seen.add(name)
        folded.add(name.casefold())
    return files


class _HtmlAssets(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.scripts: list[str] = []
        self.local_refs: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        values = dict(attrs)
        if tag.casefold() == 'script' and values.get('src'):
            self.scripts.append(values['src'] or '')
            self.local_refs.append(values['src'] or '')
        if tag.casefold() == 'link' and values.get('href'):
            self.local_refs.append(values['href'] or '')


def validate_source() -> list[str]:
    _regular_directory(ROOT / 'apps', label='apps directory')
    _regular_directory(SOURCE, label='UI source directory')
    try:
        document = json.loads(MANIFEST.read_text(encoding='utf-8'))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise AssetError('cannot read the UI asset manifest as UTF-8 JSON') from exc
    files = _manifest_files(document)
    listed = set(files)
    sources = _regular_tree(SOURCE, skip_tests=True)
    actual = set(sources)
    if listed != actual:
        missing = sorted(actual - listed)
        stale = sorted(listed - actual)
        raise AssetError(f'UI asset manifest differs from apps/ui; unlisted={missing}, missing-source={stale}')

    parser = _HtmlAssets()
    try:
        parser.feed(sources['index.html'].read_text(encoding='utf-8'))
        parser.close()
    except (KeyError, OSError, UnicodeError, ValueError) as exc:
        raise AssetError('cannot inspect the static UI index') from exc
    if parser.scripts.count('mobile-host.js') != 1:
        raise AssetError('index.html must load mobile-host.js exactly once')
    for reference in parser.local_refs:
        if (not reference or reference.startswith(('/', '#', '//')) or ':' in reference
                or '?' in reference or '#' in reference or reference not in listed):
            raise AssetError(f'index.html references an unlisted or non-local asset: {reference!r}')
    return files


def _destination_exists() -> bool:
    """Check the actual package tree, including apps/harmony, before reading or writing it."""
    current = ROOT
    for part in DESTINATION.relative_to(ROOT).parts:
        current = current / part
        try:
            mode = current.lstat()
        except FileNotFoundError:
            return False
        except OSError as exc:
            raise AssetError('cannot inspect the staged UI path') from exc
        if _is_reparse(mode) or not stat.S_ISDIR(mode.st_mode):
            raise AssetError('a staged UI path component is a link or non-directory')
    return True


def validate_destination_targets(files: list[str]) -> None:
    if not _destination_exists():
        return
    existing = _regular_tree(DESTINATION)
    expected = set(files)
    if not set(existing).issubset(expected):
        extra = sorted(set(existing) - expected)
        raise AssetError(f'staged UI contains an unlisted path before copy: {extra}')


def validate_staged(files: list[str], *, required: bool) -> bool:
    if not _destination_exists():
        if required:
            raise AssetError('the staged UI directory is missing')
        return False

    staged = _regular_tree(DESTINATION)
    expected = set(files)
    if set(staged) != expected:
        missing = sorted(expected - set(staged))
        extra = sorted(set(staged) - expected)
        raise AssetError(f'staged UI paths differ from the manifest; missing={missing}, extra={extra}')
    source = _regular_tree(SOURCE, skip_tests=True)
    for name in files:
        try:
            left = source[name].read_bytes()
            right = staged[name].read_bytes()
        except OSError as exc:
            raise AssetError(f'cannot read staged UI asset: {name}') from exc
        if left != right:
            raise AssetError(f'staged UI bytes differ from apps/ui: {name}')
    return True


def _ensure_directory(path: Path) -> None:
    """Create missing destination parents one component at a time without following links."""
    try:
        relative = path.relative_to(ROOT)
    except ValueError as exc:
        raise AssetError('staged UI path escaped the repository') from exc
    current = ROOT
    for part in relative.parts:
        current = current / part
        try:
            current.lstat()
        except FileNotFoundError:
            try:
                current.mkdir()
            except FileExistsError:
                pass
            except OSError as exc:
                raise AssetError('cannot create a staged UI directory') from exc
        _regular_directory(current, label='staged UI directory')


def stage_files(files: list[str]) -> None:
    """Copy exact source bytes into a validated destination tree, safely and repeatably."""
    validate_destination_targets(files)
    _ensure_directory(DESTINATION)
    source = _regular_tree(SOURCE, skip_tests=True)
    for name in files:
        destination = DESTINATION.joinpath(*PurePosixPath(name).parts)
        _ensure_directory(destination.parent)
        if destination.exists() or destination.is_symlink():
            _regular_file(destination, label=f'staged UI target {name}')
        temporary = destination.with_name(f'.nf-ui-stage-{uuid.uuid4().hex}.tmp')
        try:
            data = source[name].read_bytes()
            with temporary.open('xb') as output:
                output.write(data)
                output.flush()
                os.fsync(output.fileno())
            os.replace(temporary, destination)
        except OSError as exc:
            try:
                temporary.unlink(missing_ok=True)
            except OSError:
                pass
            raise AssetError(f'cannot safely stage UI asset: {name}') from exc
    validate_staged(files, required=True)


def main(argv: list[str] | None = None) -> int:
    global ROOT, MANIFEST, SOURCE, DESTINATION
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument('--source-only', action='store_true', help='validate the source and manifest without inspecting staging')
    modes.add_argument('--validate-targets', action='store_true', help='reject staged links, special files, and extra paths before copying')
    modes.add_argument('--require-staged', action='store_true', help='require an exact byte-matched staging tree')
    modes.add_argument('--stage', action='store_true', help='safely copy and verify the exact manifest asset set')
    parser.add_argument('--root', type=Path, default=ROOT, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    ROOT = args.root.resolve()
    MANIFEST = ROOT / 'apps/harmony/scripts/ui-assets.json'
    SOURCE = ROOT / 'apps/ui'
    DESTINATION = ROOT / 'apps/harmony/entry/src/main/resources/rawfile/ui'
    try:
        files = validate_source()
        if args.stage:
            stage_files(files)
            staged = True
        elif args.validate_targets:
            validate_destination_targets(files)
            staged = False
        elif args.source_only:
            staged = False
        else:
            staged = validate_staged(files, required=args.require_staged)
    except AssetError as exc:
        print(f'[ui-assets] {exc}', file=sys.stderr)
        return 1
    detail = 'source manifest verified'
    if staged:
        detail += '; staged files match byte for byte'
    print(f'[ui-assets] {len(files)} exact assets; {detail}')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
