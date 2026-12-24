import type { ProviderTab } from "../types";

export const PROVIDER_LABELS: Record<ProviderTab, string> = {
  codex: "Codex",
  claude: "Claude",
  antigravity: "Antigravity",
};

export const PROVIDER_TABS: ProviderTab[] = ["codex", "claude", "antigravity"];
