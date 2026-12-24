import type { ProviderTab } from "../types";

export const PROVIDER_LABELS: Record<ProviderTab, string> = {
  codex: "Codex",
  claude: "Claude",
  antigravity: "Antigravity",
};

/** How the backend's error starts when the app has to be closed for a switch. */
export const RUNNING_GUARD_PREFIX = "Cannot switch accounts while";

export const PROVIDER_TABS: ProviderTab[] = ["codex", "claude", "antigravity"];
