import type { ProviderProcessInfo } from "../types";

/** Reuse the previous snapshot when a periodic process check found no change. */
export function keepProcessInfo(previous: ProviderProcessInfo | null, next: ProviderProcessInfo) {
  return previous &&
    previous.can_switch === next.can_switch &&
    previous.count === next.count &&
    previous.background_count === next.background_count &&
    previous.pids.length === next.pids.length &&
    previous.pids.every((pid, index) => pid === next.pids[index])
    ? previous
    : next;
}
