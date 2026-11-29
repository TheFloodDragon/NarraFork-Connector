// No preference, caller-provided report, app index or engine version authorizes opening a partition.
export const NO_PROFILE: string = 'BLOCKED_NO_VERIFIED_PERSISTENT_PROFILE';

export function partitionBlock(serverId: string, profile: string): string {
  if (!/^[0-9a-f]{32}$/.test(serverId) || !/^[0-9a-f]{32}$/.test(profile) || serverId === profile) {
    return 'BLOCKED_INVALID_PARTITION_HANDLE';
  }
  return NO_PROFILE;
}

export function canOpenPersistentPartition(serverId: string, profile: string): boolean {
  return partitionBlock(serverId, profile) === '';
}

export async function clearPersistentPartition(serverId: string, profile: string): Promise<boolean> {
  // A future backend needs an exclusive lease, quiescent controllers/workers and a complete,
  // scoped engine erasure receipt. ArkUI unmount alone proves none of these.
  // There is no qualified scoped eraser. Only the allocation ledger (not this adapter) can
  // attest that a partition was never mounted. Never acknowledge an old-profile tombstone here.
  return false;
}
