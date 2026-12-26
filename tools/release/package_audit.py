#!/usr/bin/env python3
"""Inspect release candidates, not staging directories. No artifact code is executed.

Inputs and absolute tool paths belong to a protected, isolated release runner.
Cryptographic signer, SDK/channel, provenance and device checks are separate gates.
Only the currently approved component layout is accepted; new layouts need review.
"""
from __future__ import annotations

import argparse
import binascii
import hashlib
import io
import json
import mmap
import os
import re
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import unicodedata
import xml.etree.ElementTree as ET
import zipfile
import zlib
from pathlib import Path

MIB = 1024 * 1024
CHUNK = 64 * 1024
MAX_ENTRIES = 4096
MAX_MOBILE_EXPANDED = 128 * MIB
MAX_STANDARD_EXPANDED = 96 * MIB
MAX_MEMBER = 64 * MIB
MAX_RUNTIME = 512 * MIB
MAX_METADATA = 4 * MIB
MAX_RATIO = 1000
NOTICE = 'THIRD-PARTY-NOTICES.txt'
APP = 'connector-windows.exe'
STANDALONE_APP = 'connector-windows-standalone.exe'
WINDOWS_VARIANTS = ('standard', 'baseline', 'standalone', 'standalone-baseline')
BOOT = 'MicrosoftEdgeWebview2Setup.exe'
LOADER = 'WebView2Loader.dll'
SUMS = 'SHA256SUMS'
KINDS = tuple(f'windows-{a}-{tier}' for tier in ('standard', 'offline') for a in ('x64', 'arm64')) + ('android-arm64', 'harmony-arm64')
MACHINE = {'x64': 0x8664, 'arm64': 0xaa64}
PE_NAMES = {0x14c: 'x86', 0x8664: 'x64', 0xaa64: 'arm64'}
HEX = re.compile(r'[0-9a-f]{64}')


class AuditError(ValueError):
    pass


def require(ok, message):
    if not ok:
        raise AuditError(message)


def strict_object(pairs):
    out = {}
    for k, v in pairs:
        require(k not in out, f'duplicate JSON key: {k!r}')
        out[k] = v
    return out


def json_bytes(data):
    return json.loads(data.decode('utf-8-sig'), object_pairs_hook=strict_object)


def regular(path, cap):
    require(path is not None, 'required input path missing')
    path = Path(path).absolute()
    st = path.lstat()
    require(stat.S_ISREG(st.st_mode) and not getattr(st, 'st_file_attributes', 0) & 0x400,
            f'not a regular non-link input: {path.name}')
    require(0 < st.st_size <= cap, f'input exceeds size limit or is empty: {path.name}')
    return path


def load_json(path, cap=MIB):
    return json_bytes(regular(path, cap).read_bytes())


def digest_file(path):
    h = hashlib.sha256()
    with path.open('rb') as src:
        for b in iter(lambda: src.read(CHUNK), b''):
            h.update(b)
    return h.hexdigest()


def safe_path(raw):
    require(isinstance(raw, str) and 0 < len(raw) <= 384 and raw == unicodedata.normalize('NFKC', raw),
            'invalid or ambiguous member name')
    parts = raw.split('/')
    require(len(parts) <= 18, 'member path too deep')
    for part in parts:
        require(part not in ('', '.', '..') and len(part) <= 160 and part[-1] not in '. '
                and part == part.strip() and not any(c in part for c in '\\:<>|?*"')
                and not any(unicodedata.category(c).startswith('C') for c in part)
                and not re.fullmatch(r'(?i:con|prn|aux|nul|conin\$|conout\$|com[0-9]|lpt[0-9])', part.split('.')[0]),
                f'unsafe member path: {raw!r}')
    return raw


class Names:
    """Track implicit directories too: a/b + A/c is ambiguous on common targets."""
    def __init__(self):
        self.nodes = {}
        self.explicit = set()

    def add(self, name, directory):
        safe_path(name)
        parts = name.split('/')
        for i in range(1, len(parts) + 1):
            path = '/'.join(parts[:i])
            key = path.casefold()
            record = (path, i < len(parts) or directory)
            require(self.nodes.setdefault(key, record) == record, f'file/directory or case collision: {path}')
        require(key not in self.explicit, f'duplicate member: {name}')
        self.explicit.add(key)


class Budget:
    def __init__(self, limit, per_file=MAX_MEMBER):
        self.limit, self.per_file = limit, per_file
        self.expanded = self.entries = 0

    def reserve(self, size, packed=None):
        self.entries += 1
        require(self.entries <= MAX_ENTRIES, 'too many archive entries')
        require(0 <= size <= self.per_file and size <= self.limit - self.expanded,
                'expanded member or aggregate exceeds audit limit')
        if packed is not None:
            require(size <= max(packed, 1) * MAX_RATIO, 'archive expansion ratio exceeds limit')
        self.expanded += size


def exact(src, size):
    data = src.read(size)
    require(len(data) == size, 'truncated archive data')
    return data


def extra_fields(data):
    # 0/D935: zipalign padding. The other supported records contain bounded metadata.
    pos = 0
    while pos+4 <= len(data):
        tag, n = struct.unpack_from('<HH', data, pos)
        pos += 4
        require(n <= len(data)-pos, 'truncated ZIP extra value')
        value = data[pos:pos+n]
        pos += n
        if tag == 0:
            require(not any(value), 'nonzero ZIP alignment padding')
        elif tag == 0xd935:
            require(n >= 2 and not any(value[2:]), 'invalid Android alignment field')
        else:
            require((tag == 0x5455 and n <= 13) or (tag == 0x000a and n <= 32)
                    or (tag == 0x7875 and n <= 19) or (tag == 0xcafe and n == 0),
                    f'unapproved ZIP extra field: {tag:#x}')
    require(not any(data[pos:]), 'truncated ZIP extra field')


def check_gap(data, family):
    if not data:
        return
    # A signed platform ZIP may have a dedicated signature block preceding the CD.
    # Check framing/record coverage only; this deliberately does not authenticate it.
    if family == 'android' and len(data) >= 32 and data.endswith(b'APK Sig Block 42'):
        size = struct.unpack_from('<Q', data, len(data) - 24)[0] + 8
        pad = len(data) - size
        require(0 <= pad < 65536 and not any(data[:pad]) and size >= 32
                and struct.unpack_from('<Q', data, pad)[0] == size - 8, 'invalid APK signing block size')
        pos, end, seen = pad + 8, len(data) - 24, set()
        while pos < end:
            require(end-pos >= 12, 'truncated APK signing block entry')
            n, tag = struct.unpack_from('<QI', data, pos)
            require(4 <= n <= end-pos-8 and tag not in seen and tag in
                    {0x7109871a, 0xf05368c0, 0x1b93ad61, 0x42726577, 0x6dff800d},
                    'unknown/duplicate APK signing block entry or invalid length')
            if tag == 0x42726577:
                require(not any(data[pos+12:pos+8+n]), 'nonzero APK verity padding')
            seen.add(tag)
            pos += 8 + n
        require(bool(seen & {0x7109871a, 0xf05368c0, 0x1b93ad61}), 'missing APK scheme record')
        return
    if family == 'harmony' and len(data) >= 32:
        count, size, magic, version = struct.unpack_from('<IQ16sI', data, len(data) - 32)
        pad = len(data) - size
        require((magic, version) in {(b'HAP Sig Block 42', 2), (b'<hap sign block>', 3)}
                and 0 <= pad < 65536 and not any(data[:pad]) and 1 <= count <= 32
                and size >= count*12 + 32, 'invalid HAP signing block')
        spans, seen = [], set()
        for i in range(count):
            typ, n, off = struct.unpack_from('<III', data, pad + i*12)
            require(n and typ not in seen and typ in
                    {0x20000000, 0x20000001, 0x20000002, 0x20000003, 0x20000004, 0x20000005, 0x30000001, 0x30000002},
                    'unknown/duplicate HAP signing block entry')
            seen.add(typ)
            spans.append((off, off+n))
        pos = count * 12
        for start, end in sorted(spans):
            require(start == pos and end <= size-32, 'unaccounted HAP signing block bytes')
            pos = end
        require(pos == size-32 and bool(seen & {0x20000000, 0x20000004}), 'incomplete HAP signing block')
        return
    raise AuditError('unlisted data between ZIP entries and central directory')


