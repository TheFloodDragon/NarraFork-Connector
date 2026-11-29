import { describe, expect, test } from 'bun:test';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { canOpenPersistentPartition, clearPersistentPartition, partitionBlock, NO_PROFILE } from '../entry/src/main/ets/web/PersistentPartition';
import { checkRows, parseLog } from '../scripts/check-web-receipts';
import { nextPhase, observation, pathFor, PROBE_BUNDLE, PROBE_ORIGIN } from '../probe/entry/src/main/ets/probe/PersistentProtocol.ets' with { type: 'ts' };
import type { ProbeReceipt } from '../probe/entry/src/main/ets/probe/PersistentProtocol.ets';

const hex = (n: number) => n.toString(16).padStart(32,'0');
function fixture(): ProbeReceipt[] {
  return ['seed','seed','warm','warm','cold','cold','empty','preserve'].map((phase,n) => {
    const index = 1 - n % 2, own = (index ? 'A' : 'B').repeat(5);
    const boot = [5,6,5,6,7,8,9,8][n];
    return {v:1, kind:'app-clone-fixture', bundle:PROBE_BUNDLE, run:hex(0), sandbox:hex(n === 6 ? 3 : index + 1),
      boot:hex(boot), doc:hex(10+n), index, pid:100+boot, web:0, api:26, os:'test-only', engine:0, origin:PROBE_ORIGIN,
      mount:pathFor(index), phase, before:['seed','empty'].includes(phase) ? '-----' : own,
      after:phase === 'empty' ? '-----' : own, started:100*n+1, ended:100*n+2, detached:true};
  });
}

describe('unqualified production binding', () => {
  test('never acknowledges open or erase, even after all clone observations', async () => {
    expect(checkRows(fixture())).toBe('OBSERVED_APP_CLONE_ONLY');
    for (const pair of [[hex(1),hex(2)],[hex(1),hex(1)],['',''],['../other',hex(2)],[hex(1),'not-a-handle']]) {
      expect(canOpenPersistentPartition(pair[0],pair[1])).toBe(false);
      expect(await clearPersistentPartition(pair[0],pair[1])).toBe(false);
    }
    expect(partitionBlock(hex(1),hex(2))).toBe(NO_PROFILE);
    expect(partitionBlock(hex(1),hex(1))).toBe('BLOCKED_INVALID_PARTITION_HANDLE');
  });
  test('production pane and adapter do not contain even a dormant default controller, eraser or bridge', () => {
    const dir = join(import.meta.dir,'../entry/src/main/ets/web');
    for (const name of readdirSync(dir).filter(f => /\.(ets|ts)$/.test(f))) {
      expect(readFileSync(join(dir,name),'utf8')).not.toMatch(/@kit\.ArkWeb|\bWeb\s*\(|registerJavaScriptProxy|runJavaScript|deleteAllData|clearAllCookies|deleteOrigin|loadUrl\(|from ['"][^'"]*probe/i);
    }
    const evidence = JSON.parse(readFileSync(join(dir,'arkweb-evidence.json'),'utf8'));
    expect(evidence.commercialSdkCompileEvidence).toBeNull();
    expect(evidence.physicalDeviceEvidence).toBeNull();
  });
});

describe('strict input and current-document checks', () => {
  test('reads only tagged local diagnostics, never arbitrary HTTP input or account data', () => {
    const rows = fixture(), text = rows.map(r => 'test/NFP1 NF_P1 '+JSON.stringify(r)).join('\r\n');
    expect(checkRows(parseLog('unrelated\n'+text))).toBe('OBSERVED_APP_CLONE_ONLY');
    expect(() => parseLog('NF_P1 {')).toThrow('BLOCKED_RECEIPT');
    expect(() => parseLog('x'.repeat(1024*1024+1))).toThrow('BLOCKED_INPUT_SIZE');
    expect(() => checkRows(parseLog(''))).toThrow('BLOCKED_INCOMPLETE');
  });
  test.each([
    ['BLOCKED_RECEIPT', (r: ProbeReceipt[])=>Object.assign(r[2],{extra:'reject'})],
    ['BLOCKED_RECEIPT', (r: ProbeReceipt[])=>r[3].detached=false],
    ['BLOCKED_RECEIPT', (r: ProbeReceipt[])=>r[1].mount='/mount-a/index.html'],
    ['BLOCKED_RECEIPT', (r: ProbeReceipt[])=>r[0].origin='https://different.invalid'],
    ['BLOCKED_DOCUMENT_REUSED', (r: ProbeReceipt[])=>r[1].doc=r[0].doc],
    ['BLOCKED_MIXED_RUN', (r: ProbeReceipt[])=>r[2].run=hex(85)],
    ['BLOCKED_SANDBOX', (r: ProbeReceipt[])=>r[6].sandbox=r[0].sandbox],
    ['BLOCKED_SANDBOX', (r: ProbeReceipt[])=>r[7].sandbox=r[6].sandbox],
    ['BLOCKED_LIFECYCLE', (r: ProbeReceipt[])=>r[4].pid=r[2].pid],
    ['BLOCKED_LIFECYCLE', (r: ProbeReceipt[])=>r[5].boot=r[3].boot],
    ['BLOCKED_PROCESS_IDENTITY', (r: ProbeReceipt[])=>r[6].boot=r[0].boot],
    ['BLOCKED_ORDER', (r: ProbeReceipt[])=>r[3].started=r[2].ended],
    ['FAIL_CROSS_READ', (r: ProbeReceipt[])=>r[1].before='----A'],
    ['FAIL_A_RETAINED', (r: ProbeReceipt[])=>r[6].before='A----'],
    ['FAIL_B_CHANGED', (r: ProbeReceipt[])=>r[7].after='BBBB-'],
    ['BLOCKED_STORE_UNAVAILABLE', (r: ProbeReceipt[])=>r[4].before='!AAAA'],
    ['FAIL_NOT_PERSISTENT', (r: ProbeReceipt[])=>r[5].after='-----']
  ] as [string,(r:ProbeReceipt[])=>unknown][])('%s', (code, mutate) => {
    const r = fixture(); mutate(r); expect(() => checkRows(r)).toThrow(code);
  });
  test('a confirmed leak survives an interrupted run', () => {
    const r = fixture().slice(0,2); r[1].before='!!A!!'; expect(()=>checkRows(r)).toThrow('FAIL_CROSS_READ');
  });
  test('defaults to non-destructive checks, does not restart or continue a completed run', () => {
    expect(nextPhase(1,[],false)).toBe('seed'); expect(nextPhase(1,[],true)).toBe('empty');
    expect(nextPhase(0,[],true)).toBe('seed'); expect(nextPhase(1,[fixture()[6]],false)).toBe('');
    expect(observation('warm',0,'BBBBB','?????')).toBe('FAIL_NOT_PERSISTENT');
    expect(() => pathFor(5)).toThrow('BLOCKED_APP_INDEX');
  });
});
