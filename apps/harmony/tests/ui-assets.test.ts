import { afterEach, describe, expect, test } from 'bun:test';
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';

const workspace = resolve(import.meta.dir, '../../..');
const checker = join(workspace, 'apps/harmony/scripts/ui_assets.py');
const manifestPath = join(workspace, 'apps/harmony/scripts/ui-assets.json');
const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as { files: string[]; source: string; destination: string };
const expected = [
  'account.js', 'desktop-tabs.css', 'desktop-tabs.js', 'downloads.css', 'downloads.js', 'hosted.js', 'index.html', 'model.js', 'mobile-host.js',
  'network.js', 'panes.js', 'policy.js', 'reader.js', 'shortcuts.css', 'shortcuts.js', 'settings.css', 'workbench.css', 'workbench.js',
  ...readdirSync(join(workspace, 'apps/ui/icons')).filter(name => name.endsWith('.svg')).map(name => `icons/${name}`).sort(),
].sort();
const temporary: string[] = [];

function run(root: string, ...args: string[]) {
  return spawnSync('python3', ['-B', checker, '--root', root, ...args], { encoding: 'utf8' });
}
function auditAssets() {
  return spawnSync('python3', ['-B', '-c', "import sys; sys.path.insert(0, 'tools/release'); import package_audit as a; print('\\n'.join(sorted(a.HARMONY_MANAGER_UI)))"],
    { cwd: workspace, encoding: 'utf8' });
}
function fullAssetFixture() {
  const root = mkdtempSync(join(tmpdir(), 'nf-ui-assets-full-'));
  temporary.push(root);
  mkdirSync(join(root, 'apps/harmony/scripts'), { recursive: true });
  mkdirSync(join(root, 'apps/ui'), { recursive: true });
  writeFileSync(join(root, 'apps/harmony/scripts/ui-assets.json'), readFileSync(manifestPath));
  for (const name of manifest.files) {
    const source = join(workspace, 'apps/ui', name);
    mkdirSync(dirname(join(root, 'apps/ui', name)), { recursive: true });
    copyFileSync(source, join(root, 'apps/ui', name));
  }
  const staged = run(root, '--stage');
  if (staged.status !== 0) throw new Error(staged.stderr || staged.stdout);
  return root;
}

function fixture() {
  const root = mkdtempSync(join(tmpdir(), 'nf-ui-assets-'));
  temporary.push(root);
  mkdirSync(join(root, 'apps/harmony/scripts'), { recursive: true });
  mkdirSync(join(root, 'apps/ui/icons'), { recursive: true });
  mkdirSync(join(root, 'apps/harmony/entry/src/main/resources/rawfile/ui/icons'), { recursive: true });
  writeFileSync(join(root, 'apps/harmony/scripts/ui-assets.json'), JSON.stringify({
    schemaVersion: 1, source: 'apps/ui', destination: 'entry/src/main/resources/rawfile/ui', files: ['index.html', 'mobile-host.js', 'icons/layers.svg'],
  }));
  writeFileSync(join(root, 'apps/ui/index.html'), '<script defer src="mobile-host.js"></script><link rel="icon" href="icons/layers.svg">');
  writeFileSync(join(root, 'apps/ui/mobile-host.js'), 'globalThis.localManager = true;\n');
  writeFileSync(join(root, 'apps/ui/icons/layers.svg'), '<svg/>\n');
  for (const name of ['index.html', 'mobile-host.js', 'icons/layers.svg']) {
    writeFileSync(join(root, 'apps/harmony/entry/src/main/resources/rawfile/ui', name), readFileSync(join(root, 'apps/ui', name)));
  }
  return root;
}

afterEach(() => { for (const path of temporary.splice(0)) rmSync(path, { recursive: true, force: true }); });

