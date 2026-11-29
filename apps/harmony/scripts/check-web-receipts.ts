// Host-side reader for the networkless app-clone diagnostic. It never contacts a device.
import { readFileSync, statSync } from 'node:fs';
import { PROBE_ORIGIN, PROBE_BUNDLE, validTag, pathFor, observation } from '../probe/entry/src/main/ets/probe/PersistentProtocol.ets' with { type: 'ts' };
import type { ProbeReceipt } from '../probe/entry/src/main/ets/probe/PersistentProtocol.ets';

const keys = 'v kind bundle run sandbox boot doc index pid web os api engine origin mount phase before after started ended detached'.split(' ').sort().join(',');
const order: [number, string][] = [[1,'seed'],[0,'seed'],[1,'warm'],[0,'warm'],[1,'cold'],[0,'cold'],[1,'empty'],[0,'preserve']];
const max = 1024 * 1024;

function block(code: string): never { throw new Error(code); }
function int(n: number, min: number): boolean { return Number.isSafeInteger(n) && n >= min; }

function validate(r: ProbeReceipt): void {
  if (!r || typeof r !== 'object' || Object.keys(r).sort().join(',') !== keys || r.v !== 1 ||
    r.kind !== 'app-clone-fixture' || r.bundle !== PROBE_BUNDLE || r.api !== 26 || r.origin !== PROBE_ORIGIN ||
    (r.index !== 1 && r.index !== 0) || r.mount !== pathFor(r.index) || r.detached !== true ||
    ![r.run,r.sandbox,r.boot,r.doc].every(s => typeof s === 'string' && validTag(s)) ||
    !int(r.pid,1) || !int(r.web,0) || !int(r.engine,0) || !int(r.started,1) || !int(r.ended,r.started) ||
    typeof r.os !== 'string' || !/^[a-zA-Z0-9._ /():\-]{1,160}$/.test(r.os) ||
    typeof r.phase !== 'string' || !order.some(([i,p]) => i === r.index && p === r.phase) ||
    typeof r.before !== 'string' || typeof r.after !== 'string' ||
    !/^[-AB?!]{5}$/.test(r.before) || !/^[-AB?!]{5}$/.test(r.after)) block('BLOCKED_RECEIPT');
}

export function checkRows(rows: ProbeReceipt[]): string {
  if (rows.length > order.length) block('BLOCKED_COUNT');
  for (const r of rows) validate(r);
  // Never bury a documented cross-read behind an incomplete trace or an unrelated store failure.
  for (const r of rows) {
    if (observation(r.phase, r.index, r.before, r.after) === 'FAIL_CROSS_READ') block('FAIL_CROSS_READ');
  }
  if (rows.length !== order.length) block('BLOCKED_INCOMPLETE');
  const root = rows[0];
  if (new Set(rows.map(r=>r.doc)).size !== rows.length) block('BLOCKED_DOCUMENT_REUSED');
  for (let n = 0; n < rows.length; n++) {
    const r = rows[n];
    if (r.run !== root.run || r.os !== root.os || r.engine !== root.engine) block('BLOCKED_MIXED_RUN');
    if (r.index !== order[n][0] || r.phase !== order[n][1] || (n > 0 && r.started <= rows[n-1].ended)) block('BLOCKED_ORDER');
    const verdict = observation(r.phase, r.index, r.before, r.after);
    if (verdict !== '') block(verdict);
  }
  const [a,b,aw,bw,ac,bc,empty,preserve] = rows;
  if (new Set([a.sandbox,b.sandbox,empty.sandbox]).size !== 3 ||
    [aw,ac].some(r => r.sandbox !== a.sandbox) || [bw,bc,preserve].some(r => r.sandbox !== b.sandbox)) block('BLOCKED_SANDBOX');
  for (const [seed, warm, cold] of [[a,aw,ac],[b,bw,bc]]) {
    if (warm.boot !== seed.boot || warm.pid !== seed.pid || cold.boot === warm.boot || cold.pid === warm.pid) block('BLOCKED_LIFECYCLE');
  }
  if (new Set([a.boot,b.boot,ac.boot,bc.boot,empty.boot]).size !== 5 ||
    empty.pid === ac.pid || [a.boot,aw.boot,ac.boot,empty.boot].includes(preserve.boot)) block('BLOCKED_PROCESS_IDENTITY');
  return 'OBSERVED_APP_CLONE_ONLY';
}

export function parseLog(data: string): ProbeReceipt[] {
  if (Buffer.byteLength(data) > max) block('BLOCKED_INPUT_SIZE');
  const rows: ProbeReceipt[] = [];
  for (const line of data.split(/\r?\n/)) {
    const pos = line.indexOf('NF_P1 ');
    if (pos < 0) continue;
    const text = line.slice(pos+6).trim();
    if (text.length > 2048 || rows.length >= order.length) block('BLOCKED_RECEIPT');
    try { rows.push(JSON.parse(text)); } catch { block('BLOCKED_RECEIPT'); }
  }
  return rows;
}

export const steps = `只在已授权的专用 HarmonyOS 7 API 26 测试机运行。不适用于生产连接器。\n1. 用商业 SDK 构建、签名独立 probe HAP；保存 HAP 哈希及设备/系统/内核版本。仅安装 org.narrafork.connector.m0probe，系统设置为它启用一个分身。无分身支持即阻断。\n2. 启用本包 NFP1 日志采集，保持设备时钟不变。用原应用 B 生成批次，原样填入分身 A。不要进入普通窗对照。按顺序：A 写、B 写、A 关窗重开、B 关窗重开。各步完成后再继续。\n3. 完全停止两个测试应用进程，再分别从启动器打开；不要删除数据。A 冷读、B 冷读。\n4. 只删除系统测试分身 A（索引 1），勿卸载主应用或清原应用数据。重建分身 1，输入原批次，选择删后重建，先核对 A 为空，再到未删除的原应用 B 核对 B 保留。\n5. 用本程序校验同一设备、同一批次的 8 条 NF_P1 日志：bun apps/harmony/scripts/check-web-receipts.ts <hilog.txt>。失败或中断不补造记录。结果只描述所给日志，不能认定来源、签名或生产可用。`;

if (import.meta.main) {
  try {
    const file = process.argv[2];
    if (file === '--steps') console.log(steps);
    else {
      if (process.argv.length !== 3 || !file || statSync(file).size > max) block('BLOCKED_INPUT');
      const outcome = checkRows(parseLog(readFileSync(file, 'utf8')));
      console.log(`${outcome}; SOURCE=SUPPLIED_TRACE; PRODUCTION=BLOCKED`);
    }
  } catch (e) {
    const message = e instanceof Error && /^(FAIL|BLOCKED)_[A-Z_]+$/.test(e.message) ? e.message : 'BLOCKED_INPUT';
    console.error(`${message}; PRODUCTION=BLOCKED`); process.exitCode = 1;
  }
}