def zip_layout(src, budget, family):
    """Bound the directory before ZipFile allocates it; reconcile both header views."""
    src.seek(0, os.SEEK_END)
    end = src.tell()
    require(end >= 22, 'not a ZIP container')
    src.seek(end - 22)
    sig, disk, startdisk, n, count, cdsize, cd, comment = struct.unpack('<4s4H2IH', exact(src, 22))
    require(sig == b'PK\x05\x06' and disk == startdisk == comment == 0 and n == count
            and 0 < n <= MAX_ENTRIES-budget.entries and cdsize <= MAX_METADATA
            and cd + cdsize == end - 22, 'invalid ZIP directory, trailer, comment or entry limit')
    # Enforce actual record count before ZipFile allocates one object per record.
    src.seek(cd)
    for _ in range(count):
        header = exact(src, 46)
        namelen, extlen, note = struct.unpack_from('<3H', header, 28)
        require(header[:4] == b'PK\x01\x02' and namelen and not note and src.tell()+namelen+extlen <= end-22,
                'invalid ZIP central member record')
        src.seek(namelen+extlen, os.SEEK_CUR)
    require(src.tell() == end-22, 'unaccounted ZIP central directory records')
    # Read only the bounded directory with the standard parser, never extract by a member path.
    with zipfile.ZipFile(src) as zf:
        infos = zf.infolist()
        require(len(infos) == count and zf.start_dir == cd, 'inconsistent ZIP directory count/offset')
    names, records, pos = Names(), [], 0
    for info in sorted(infos, key=lambda v: v.header_offset):
        require(info.header_offset == pos, 'gap, prefix or overlapping ZIP member')
        require(not info.comment and info.compress_type in (0, 8) and not info.flag_bits & ~0x080e,
                'unsupported ZIP flags, comment or compression method')
        require(info.orig_filename == info.filename and info.volume == 0, 'ambiguous or split ZIP member')
        directory = info.is_dir()
        name = info.filename[:-1] if directory else info.filename
        names.add(name, directory)
        mode = stat.S_IFMT(info.external_attr >> 16)
        require(mode in (0, stat.S_IFDIR if directory else stat.S_IFREG) and not info.external_attr & 0x400
                and (directory or not info.external_attr & 0x10), f'link, device or conflicting file type: {name}')
        require(not directory or info.file_size == 0, 'nonempty ZIP directory')
        budget.reserve(info.file_size, info.compress_size)
        extra_fields(info.extra)
        src.seek(pos)
        hdr, _, flags, method, _, _, crc, packed, size, namelen, extlen = struct.unpack('<4s5H3I2H', exact(src, 30))
        raw_name = exact(src, namelen).decode('utf-8' if flags & 0x800 else 'cp437')
        require(hdr == b'PK\x03\x04' and flags == info.flag_bits and method == info.compress_type
                and raw_name == info.orig_filename, 'ZIP local header disagrees with directory')
        extra_fields(exact(src, extlen))
        desc = bool(flags & 8)
        for a, b in ((crc, info.CRC), (packed, info.compress_size), (size, info.file_size)):
            require(a == b or (desc and a == 0), 'ZIP local member size or CRC mismatch')
        offset = src.tell()
        pos = offset + info.compress_size
        require(pos <= cd, 'ZIP member extends outside data area')
        if desc:
            src.seek(pos)
            a = exact(src, 4)
            descriptor = exact(src, 12) if a == b'PK\x07\x08' else a + exact(src, 8)
            require(struct.unpack('<III', descriptor) == (info.CRC, info.compress_size, info.file_size),
                    'invalid ZIP data descriptor')
            pos = src.tell()
        records.append((name, directory, offset, info))
    require(0 <= cd-pos <= MAX_METADATA, 'oversized/unlisted ZIP data')
    src.seek(pos)
    check_gap(exact(src, cd-pos), family)
    return records


def zip_stream(src, offset, info):
    """Measure actual inflater output, including trailing data hidden from ZipExtFile."""
    src.seek(offset)
    remaining, produced, crc = info.compress_size, 0, 0
    decomp = zlib.decompressobj(-15) if info.compress_type == 8 else None
    while remaining:
        block = exact(src, min(CHUNK, remaining))
        remaining -= len(block)
        while block:
            if decomp:
                data = decomp.decompress(block, min(CHUNK, info.file_size-produced+1))
                require(not decomp.unused_data, 'trailing data inside compressed member')
                block = decomp.unconsumed_tail
            else:
                data, block = block, b''
            produced += len(data)
            require(produced <= info.file_size, 'ZIP member inflated past its declared length')
            crc = binascii.crc32(data, crc)
            if data:
                yield data
    require((decomp is None or decomp.eof) and produced == info.file_size and crc == info.CRC,
            'ZIP data stream CRC/length mismatch')


def member(path, data, **attrs):
    return dict(path=path, bytes=len(data), sha256=hashlib.sha256(data).hexdigest(), **attrs)


def check_notice(data):
    require(0 < len(data) <= MAX_METADATA and bool(data.decode('utf-8-sig').strip()) and b'\0' not in data,
            'missing or invalid third-party notices text')


DENIED_PATH = re.compile(r'(?i)(?:^|[/._-])(?:node_modules|nodejs|node|npm|bun|jre|jdk|jvm|chromium|chrome|electron|msedgewebview2|sdk|android-sdk|server|backend|executor|runners?|upstream|spa|webpack|vite|storybook|selenium|playwright|puppeteer|fixtures?|samples?|examples?|debug|debugger|testserver|test|tests|id_rsa)(?=$|[/._-])|\.(?:map|pdb|dSYM|jks|keystore|p12|pfx|pem|key|har|app|aab|aar|jar|asar|nupkg|hsp|tar|gz|xz|zst|7z|rar)$')
SECRET = re.compile(rb'-----BEGIN [^-\r\n]{0,50}PRIVATE KEY(?: BLOCK)?-----|PuTTY-User-Key-File-|openssh-key-v1\x00|AKIA[0-9A-Z]{16}')
ARCHIVE_MAGIC = (b'PK\x03\x04', b'PK\x05\x06', b'PK\x07\x08', b'7z\xbc\xaf\x27\x1c', b'Rar!\x1a\x07', b'\x1f\x8b', b'BZh', b'\xfd7zXZ\x00', b'\x28\xb5\x2f\xfd', b'!<arch>\n', b'MSCF')


def key_container(data):
    # Distinguish a DER private-key container from an ordinary certificate/CMS envelope.
    if len(data) < 6 or data[0] != 0x30:
        return False
    n, pos = data[1], 2
    if n >= 0x80:
        width = n & 0x7f
        if not 1 <= width <= 4:
            return False
        n, pos = int.from_bytes(data[2:2+width], 'big'), 2+width
    inner = data[pos:pos+5]
    return n == len(data)-pos and (inner.startswith((b'\x02\x01\x00', b'\x02\x01\x01'))
                                   and len(inner) >= 4 and inner[3] in (2, 4, 0x30))


