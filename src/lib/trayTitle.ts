import type { ProviderTab } from "../types";
import { invokeBackend, isTauriRuntime } from "./platform.ts";

/** What the text of the tray is about. */
export interface TrayTitle {
  limits: "auto" | "session" | "week" | "both";
  /** Only the app whose tab was selected last, whatever `hidden_apps` says. */
  follows_tab: boolean;
  hides_tab_name: boolean;
  hidden_apps: ProviderTab[];
}

export function toggleTrayApp(hidden: ProviderTab[], app: ProviderTab): ProviderTab[] {
  return hidden.includes(app) ? hidden.filter((other) => other !== app) : [...hidden, app];
}

/** With a single app there is nothing to choose, unless an earlier choice may hide it. */
export function hasTrayAppChoice(title: TrayTitle, apps: ProviderTab[]): boolean {
  return apps.length > 1 || title.follows_tab || apps.some((app) => title.hidden_apps.includes(app));
}

/** Tell the tray which tab is shown. One shown alone never replaces one that was picked. */
export function selectTrayTab(tab: ProviderTab, isPicked: boolean) {
  if (!isTauriRuntime()) return;
  void invokeBackend("select_tray_tab", { tab, isPicked }).catch((err) =>
    console.error("Failed to report the selected tab:", err)
  );
}