describe('Harmony local UI asset contract', () => {
  test('manifest is the exact 65-file source set and includes the mobile host script', () => {
    expect(manifest.source).toBe('apps/ui');
    expect(manifest.destination).toBe('entry/src/main/resources/rawfile/ui');
    expect(manifest.files).toHaveLength(65);
    expect([...manifest.files].sort()).toEqual(expected);
    expect(manifest.files.some(name => /(?:^|\/)(?:probe|tests)(?:\/|$)|(?:^|\/)LICENSE$/.test(name))).toBe(false);
    expect(manifest.files).toContain('mobile-host.js');
    expect(readFileSync(join(workspace, 'apps/ui/index.html'), 'utf8')).toContain('src="mobile-host.js"');
    const audit = auditAssets();
    expect(audit.status).toBe(0);
    expect(audit.stdout.trim().split('\n')).toEqual(manifest.files.map(name => `resources/rawfile/ui/${name}`).sort());
    expect(run(workspace, '--source-only').status).toBe(0);
  });

  test('all 65 staged paths and every byte exactly match source', () => {
    const root = fullAssetFixture();
    expect(run(root, '--require-staged').status).toBe(0);
    const bridge = join(root, 'apps/harmony/entry/src/main/resources/rawfile/ui/mobile-host.js');
    writeFileSync(bridge, 'changed');
    expect(run(root, '--require-staged').status).toBe(1);
    expect(run(root, '--stage').status).toBe(0);
    expect(readFileSync(bridge)).toEqual(readFileSync(join(workspace, 'apps/ui/mobile-host.js')));
  });

  test('rejects remote entry points, unlisted source assets, and byte drift', () => {
    const root = fixture();
    const extra = join(root, 'apps/ui/tests/mobile-host.test.cjs');
    mkdirSync(join(root, 'apps/ui/tests'));
    writeFileSync(extra, 'test only');
    expect(run(root, '--source-only').status).toBe(0);
    const index = join(root, 'apps/ui/index.html');
    const original = readFileSync(index, 'utf8');
    writeFileSync(index, `${original}<script src="https://example.invalid/mobile-host.js"></script>`);
    expect(run(root, '--source-only').status).toBe(1);
    writeFileSync(index, original);
    writeFileSync(join(root, 'apps/ui/unreviewed.js'), 'not allowed');
    expect(run(root, '--source-only').status).toBe(1);
    rmSync(join(root, 'apps/ui/unreviewed.js'));
    writeFileSync(join(root, 'apps/harmony/entry/src/main/resources/rawfile/ui/mobile-host.js'), 'changed');
    expect(run(root, '--require-staged').status).toBe(1);
  });

  test('rejects malformed or duplicate manifest paths and linked source files', () => {
    const root = fixture();
    const path = join(root, 'apps/harmony/scripts/ui-assets.json');
    const valid = JSON.parse(readFileSync(path, 'utf8'));
    writeFileSync(path, JSON.stringify({ ...valid, files: [...valid.files, '../escape'] }));
    expect(run(root, '--source-only').status).toBe(1);
    writeFileSync(path, JSON.stringify({ ...valid, files: [...valid.files, 'mobile-host.js'] }));
    expect(run(root, '--source-only').status).toBe(1);
    writeFileSync(path, JSON.stringify(valid));
    symlinkSync(join(root, 'apps/ui/mobile-host.js'), join(root, 'apps/ui/linked.js'));
    expect(run(root, '--source-only').status).toBe(1);
  });

  test('rejects linked or extra staged files before copying and during exact verification', () => {
    const root = fixture();
    const target = join(root, 'apps/harmony/entry/src/main/resources/rawfile/ui/mobile-host.js');
    rmSync(target);
    symlinkSync(join(root, 'apps/ui/mobile-host.js'), target);
    expect(run(root, '--validate-targets').status).toBe(1);
    expect(run(root, '--require-staged').status).toBe(1);
    expect(run(root, '--stage').status).toBe(1);
    rmSync(target);
    writeFileSync(target, readFileSync(join(root, 'apps/ui/mobile-host.js')));
    writeFileSync(join(root, 'apps/harmony/entry/src/main/resources/rawfile/ui/extra.js'), 'unreviewed');
    expect(run(root, '--validate-targets').status).toBe(1);
    expect(run(root, '--require-staged').status).toBe(1);
  });

  test('build entry points stage only before assembly and run source validation', () => {
    const release = readFileSync(join(workspace, 'apps/harmony/scripts/build-hap.ps1'), 'utf8');
    const testBuild = readFileSync(join(workspace, 'apps/harmony/scripts/build-test-hap.ps1'), 'utf8');
    expect(release).toContain("Join-Path $PSScriptRoot 'stage-ui.ps1'");
    expect(release).toContain("Join-Path $PSScriptRoot 'check-host-source.py'");
    expect(release.indexOf("stage-ui.ps1")).toBeLessThan(release.indexOf('assembleHap'));
    expect(testBuild).toContain("Join-Path $PSScriptRoot 'stage-ui.ps1'");
    expect(testBuild).toContain("Join-Path $PSScriptRoot 'check-host-source.py'");
    expect(testBuild.indexOf("stage-ui.ps1")).toBeLessThan(testBuild.indexOf('assembleHap'));
    const stager = readFileSync(join(workspace, 'apps/harmony/scripts/stage-ui.ps1'), 'utf8');
    expect(stager).toContain("Join-Path $PSScriptRoot 'ui_assets.py'");
    expect(stager).toContain('--stage');
    const implementation = readFileSync(join(workspace, 'apps/harmony/scripts/ui_assets.py'), 'utf8');
    expect(implementation).toContain('os.replace(temporary, destination)');
    expect(implementation).toContain('validate_staged(files, required=True)');
    expect(implementation).toContain('_is_reparse');
  });
});