def forbidden_bytes(data, role):
    require(not SECRET.search(data) and not key_container(data)
            and not data.startswith((b'\xfe\xed\xfe\xed', b'\xce\xce\xce\xce')), 'private key/credential material found in member')
    if role not in ('modules', 'app', 'bootstrapper', 'runtime', 'loader', 'auxiliary-pe'):
        require(not data.startswith(ARCHIVE_MAGIC) and data[257:263] not in (b'ustar\x00', b'ustar ')
                and not (b'PK\x05\x06' in data and zipfile.is_zipfile(io.BytesIO(data))),
                'unexpected archive inside member')
    if role not in ('app', 'bootstrapper', 'runtime', 'loader', 'auxiliary-pe'):
        require(not data.startswith(b'MZ'), 'unapproved embedded Windows executable')
    if role != 'native':
        require(not data.startswith(b'\x7fELF'), 'ELF appears outside approved ABI library path')
    if role != 'dex':
        require(not data.startswith((b'dex\n', b'cdex')), 'DEX appears outside approved code path')
    require(not data.startswith((b'\xca\xfe\xba\xbe', b'\x00asm', b'#!', b'Microsoft C/C++ MSF')), 'unapproved executable/script/debug payload')


def elf(data, android):
    require(len(data) >= 64 and data[:7] == b'\x7fELF\x02\x01\x01', 'expected 64-bit little-endian ELF')
    typ, machine, version, _, phoff, shoff, _, ehsize, phsize, count, shsize, shcount, shnames = struct.unpack_from('<HHIQQQI6H', data, 16)
    require(typ == 3 and machine == 183 and version == 1 and ehsize == 64 and phsize == 56
            and 0 < count <= 1024 and 64 <= phoff <= len(data)-count*56, 'invalid ELF/ABI (expected AArch64 shared library)')
    alignments, executable = [], False
    for i in range(count):
        typ, flags, offset, vaddr, _, filesz, memsz, align = struct.unpack_from('<II6Q', data, phoff+i*56)
        if typ != 1:
            continue
        require(filesz <= memsz and offset <= len(data) and filesz <= len(data)-offset
                and align > 0 and not align & (align-1) and (offset-vaddr) % align == 0,
                'invalid ELF LOAD extent/alignment')
        if android:
            require(align >= 16384, 'ELF LOAD alignment below 16 KiB')
        alignments.append(align)
        executable |= bool(flags & 1 and filesz)
    require(executable, 'ELF missing executable LOAD segment')
    if shoff or shcount or shnames:
        require(shcount and shnames < shcount and shsize == 64 and 64 <= shoff <= len(data)-shcount*64,
                'invalid ELF section table')
        if shnames:
            pos = shoff+shnames*64
            off, n = struct.unpack_from('<QQ', data, pos+24)
            require(struct.unpack_from('<I', data, pos+4)[0] == 3 and 0 < n <= len(data)-off, 'invalid ELF section names')
            text = data[off:off+n]
            for i in range(shcount):
                idx = struct.unpack_from('<I', data, shoff+i*64)[0]
                require(idx < n and not text.startswith((b'.debug_', b'.zdebug_', b'.debug\0', b'.gnu_debugdata\0'), idx),
                        'ELF includes debug sections or invalid section name')
    require(not any(s in data for s in (b'libnode.so\0', b'libjvm.so\0', b'libelectron.so\0', b'libchromium.so\0')),
            'forbidden bundled runtime in native library')
    return dict(machine='AArch64', load_alignments=alignments)


def pe(data, total=None):
    total = len(data) if total is None else total
    require(len(data) >= 64 and data[:2] == b'MZ', 'expected Windows PE image')
    off = struct.unpack_from('<I', data, 60)[0]
    require(64 <= off <= len(data)-24 and data[off:off+4] == b'PE\0\0', 'invalid PE image header')
    machine, sections, _, _, _, opt, flags = struct.unpack_from('<HHIIIHH', data, off+4)
    p = off + 24
    require(machine in PE_NAMES and 0 < sections <= 96 and flags & 2 and p+opt+40*sections <= len(data), 'invalid PE image sections/machine')
    magic = struct.unpack_from('<H', data, p)[0] if opt >= 2 else 0
    require((machine == 0x14c and magic == 0x10b and opt >= 96)
            or (machine != 0x14c and magic == 0x20b and opt >= 112), 'PE machine and optional header disagree')
    for i in range(sections):
        size, pos = struct.unpack_from('<II', data, p+opt+40*i+16)
        require(not size or (pos <= total and size <= total-pos), 'PE section outside file')
    return machine


APK_LIBS = {'libconnector_app.so', 'libnf_connector_jni.so'}
HAP_LIBS = {'libnf_host.so'}
RESOURCE = r'[A-Za-z0-9_.$+@~-]+'
MANAGER_UI_FILES = (
    'account.js', 'desktop-tabs.css', 'desktop-tabs.js', 'downloads.css', 'downloads.js', 'hosted.js',
    'index.html', 'mobile-host.js', 'model.js', 'network.js', 'panes.js', 'policy.js',
    'reader.js', 'shortcuts.css', 'shortcuts.js', 'settings.css', 'workbench.css', 'workbench.js',
    *(f'icons/{icon}.svg' for icon in (
        'arrow-left', 'arrow-up-right', 'archive-restore', 'between-horizontal-start',
        'book-open', 'check', 'chevron-down', 'chevron-right', 'circle-alert', 'columns-2',
        'contrast', 'ellipsis', 'external-link', 'folder-closed', 'globe', 'grip-vertical',
        'hard-drive', 'inbox', 'info', 'keyboard', 'key-round', 'layers', 'layout-dashboard',
        'log-out', 'menu', 'monitor', 'move-horizontal', 'network', 'palette', 'panel-left',
        'panels-top-left', 'pencil', 'plug', 'plus', 'radio-tower', 'refresh-cw', 'rotate-ccw',
        'save', 'search', 'server', 'settings-2', 'shield-check', 'sliders-horizontal', 'square',
        'trash-2', 'unplug', 'x',
    )),
)
ANDROID_MANAGER_UI = frozenset(f'assets/ui/{name}' for name in MANAGER_UI_FILES)
HARMONY_MANAGER_UI = frozenset(f'resources/rawfile/ui/{name}' for name in MANAGER_UI_FILES)
PNG = b'\x89PNG\r\n\x1a\n'


