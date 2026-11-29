import { BusinessError, screenLock } from '@kit.BasicServicesKit';
import { asset } from '@kit.AssetStoreKit';
import { util } from '@kit.ArkTS';

// The fallback reads only this app's nonsecret constant marker, never an account asset.
const marker = new Uint8Array([78,70,85,76,49]);
function exact(): asset.AssetMap {
  const q: asset.AssetMap = new Map<asset.Tag,asset.Value>();
  q.set(asset.Tag.ALIAS,new util.TextEncoder().encodeInto('nf:screen-lock:marker:v1'));
  return q;
}
let prepared: boolean = false;
async function assetUnlockProof(): Promise<boolean> {
  if (!prepared) {
    const a = exact(); a.set(asset.Tag.SECRET,new Uint8Array(marker));
    a.set(asset.Tag.ACCESSIBILITY,asset.Accessibility.DEVICE_UNLOCKED);
    // Without a configured passcode DEVICE_UNLOCKED by itself can mean merely powered on.
    a.set(asset.Tag.REQUIRE_PASSWORD_SET,true); a.set(asset.Tag.SYNC_TYPE,asset.SyncType.NEVER);
    a.set(asset.Tag.CONFLICT_RESOLUTION,asset.ConflictResolution.THROW_ERROR);
    try { await asset.add(a); } catch(err) { if ((err as BusinessError).code !== 24000003) return false; }
    prepared = true;
  }
  try {
    const q = exact(); q.set(asset.Tag.RETURN_TYPE,asset.ReturnType.ALL);
    const rows = await asset.query(q); if (rows.length !== 1) return false;
    const r = rows[0], content = r.get(asset.Tag.SECRET);
    return r.get(asset.Tag.ACCESSIBILITY) === asset.Accessibility.DEVICE_UNLOCKED && r.get(asset.Tag.REQUIRE_PASSWORD_SET) === true &&
      r.get(asset.Tag.SYNC_TYPE) === asset.SyncType.NEVER && content instanceof Uint8Array && content.length === marker.length && content.every((v:number,i:number) => v===marker[i]);
  } catch(err) { if ((err as BusinessError).code === 24000002) prepared = false; return false; }
}
export async function deviceUnlocked(): Promise<boolean> {
  // isLocked() is a system API. A missing legacy public API is not an affirmative unlock.
  try { const locked = await screenLock.isScreenLocked(); if (locked === true) return false; if (locked === false) return true; } catch {}
  try { return await assetUnlockProof(); } catch { return false; }
}
