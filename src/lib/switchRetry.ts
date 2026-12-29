export interface PendingSwitch {
  accountId: string;
  sourceId: string | null;
  reopenToken?: string | null;
}

export function switchNeedsLogin(error: unknown): boolean {
  const message = error instanceof Error ? error.message : error;
  return typeof message === "string" && message.startsWith("Sign-in expired: ");
}

// Only resume the specific manual request. Never re-enter the interactive
// switch handler here, which would offer to quit Codex or renew a second time.
export async function retryRenewedSwitch(
  pending: PendingSwitch,
  savedId: string,
  checkProcesses: () => Promise<{ can_switch: boolean } | null>,
  switchIfCurrent: (accountId: string, sourceId: string | null) => Promise<void>,
): Promise<boolean> {
  if (pending.accountId !== savedId || !(await checkProcesses())?.can_switch) return false;
  await switchIfCurrent(savedId, pending.sourceId);
  return true;
}