def mobile_role(name, android, inner=False):
    # Exact app-owned UI inventories may include ordinary names such as `server.svg`.
    # Only approved files, matched byte-for-byte to the protected checkout, may run here.
    manager_ui = ANDROID_MANAGER_UI if android else HARMONY_MANAGER_UI
    if not inner and name in manager_ui:
        return 'local-manager-ui'
    require(not DENIED_PATH.search(name), f'forbidden component name: {name}')
    if android:
        if name in ('AndroidManifest.xml', 'resources.arsc'):
            return 'manifest' if name.endswith('xml') else 'resources'
        if re.fullmatch(r'classes(?:[2-9]|[1-9][0-9]+)?\.dex', name):
            return 'dex'
        if name.removeprefix('lib/arm64-v8a/') in APK_LIBS | {'libc++_shared.so'} and name.startswith('lib/arm64-v8a/'):
            return 'native'
        if name == f'assets/licenses/{NOTICE}':
            return 'notices'
        if re.fullmatch(r'res/(?:'+RESOURCE+r'/)?'+RESOURCE+r'\.(?:xml|png|webp|jpg|jpeg|ttf|otf)', name):
            return 'resource'
        if (re.fullmatch(r'META-INF/(?:MANIFEST\.MF|[A-Za-z0-9_-]{1,8}\.(?:SF|RSA|DSA|EC))', name)
                or re.fullmatch(r'META-INF/(?:androidx\.[A-Za-z0-9_.-]+\.version|[A-Za-z0-9_.-]+\.kotlin_module|kotlinx_coroutines_[a-z_]+\.version)', name)
                or name == 'META-INF/com/android/build/gradle/app-metadata.properties'
                or name in ('assets/dexopt/baseline.prof', 'assets/dexopt/baseline.profm')):
            return 'sdk-metadata'
    else:
        if not inner and name == 'module.json':
            return 'manifest'
        if not inner and name == 'modules.zip':
            return 'modules'
        if name in (f'resources/rawfile/{NOTICE}', f'rawfile/{NOTICE}'):
            return 'notices'
        if name in ('ets/modules.abc', 'modules.abc'):
            return 'abc'
        if name in ('resources.index', 'pkgContextInfo.json', 'pack.info', 'ets/pkgContextInfo.json'):
            return 'resources'
        if name.removeprefix('libs/arm64-v8a/') in HAP_LIBS | {'libc++_shared.so'} and name.startswith('libs/arm64-v8a/'):
            return 'native'
        if re.fullmatch(r'resources/(?:base/)?(?:media/connector_icon\.(?:png|svg)|profile/main_pages\.json)', name):
            return 'resource'
    raise AuditError(f'unapproved {"APK" if android else "HAP"} member: {name}')


def android_manifest(data):
    require(len(data) >= 8 and struct.unpack_from('<HHI', data) == (3, 8, len(data)), 'expected compiled Android manifest (AXML)')
    strings, pos, root, tags, manifests = None, 8, None, [], 0
    def string(idx):
        require(strings is not None and idx < len(strings), 'invalid Android manifest string index')
        return strings[idx]
    while pos < len(data):
        require(pos+8 <= len(data), 'truncated Android manifest chunk')
        kind, hdr, n = struct.unpack_from('<HHI', data, pos)
        require(8 <= hdr <= n <= len(data)-pos, 'invalid Android manifest chunk length')
        chunk = memoryview(data)[pos:pos+n]
        if kind == 1:
            require(strings is None and hdr >= 28, 'invalid manifest string pool')
            cnt, styles, flags, start, style_start = struct.unpack_from('<5I', chunk, 8)
            end = style_start or n
            require(cnt < 65536 and hdr+4*(cnt+styles) <= start <= end <= n, 'unsafe Android string table')
            strings, decoded_size = [], 0
            def length(at, step):
                require(at+step <= end, 'invalid manifest string length')
                v = int.from_bytes(chunk[at:at+step], 'little')
                at += step
                marker = 1 << (8*step-1)
                if v & marker:
                    require(at+step <= end, 'invalid long manifest string length')
                    v = ((v & (marker-1)) << (8*step)) | int.from_bytes(chunk[at:at+step], 'little')
                    at += step
                return v, at
            for i in range(cnt):
                off = start + struct.unpack_from('<I', chunk, hdr+i*4)[0]
                if flags & 0x100:
                    _, off = length(off, 1)
                    size, off = length(off, 1)
                    width, encoding = 1, 'utf-8'
                else:
                    size, off = length(off, 2)
                    width, encoding = 2, 'utf-16le'
                to = off + size*width
                require(to+width <= end and not any(chunk[to:to+width]), 'invalid manifest string boundary')
                decoded_size += to-off
                require(decoded_size <= MAX_METADATA, 'oversized expanded Android string pool')
                strings.append(bytes(chunk[off:to]).decode(encoding))
        elif kind == 0x102:
            require(hdr == 16 and hdr+20 <= n, 'invalid manifest element header')
            _, tag, off, size, cnt = struct.unpack_from('<IIHHH', chunk, hdr)
            tag = string(tag)
            require(off >= 20 and size == 20 and hdr+off+size*cnt <= n, 'invalid manifest attributes')
            if not tags:
                manifests += 1
                require(tag == 'manifest' and manifests == 1, 'invalid manifest root')
            tags.append(tag)
            require(len(tags) <= 128, 'Android manifest nesting limit')
            for i in range(cnt):
                ns, key, raw, vsize, res0, typ, val = struct.unpack_from('<IIIHBBI', chunk, hdr+off+size*i)
                key = string(key)
                require(vsize == 8 and res0 == 0, 'invalid Android attribute value')
                if tag == 'manifest' and key == 'package':
                    require(root is None and ns == 0xffffffff and typ == 3, 'invalid package attribute')
                    root = string(val)
                if (tag == 'application' and key in ('debuggable', 'testOnly')) or (tag == 'profileable' and key == 'shell'):
                    require(typ == 0x12 and val == 0, f'debug/test APK attribute: {key}')
        elif kind == 0x103:
            require(hdr == 16 and n >= 24 and tags and tags.pop() == string(struct.unpack_from('<I', chunk, 20)[0]),
                    'unbalanced Android manifest element')
        else:
            require(kind in (0x180, 0x100, 0x101, 0x104), 'unknown Android manifest chunk')
        pos += n
    require(not tags and root == 'dev.narrafork.connector', 'unexpected Android application ID or incomplete manifest')
    return root


def verify_mobile_data(data, role, name, android):
    forbidden_bytes(data, role)
    if role == 'local-manager-ui':
        prefix = 'assets/ui/' if android else 'resources/rawfile/ui/'
        require(name in (ANDROID_MANAGER_UI if android else HARMONY_MANAGER_UI), 'unknown local manager asset')
        source = Path(__file__).resolve().parents[2] / 'apps/ui' / name.removeprefix(prefix)
        require(data == regular(source, MAX_METADATA).read_bytes(), f'local manager asset mismatch: {name}')
        return {}
    if role in ('manifest', 'sdk-metadata') or name.endswith(('.json', '.svg')):
        require(0 < len(data) <= MAX_METADATA, 'empty or oversized platform metadata')
    if role == 'sdk-metadata':
        if name.endswith('.version'):
            require(re.fullmatch(rb'[0-9][A-Za-z0-9._+:-]{0,90}\s*', data), 'invalid SDK version resource')
        elif name.endswith('.properties'):
            pairs = [x.split('=', 1) for x in data.decode('ascii').splitlines() if x.strip() and not x.startswith(('#', '!'))]
            require(pairs and all(len(p) == 2 and p[0] in ('appMetadataVersion', 'androidGradlePluginVersion')
                                  and re.fullmatch(r'[0-9][A-Za-z0-9._+-]{0,90}', p[1]) for p in pairs), 'invalid AGP metadata')
        elif name.endswith('.kotlin_module'):
            require(len(data) >= 16 and 1 <= int.from_bytes(data[:4], 'big') <= 8, 'invalid Kotlin metadata')
        elif name.endswith(('.prof', '.profm')):
            require(data[:4] == (b'pro\0' if name.endswith('.prof') else b'prm\0') and data[4:7].isdigit(), 'invalid baseline profile')
        elif name.endswith(('.RSA', '.EC', '.DSA')):
            require(data[:1] == b'0' and b'\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x07\x02' in data[:40], 'not a CMS signature envelope')
        else:
            require(data.startswith(b'Manifest-Version: ' if name.endswith('.MF') else b'Signature-Version: '), 'invalid v1 manifest')
    if role == 'notices':
        check_notice(data)
    if role == 'native':
        return elf(data, android)
    if role == 'manifest':
        if android:
            return dict(application_id=android_manifest(data))
        doc = json_bytes(data)
        require(isinstance(doc, dict) and isinstance(doc.get('module'), dict) and doc['module'].get('type') == 'entry'
                and isinstance(doc.get('app'), dict) and doc['app'].get('bundleName') == 'org.narrafork.connector',
                'unexpected HAP bundle identity or missing entry module')
        for record in (doc, doc.get('app', {}), doc['module']):
            require(isinstance(record, dict) and all(record.get(k, False) is False for k in ('debug', 'debuggable', 'testOnly')),
                    'debug/test HAP manifest')
    if role == 'dex':
        require(len(data) >= 112 and re.fullmatch(rb'dex\n0(?:3[5-9]|4[01])\x00', data[:8])
                and struct.unpack_from('<I', data, 32)[0] == len(data)
                and struct.unpack_from('<I', data, 40)[0] == 0x12345678
                and data[12:32] == hashlib.sha1(data[32:]).digest()
                and struct.unpack_from('<I', data, 8)[0] == zlib.adler32(data[12:]), 'invalid DEX payload')
    if role == 'abc':
        require(len(data) >= 32 and data[:8] == b'PANDA\0\0\0', 'not Ark bytecode')
    if name == 'resources.index':
        require(len(data) >= 136 and bool(re.fullmatch(rb'Restool(?:V2)? [0-9][.0-9a-zA-Z-]*\x00+', data[:128])),
                'invalid Harmony resource index header')
        size, keys = struct.unpack_from('<II', data, 128)
        require(136 <= size <= len(data) and (data.startswith(b'RestoolV2') or size == len(data)) and keys <= len(data)//12,
                'invalid Harmony resource index bounds')
    if name.endswith('resources.arsc'):
        require(len(data) >= 12 and struct.unpack_from('<H', data)[0] == 2 and struct.unpack_from('<I', data, 4)[0] == len(data),
                'invalid Android resource table')
    if role in ('resource', 'resources'):
        ext = name.rpartition('.')[2]
        if ext == 'json' or name == 'pack.info':
            doc = json_bytes(data)
            if name.endswith('/main_pages.json'):
                require(doc == {'src': ['pages/Index']}, 'unexpected ArkUI release page list')
        elif ext == 'svg':
            require(b'<!' not in data and b'<?' not in data.lstrip()[5:], 'unexpected SVG declarations')
            try:
                tree = ET.fromstring(data)
            except ET.ParseError as e:
                raise AuditError('invalid SVG icon') from e
            require(tree.tag == '{http://www.w3.org/2000/svg}svg' and all(
                e.tag in {'{http://www.w3.org/2000/svg}'+k for k in ('svg', 'g', 'rect', 'path')} and
                set(e.attrib) <= {'width', 'height', 'viewBox', 'rx', 'ry', 'x', 'y', 'd', 'fill', 'transform'} and
                not (e.text or '').strip() and not (e.tail or '').strip() for e in tree.iter()), 'unexpected active SVG/icon content')
        elif ext == 'png':
            require(data.startswith(PNG) and data.endswith(b'IEND\xaeB`\x82'), 'invalid PNG resource')
        elif ext in ('jpg', 'jpeg'):
            require(data.startswith(b'\xff\xd8') and data.endswith(b'\xff\xd9'), 'invalid JPEG resource')
        elif ext == 'webp':
            require(data[:4] == b'RIFF' and data[8:12] == b'WEBP' and int.from_bytes(data[4:8], 'little')+8 == len(data), 'invalid WebP resource')
        elif ext == 'xml' and android:
            require(len(data) >= 8 and struct.unpack_from('<HHI', data) == (3, 8, len(data)), 'unexpected non-AXML Android resource')
        elif ext in ('otf', 'ttf'):
            require(data[:4] in (b'OTTO', b'\0\x01\0\0', b'ttcf'), 'invalid font resource')
    return {}


def record_component(components, key, rec):
    require(key not in components, f'duplicate logical component: {key}')
    components[key] = rec


def mobile_archive(path, android, components, inventory):
    budget = Budget(MAX_MOBILE_EXPANDED)
    def visit(src, inner=False):
        family = None if inner else ('android' if android else 'harmony')
        records = zip_layout(src, budget, family)
        files = {n for n, directory, _, _ in records if not directory}
        manager_ui = ANDROID_MANAGER_UI if android else HARMONY_MANAGER_UI
        if not inner and files & manager_ui:
            require(manager_ui <= files, 'incomplete local manager inventory')
        for name, directory, offset, info in records:
            if directory:
                require(not DENIED_PATH.search(name) and any(f.startswith(name+'/') for f in files), 'unapproved empty archive directory')
                list(zip_stream(src, offset, info))
                continue
            role = mobile_role(name, android, inner)
            if android and role == 'native':
                require(info.compress_type == 0 and offset % 16384 == 0, 'native library must be stored and 16 KiB ZIP-aligned')
            data = b''.join(zip_stream(src, offset, info))
            logical = ('modules.zip!/' if inner else '') + name
            rec = member(logical, data, packed_bytes=info.compress_size, **verify_mobile_data(data, role, name, android))
            if role in ('manifest', 'notices', 'modules'):
                record_component(components, role, rec)
            elif role in ('native', 'dex', 'abc'):
                record_component(components, name.rsplit('/', 1)[-1], rec)
            if role == 'modules':
                visit(io.BytesIO(data), True)
            inventory.append(rec)
    with path.open('rb') as src:
        visit(src)
    require('notices' in components and 'manifest' in components, 'missing platform manifest or third-party notices')
    if android:
        require({'classes.dex'} | APK_LIBS <= components.keys(), 'missing required release DEX or application/JNI library')
    else:
        require('modules.abc' in components and bool(HAP_LIBS & components.keys()), 'missing required Ark bytecode or app native library')
    return budget


def tool_path(path):
    require(path and Path(path).is_absolute(), 'trusted tool path must be absolute')
    path = Path(path).resolve(strict=True)
    require(path.is_file() and os.access(path, os.X_OK), f'trusted tool unavailable: {path}')
    return str(path)


def bounded_tool(args, cwd, cap, timeout=60, sink=None):
    """No shell, interactive prompts or extraction to archive-controlled paths."""
    proc = subprocess.Popen(args, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    buffers, errors = [bytearray(), bytearray()], []
    def drain(pipe, consume, maximum):
        count = 0
        try:
            with pipe:
                for chunk in iter(lambda: pipe.read(CHUNK), b''):
                    count += len(chunk)
                    require(count <= maximum, 'trusted tool exceeded output limit')
                    consume(chunk)
        except (OSError, ValueError) as exc:
            errors.append(str(exc))
            proc.kill()
    threads = [threading.Thread(target=drain, args=(pipe, consume, lim), daemon=True)
               for pipe, consume, lim in ((proc.stdout, sink or buffers[0].extend, cap), (proc.stderr, buffers[1].extend, CHUNK))]
    for t in threads:
        t.start()
    try:
        proc.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
        errors.append('trusted tool timed out')
    finally:
        for t in threads:
            t.join(timeout=3)
    require(not errors and all(not t.is_alive() for t in threads), '; '.join(errors) or 'trusted tool pipe did not close')
    require(proc.returncode == 0, f'{Path(args[0]).name}: exit {proc.returncode}: {bytes(buffers[1][:512]).decode("utf-8", "replace")}')
    return bytes(buffers[0])


def check_nsis_image(data):
    machine = pe(data)
    p = struct.unpack_from('<I', data, 60)[0] + 24
    sections = struct.unpack_from('<H', data, p-18)[0]
    opt = struct.unpack_from('<H', data, p-4)[0]
    image_end = 0
    for i in range(sections):
        n, pos = struct.unpack_from('<II', data, p+opt+40*i+16)
        if n:
            image_end = max(image_end, pos+n)
    # NSIS firstheader: flags, magic+NullsoftInst, inflated header length, archive length.
    marker = data.find(b'\xef\xbe\xad\xdeNullsoftInst', image_end)
    off = marker-4
    require(image_end > 0 and image_end <= off < image_end+65536 and not any(data[image_end:off])
            and off+28 <= len(data), 'expected an NSIS installer overlay after the PE image')
    header_len, archive_len = struct.unpack_from('<II', data, off+20)
    require(0 < header_len <= 8*MIB and 28 < archive_len <= len(data)-off, 'invalid NSIS archive bounds')
    end = off+archive_len
    dirs = p + (96 if machine == 0x14c else 112)
    cert, certsize = (0, 0)
    if dirs+40 <= p+opt and struct.unpack_from('<I', data, dirs-4)[0] >= 5:
        cert, certsize = struct.unpack_from('<II', data, dirs+32)
    if cert or certsize:
        require(end <= cert <= end+7 and cert % 8 == 0 and not any(data[end:cert]) and certsize >= 8
                and cert+certsize == len(data), 'unaccounted data outside NSIS and PE certificate table')
        pos = cert
        while pos < len(data):
            require(pos+8 <= len(data), 'truncated PE certificate entry')
            n, revision, typ = struct.unpack_from('<IHH', data, pos)
            require(8 < n <= len(data)-pos and revision == 0x200 and typ == 2, 'invalid PE certificate framing')
            to = pos+((n+7)//8)*8
            require(to <= len(data) and not any(data[pos+n:to]), 'invalid certificate padding')
            pos = to
    else:
        require(end == len(data), 'unlisted trailing data after NSIS archive')
    flags = struct.unpack_from('<I', data, off)[0]
    require(not flags & ~0x0e, 'unsupported NSIS stub or uninstaller flags')
    return machine, end


NSIS_AUX = re.compile(r'(?:\$INSTDIR/)?(?:Uninstall\.exe|WebView2Loader\.dll)|\[NSIS\]\.nsi|\$PLUGINSDIR/(?:System|nsDialogs|UserInfo|InstallOptions|Banner|LangDLL|StartMenu|Splash|nsis_tauri_utils|nsExec|UAC|ShellLink)\.dll', re.I)
NSIS_UI_BITMAPS = {'$PLUGINSDIR/modern-wizard.bmp', '$PLUGINSDIR/modern-header.bmp'}


def auxiliary_refs(path, arch, tier):
    if not path:
        return {}
    policy = load_json(path, CHUNK)
    require(isinstance(policy, dict) and set(policy) == {'schema_version', 'kind', 'members'}
            and policy['schema_version'] == 1 and policy['kind'] == f'windows-{arch}-{tier}'
            and isinstance(policy['members'], dict) and len(policy['members']) <= 16, 'invalid NSIS component policy')
    for name, sha in policy['members'].items():
        safe_path(name)
        require((NSIS_AUX.fullmatch(name) or name in NSIS_UI_BITMAPS) and isinstance(sha, str) and HEX.fullmatch(sha),
                f'unapproved NSIS policy member: {name}')
    return policy['members']


def nsis_role(name, refs, runtime_name, app_name=APP):
    if name in (app_name, '$INSTDIR/'+app_name):
        return 'app'
    if name in (LOADER, '$INSTDIR/'+LOADER):
        return 'loader'
    if runtime_name:
        if name == '$PLUGINSDIR/'+runtime_name:
            return 'runtime'
    elif name in (BOOT, '$INSTDIR/'+BOOT, '$PLUGINSDIR/'+BOOT, '$TEMP/'+BOOT):
        return 'bootstrapper'
    if name in (NOTICE, '$INSTDIR/'+NOTICE):
        return 'notices'
    require(name in refs, f'unapproved NSIS component: {name}')
    if name in NSIS_UI_BITMAPS:
        return 'auxiliary-bitmap'
    return 'auxiliary-pe' if name.lower().endswith(('.exe', '.dll')) else 'auxiliary-script'


def parse_slt(data):
    # The technical listing is produced by the runner's 7z from this PE, not supplied by a caller.
    lines = data.decode('utf-8-sig').replace('\r\n', '\n').split('\n')
    require(lines.count('----------') == 1, 'invalid 7z technical list delimiter')
    split = lines.index('----------')
    header = lines[:split]
    require(sum(line.casefold() == 'type = nsis' for line in header) == 1
            and not any('(uninstall)' in line.casefold() for line in header), '7z did not identify a single NSIS installer')
    for line in header:
        low = line.lower()
        require(not low.startswith(('error', 'warning', 'tail size = ', 'offset = ')), '7z reported NSIS warning/error or unaccounted bytes')
    records, row = [], {}
    allowed = {'Path', 'Size', 'Packed Size', 'Modified', 'Accessed', 'Created', 'Attributes', 'Folder', 'Method',
               'Solid', 'Block', 'Offset', 'CRC', 'Encrypted', 'Characteristics', 'Symbolic Link', 'Hard Link', 'Reparse Point', 'Alternate Stream'}
    for line in lines[split+1:] + ['']:
        if not line:
            if row:
                require('Path' in row and len(records) < 32, 'missing NSIS member path or too many NSIS members')
                records.append(row)
                row = {}
            continue
        key, sep, value = line.partition(' = ')
        require(sep and key in allowed and key not in row, 'malformed or unknown 7z member metadata')
        row[key] = value
    require(records, 'empty NSIS installer')
    return records


def assert_reference(data, path, name):
    require(path.stat().st_size == len(data), f'{name} differs from independent reference')
    with path.open('rb') as src:
        for off in range(0, len(data), CHUNK):
            require(data[off:off+CHUNK] == src.read(CHUNK), f'{name} differs from independent reference')
        require(not src.read(1), f'{name} reference changed during comparison')


def windows_installer(path, arch, args, work, components, inventory, baseline=False, variant=None):
    tier = variant or ('baseline' if baseline else 'standard')
    require(tier in WINDOWS_VARIANTS and baseline == (tier in ('baseline', 'standalone-baseline')),
            'inconsistent Windows application variant or WebView2 tier')
    app_name = STANDALONE_APP if tier in ('standalone', 'standalone-baseline') else APP
    tool = tool_path(args.seven_zip)
    app = regular(args.baseline_app if baseline else args.verified_app, MAX_MEMBER)
    loader = regular(args.loader, MAX_MEMBER)
    payload = regular(args.runtime, MAX_RUNTIME) if baseline else regular(args.bootstrapper, MAX_MEMBER)
    runtime_name = f'MicrosoftEdgeWebView2RuntimeInstaller{arch.upper()}.exe' if baseline else None
    require(not baseline or payload.name == runtime_name, 'incorrect standalone reference filename/architecture')
    refs = auxiliary_refs(args.baseline_nsis_components if baseline else args.nsis_components, arch, tier)
    payload_role = 'runtime' if baseline else 'bootstrapper'
    independent = {'app': app, 'loader': loader, payload_role: payload}
    # Do not allocate the full offline image. Exclude only the checked Authenticode
    # tail from the 7z view; the signed delivery itself is always hashed unchanged.
    view = Path(work) / (tier + '-nsis.exe')
    with path.open('rb') as src, mmap.mmap(src.fileno(), 0, access=mmap.ACCESS_READ) as image, view.open('xb') as dst:
        machine, archive_end = check_nsis_image(image)
        for off in range(0, archive_end, CHUNK):
            dst.write(image[off:min(off+CHUNK, archive_end)])
    opts = ['-tNsis', '-sccUTF-8', '-bd', '-bsp0', '-spd', '--']
    rows = parse_slt(bounded_tool([tool, 'l', '-slt', *opts, str(view)], work, MIB))
    names, files, dirs, used = Names(), [], [], set()
    for row in rows:
        raw = row['Path']
        name = raw.replace('\\', '/')
        attr = row.get('Attributes', '')
        directory = row.get('Folder') == '+' or attr.startswith('D')
        names.add(name, directory)
        require(all(row.get(key, '') in ('', '-') for key in ('Encrypted', 'Symbolic Link', 'Hard Link', 'Reparse Point', 'Alternate Stream'))
                and not re.search(r'(?:^|\s)[lbcps][rwx-]{9}|[Ll]|reparse', attr), 'link/encrypted/special NSIS member')
        require(row.get('Characteristics', '') in ('', '-'), 'unsupported NSIS member characteristics')
        if directory:
            require(row.get('Size') in (None, '', '0'), 'nonempty NSIS directory')
            dirs.append(name)
            continue
        role = nsis_role(name, refs, runtime_name, app_name)
        size = row.get('Size', '')
        require(size == '' or re.fullmatch('[0-9]{1,10}', size), 'invalid 7z member size')
        files.append((name, raw, role, int(size) if size else None))
    require(all(any(n.startswith(d+'/') for n, *_ in files) for d in dirs), 'unapproved empty NSIS directory')
    budget = Budget(MAX_STANDARD_EXPANDED + (payload.stat().st_size if baseline else 0), MAX_RUNTIME if baseline else MAX_MEMBER)
    for d in dirs:
        budget.reserve(0)
    for name, raw, role, declared in files:
        limit = min(budget.limit-budget.expanded, payload.stat().st_size if role == 'runtime' else MAX_MEMBER)
        if declared is not None:
            require(declared <= limit, 'NSIS listing exceeds expanded limit')
        # NSIS solid archives may omit member sizes. Bound and compare actual extraction.
        command = [tool, 'x', '-so', *opts, str(view), raw]
        if role == 'runtime':
            h = hashlib.sha256()
            with payload.open('rb') as src:
                m = pe(src.read(MIB), payload.stat().st_size)
                require(m in (MACHINE[arch], 0x14c), 'standalone runtime wrapper has opposite 64-bit machine')
                src.seek(0)
                def compare(block):
                    require(block == src.read(len(block)), 'embedded standalone runtime differs from independent reference')
                    h.update(block)
                bounded_tool(command, work, limit, timeout=300, sink=compare)
                n = src.tell()
                require(n and not src.read(1) and declared in (None, n), 'truncated/mismatched standalone runtime')
            budget.reserve(n)
            rec = dict(path=name, bytes=n, sha256=h.hexdigest(), matches_reference=True, wrapper_machine=PE_NAMES[m])
            record_component(components, role, rec)
            inventory.append(rec)
            continue
        data = bounded_tool(command, work, limit)
        require(data and (declared is None or len(data) == declared), f'empty/mismatched 7z extracted member: {name}')
        budget.reserve(len(data))
        forbidden_bytes(data, role)
        rec = member(name, data)
        if role in ('app', 'bootstrapper', 'loader', 'auxiliary-pe'):
            m = pe(data)
            rec['machine'] = PE_NAMES[m]
            if role in ('app', 'loader'):
                require(m == MACHINE[arch], f'wrong PE machine in {name}')
        if role == 'notices':
            check_notice(data)
        if role == 'auxiliary-bitmap':
            require(54 <= len(data) <= 2*MIB and data[:2] == b'BM' and int.from_bytes(data[2:6], 'little') == len(data)
                    and 14 < int.from_bytes(data[10:14], 'little') <= len(data), 'invalid NSIS wizard bitmap')
        if role in independent:
            assert_reference(data, independent[role], name)
            rec['matches_reference'] = True
        if role.startswith('auxiliary') or (role == 'loader' and name in refs):
            require(rec['sha256'] == refs[name], f'NSIS auxiliary member differs from protected digest: {name}')
            used.add(name)
        if not role.startswith('auxiliary'):
            record_component(components, role, rec)
        inventory.append(rec)
    require({'app', 'loader', payload_role, 'notices'} <= components.keys(), 'missing application, loader, WebView2 installer or third-party notices')
    require(len({components[k]['sha256'] for k in independent}) == len(independent) and used == refs.keys(),
            'missing NSIS policy member or indistinguishable Windows components')
    return dict(entry_count=budget.entries, expanded_bytes=budget.expanded, nsis_stub_machine=PE_NAMES[machine])


def checksums(data, expected):
    require(len(data) <= 4096, 'oversized offline checksum manifest')
    lines = data.decode('utf-8').replace('\r\n', '\n').removesuffix('\n').split('\n')
    seen = {}
    for line in lines:
        m = re.fullmatch(r'([0-9a-fA-F]{64}) [ *]([^/\\\r\n]+)', line)
        require(m and m[2] not in seen, 'invalid or duplicate offline checksum entry')
        seen[m[2]] = m[1].lower()
    require(seen == expected, 'offline checksum manifest does not match the actual members')


def top(inventory):
    return sorted(inventory, key=lambda r: (-r['bytes'], r['path']))[:10]


def windows_offline(path, arch, args, work, components, inventory):
    standard, runtime = regular(args.standard, 20*MIB), regular(args.runtime, MAX_RUNTIME)
    require(standard.name.endswith(f'-{arch}-setup.exe') and
            runtime.name == f'MicrosoftEdgeWebView2RuntimeInstaller{arch.upper()}.exe', 'incorrect offline reference filename/architecture')
    cap = standard.stat().st_size + runtime.stat().st_size + 5*MIB
    require(path.stat().st_size <= cap, 'offline suite exceeds exact reference bytes + 5 MiB')
    entry = regular(args.baseline_installer, cap)
    prefix = standard.name.removesuffix('-setup.exe')
    require(path.name == prefix+'-offline.zip' and entry.name == prefix+'-baseline.exe', 'wrong Baseline filename/architecture')
    safe_path(entry.name)
    expected, manifest = {}, None
    budget = Budget(entry.stat().st_size+4096, cap)
    with path.open('rb') as src:
        rows = zip_layout(src, budget, None)
        require(len(rows) == 2 and {r[0] for r in rows} == {entry.name, SUMS},
                'offline ZIP must contain exactly the signed Baseline and checksum file at root')
        for name, directory, offset, info in rows:
            require(not directory and info.compress_type == zipfile.ZIP_STORED, 'non-stored or directory entry found in offline suite')
            chunks = zip_stream(src, offset, info)
            if name == SUMS:
                require(info.file_size <= 4096, 'oversized checksum manifest')
                manifest = b''.join(chunks)
                rec = member(name, manifest)
                record_component(components, 'checksum_manifest', rec)
            else:
                require(info.file_size == entry.stat().st_size, f'{name} differs from reference length')
                h = hashlib.sha256()
                with entry.open('rb') as other:
                    for block in chunks:
                        require(block == other.read(len(block)), f'{name} differs from independent reference')
                        h.update(block)
                    require(not other.read(1), 'offline reference changed during comparison')
                expected[name] = h.hexdigest()
                rec = dict(path=name, bytes=info.file_size, sha256=h.hexdigest(), matches_reference=True)
                record_component(components, 'baseline', rec)
            rec['packed_bytes'] = info.compress_size
            inventory.append(rec)
    checksums(manifest, expected)
    # The small, independently audited standard installer remains the budget anchor;
    # it is not executed or shipped inside the offline medium.
    standard_parts, standard_files = {}, []
    windows_installer(standard, arch, args, work, standard_parts, standard_files)
    inner, nested = {}, []
    inside = windows_installer(entry, arch, args, work, inner, nested, baseline=True)
    require(digest_file(entry) == expected[entry.name] and inner['runtime']['sha256'] != standard_parts['bootstrapper']['sha256']
            and all(inner[k]['sha256'] == standard_parts[k]['sha256'] for k in ('loader', 'notices')),
            'Baseline reference changed or contains the incorrect WebView2 distribution, loader or notices')
    for key, rec in inner.items():
        components[key] = dict(rec, path=entry.name+'!/'+rec['path'])
    return dict(entry_count=budget.entries, expanded_bytes=budget.expanded, limit_bytes=cap,
                standard_budget_reference=dict(bytes=standard.stat().st_size, sha256=digest_file(standard)),
                nested_baseline=dict(**inside, bytes=entry.stat().st_size, sha256=expected[entry.name], top10=top(nested)))


def budget_gate(report, baseline, explanation):
    size = report['bytes']
    require(size <= report['limit_bytes'], 'artifact exceeds hard release limit')
    target = report['target_bytes']
    report['above_target'] = target is not None and size > target
    reason = explanation.strip() if explanation is not None else ''
    require(len(reason) <= 4096, 'oversized release explanation')
    report['explanation'] = reason or None
    report['baseline'] = None
    if baseline:
        prev = load_json(baseline)
        require(isinstance(prev, dict) and prev.get('schema_version') == 1 and prev.get('status') == 'pass'
                and prev.get('kind') == report['kind'] and prev.get('signing_profile') == report['signing_profile']
                and type(prev.get('bytes')) is int and prev['bytes'] > 0
                and isinstance(prev.get('sha256'), str) and HEX.fullmatch(prev['sha256']),
                'baseline is not a passed report for the same platform, architecture and signing profile')
        delta = size - prev['bytes']
        growth = delta > MIB and delta*10 > prev['bytes']
        report['baseline'] = dict(bytes=prev['bytes'], sha256=prev['sha256'], delta_bytes=delta,
                                  growth_requires_explanation=growth)
        require(not growth or reason, 'growth exceeds both 10% and 1 MiB without explanation')
    require(not report['above_target'] or reason, 'above size target: provide --explanation')


def inspect(args, report):
    kind = args.kind
    android, harmony = kind == 'android-arm64', kind == 'harmony-arm64'
    mobile, offline = android or harmony, kind.endswith('-offline')
    path = regular(args.artifact, MAX_RUNTIME+25*MIB)
    n = path.stat().st_size
    report.update(artifact=path.name, bytes=n, sha256=digest_file(path), target_bytes=None if offline else (16 if mobile else 12)*MIB,
                  limit_bytes=None if offline else (25 if mobile else 20)*MIB)
    require(re.fullmatch(r'[A-Za-z0-9._:@/+ -]{1,200}', args.signing_profile), 'invalid signing profile identifier')
    expected_ext = '.apk' if android else '.hap' if harmony else '.zip' if offline else '.exe'
    require(path.suffix.lower() == expected_ext, f'{kind} requires a {expected_ext} release artifact')
    require(not DENIED_PATH.search(path.name), 'non-release artifact filename')
    if not offline:
        require(n <= report['limit_bytes'], 'artifact exceeds hard release limit')
    components, inventory = report['components'], []
    offline_refs = (args.standard, args.runtime, args.baseline_installer, args.baseline_app, args.baseline_nsis_components)
    with tempfile.TemporaryDirectory(prefix='connector-audit-') as work:
        if mobile:
            require(not any((*offline_refs, args.loader, args.seven_zip, args.nsis_components, args.verified_app, args.bootstrapper)),
                    'unexpected Windows reference for mobile candidate')
            require(android or not args.zipalign, 'zipalign is only used for APKs')
            budget = mobile_archive(path, android, components, inventory)
            report.update(entry_count=budget.entries, expanded_bytes=budget.expanded)
            if android:
                bounded_tool([tool_path(args.zipalign), '-c', '-P', '16', '4', str(path)], work, CHUNK)
                report['zipalign_16k'] = 'pass'
        else:
            require(not args.zipalign, 'unexpected Android tool for Windows candidate')
            arch = kind.split('-')[1]
            if offline:
                report.update(windows_offline(path, arch, args, work, components, inventory))
            else:
                require(not any(offline_refs), 'offline input does not belong in a standard audit')
                report.update(windows_installer(path, arch, args, work, components, inventory))
    report['top10'] = top(inventory)
    require(path.stat().st_size == n and digest_file(path) == report['sha256'], 'artifact changed during inspection')
    budget_gate(report, args.baseline, args.explanation)


def parser():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--kind', choices=KINDS, required=True)
    p.add_argument('--artifact', required=True, help='actual signed candidate file, never a staging directory')
    p.add_argument('--output', required=True, help='machine-readable size/content audit report (written on failure too)')
    p.add_argument('--baseline', help='protected previous same-kind/signing-profile size report')
    p.add_argument('--signing-profile', default='release', help='verified signer/channel identity from the separate signing gate')
    p.add_argument('--explanation', help='size-target and/or baseline-growth attribution')
    p.add_argument('--seven-zip', help='trusted absolute 7z executable, required for both Windows tiers')
    p.add_argument('--verified-app', help='independently signed, protected same-architecture application PE')
    p.add_argument('--bootstrapper', help='separately authenticated Microsoft Evergreen bootstrapper reference')
    p.add_argument('--loader', help='separately authenticated app-local Microsoft loader for this architecture')
    p.add_argument('--baseline-installer', help='independently signed Baseline NSIS reference (offline only)')
    p.add_argument('--baseline-app', help='independently signed application from the offline bundling pass')
    p.add_argument('--baseline-nsis-components', help='protected Baseline-specific NSIS auxiliary policy')
    p.add_argument('--nsis-components', help='optional protected path/hash policy for known NSIS auxiliaries')
    p.add_argument('--standard', help='matching signed standard installer reference (offline only)')
    p.add_argument('--runtime', help='Microsoft-signed architecture-specific standalone installer reference (offline only)')
    p.add_argument('--zipalign', help='trusted absolute Android build-tools zipalign, required for APK')
    return p


def main(argv=None):
    args = parser().parse_args(argv)
    target = Path(args.output).absolute()
    try:
        inputs = (args.artifact, args.standard, args.runtime, args.baseline, args.verified_app, args.bootstrapper,
                  args.loader, args.baseline_installer, args.baseline_app, args.baseline_nsis_components,
                  args.nsis_components, args.zipalign, args.seven_zip)
        require(not target.is_symlink() and all(target.resolve() != Path(v).resolve() for v in inputs if v),
                'report destination overlaps an input or is a link')
    except (OSError, ValueError) as exc:
        print(f'package-audit: {exc}', file=sys.stderr)
        return 1
    report = dict(schema_version=1, kind=args.kind, status='fail', signing_profile=args.signing_profile,
                  signature_status='not_checked', components={}, top10=[])
    try:
        inspect(args, report)
        report['status'] = 'pass'
    except (AuditError, OSError, ValueError, struct.error, zipfile.BadZipFile, zlib.error, RecursionError, OverflowError, NotImplementedError) as exc:
        report['error'] = str(exc)
        print(f'package-audit: {exc}', file=sys.stderr)
    tmp = None
    try:
        with tempfile.NamedTemporaryFile('w', encoding='utf-8', newline='\n', dir=target.parent, delete=False) as f:
            tmp = f.name
            json.dump(report, f, ensure_ascii=True, indent=2, allow_nan=False)
            f.write('\n')
        os.replace(tmp, target)
    except OSError as exc:
        print(f'package-audit: cannot write report: {exc}', file=sys.stderr)
        return 1
    finally:
        if tmp:
            Path(tmp).unlink(missing_ok=True)
    return 0 if report['status'] == 'pass' else 1


if __name__ == '__main__':
    sys.exit(main())
