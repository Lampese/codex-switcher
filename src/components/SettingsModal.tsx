import { languageOptionName, languages, setLanguage, t, useLanguage } from "../i18n";
import { setClockFormat, useClockFormat } from "../lib/clockFormat";
import { setDisplayTimeZone, timeZoneChoices, useDisplayTimeZone } from "../lib/displayTimeZone";
import { useCallback, useEffect, useRef, useState } from "react";
import { KEEP_MINIMIZED_STORAGE_KEY, readKeepMinimized, type DesktopReopenPreference } from "../lib/desktopReopen";
import type { CodexClosePreference } from "../lib/codexClosePreference";
import type { useCodexClosePreference } from "../hooks/useCodexClosePreference";
import type { useDesktopReopen } from "../hooks/useDesktopReopen";
import { Modal } from "./Modal";
import { Select } from "./Select";
import { CHECK_FOR_UPDATES_EVENT } from "./UpdateChecker";
import { readCarryChats, writeCarryChats } from "../lib/claudeChats";
import { invokeBackend, isTauriRuntime } from "../lib/platform";
import { PROVIDER_LABELS, PROVIDER_TABS } from "../lib/providers";
import { hasTrayAppChoice, toggleTrayApp, type TrayTitle } from "../lib/trayTitle";
import type { DockDisplayMode, ProviderTab } from "../types";

type TrayDisplayMode = "icon_and_session" | "active_usage_text" | "hidden";
type DisplayUpdateError = "launch" | "minimized" | "display";
interface DisplaySettings {
  launch_at_login: boolean | null;
  start_minimized: boolean;
  tray_display_mode: TrayDisplayMode;
  dock_display_mode: DockDisplayMode | null;
  tray_title: TrayTitle | null;
  tray_apps: ProviderTab[];
}

interface CloseChoices {
  close: ReturnType<typeof useCodexClosePreference>;
  reopen: ReturnType<typeof useDesktopReopen>;
}

const SELECT_CLASS_NAME = "h-10 rounded-lg border border-gray-300 dark:border-gray-700 bg-white dark:bg-gray-800 py-2 text-sm text-gray-900 dark:text-gray-100 disabled:opacity-50";

function SectionHeading({ children }: { children: string }) {
  return (
    <h3 className="border-t border-gray-100 pt-4 text-base font-semibold text-gray-900 first:border-t-0 first:pt-0 dark:border-gray-800 dark:text-gray-100">
      {children}
    </h3>
  );
}

/** How an app is closed, and whether it opens again if there is a choice. */
function CloseSettings({ appName, choices, savePreference, reopenHint, canFollowCodex = false }: {
  appName: string;
  choices: Pick<CloseChoices, "close"> & Partial<CloseChoices>;
  savePreference: (save: () => void) => void;
  reopenHint?: string;
  canFollowCodex?: boolean;
}) {
  const { close, reopen } = choices;
  const closeId = `${appName.toLowerCase()}-close-preference`;
  const reopenId = `${appName.toLowerCase()}-reopen-preference`;
  return (
    <>
      <label htmlFor={closeId} className="block text-sm font-medium text-gray-900 dark:text-gray-100">
        {appName} {t("close method")}
      </label>
      <Select id={closeId} value={canFollowCodex ? close.saved ?? "" : close.preference} onChange={(event) => savePreference(() => close.savePreference((event.target.value || null) as CodexClosePreference | null))} className={SELECT_CLASS_NAME}>
        {canFollowCodex && <option value="">{t("Same as Codex")}</option>}
        <option value="ask">{t("Ask every time")}</option>
        <option value="graceful">{t("Gracefully close")}</option>
        <option value="force">{t("Force close")}</option>
      </Select>
      <p className="text-sm text-gray-500 dark:text-gray-400">
        {t("Graceful close lets")} {appName} {t("finish cleanup. Force close stops it immediately and may lose unsaved work.")}
      </p>
      {reopen && <>
      <label htmlFor={reopenId} className="block text-sm font-medium text-gray-900 dark:text-gray-100">
        {t("Reopen")} {appName} {t("after close")}
      </label>
      <Select id={reopenId} value={canFollowCodex ? reopen.saved ?? "" : reopen.preference} onChange={(event) => savePreference(() => reopen.savePreference((event.target.value || null) as DesktopReopenPreference | null))} className={SELECT_CLASS_NAME}>
        {canFollowCodex && <option value="">{t("Same as Codex")}</option>}
        <option value="ask">{t("Ask every time")}</option>
        <option value="always">{t("Reopen desktop app")}</option>
        <option value="never">{t("Keep closed")}</option>
      </Select>
      <p className="text-sm text-gray-500 dark:text-gray-400">{reopenHint && t(reopenHint)}</p>
      </>}
    </>
  );
}

interface SettingsModalProps {
  /** Its settings are shown below the general ones. */
  tab: ProviderTab;
  codex: CloseChoices;
  claude: CloseChoices;
  antigravityClose: CloseChoices["close"];
  savePreference: (save: () => void) => void;
  autoResumeSessions: boolean;
  onAutoResumeSessionsChange: (value: boolean) => void;
  autoSwitchEnabled: boolean;
  onAutoSwitchEnabledChange: (value: boolean) => void;
  onClose: () => void;
}

export function SettingsModal({
  tab,
  codex,
  claude,
  antigravityClose,
  savePreference,
  autoResumeSessions,
  onAutoResumeSessionsChange,
  autoSwitchEnabled,
  onAutoSwitchEnabledChange,
  onClose,
}: SettingsModalProps) {
  const language = useLanguage();
  const clockFormat = useClockFormat();
  const displayTimeZone = useDisplayTimeZone();
  const languageRequest = useRef(0);
  const [languageError, setLanguageError] = useState(false);
  const [displaySettings, setDisplaySettings] = useState<DisplaySettings | null>(null);
  const [saving, setSaving] = useState(false);
  const [appVersion, setAppVersion] = useState<string | null>(null);
  const [error, setError] = useState<DisplayUpdateError | "read" | null>(null);
  const [keepMinimized, setKeepMinimized] = useState(readKeepMinimized);
  const [minimizedError, setMinimizedError] = useState(false);
  const [carryChats, setCarryChats] = useState(readCarryChats);
  const [carryChatsError, setCarryChatsError] = useState(false);
  const requestId = useRef(0);
  const desktop = isTauriRuntime();
  const canCloseApps = desktop && !/Linux/i.test(navigator.userAgent);

  useEffect(() => {
    if (!desktop) return;
    let active = true;
    void import("@tauri-apps/api/app")
      .then(({ getVersion }) => getVersion())
      .then((version) => { if (active) setAppVersion(version); })
      .catch((err) => console.error("Failed to read app version:", err));
    return () => { active = false; };
  }, [desktop]);

  const saveKeepMinimized = (enabled: boolean) => {
    try {
      window.localStorage.setItem(KEEP_MINIMIZED_STORAGE_KEY, String(enabled));
      setKeepMinimized(enabled);
      setMinimizedError(false);
    } catch {
      setMinimizedError(true);
    }
  };

  const saveCarryChats = (enabled: boolean) => {
    try {
      writeCarryChats(enabled);
      setCarryChats(enabled);
      setCarryChatsError(false);
    } catch {
      setCarryChatsError(true);
    }
  };

  const handleCheckForUpdates = () => {
    window.dispatchEvent(new Event(CHECK_FOR_UPDATES_EVENT));
    onClose();
  };

  const loadDisplaySettings = useCallback(async (
    check?: (settings: DisplaySettings) => DisplayUpdateError | null,
  ) => {
    const currentRequest = ++requestId.current;
    try {
      const settings = await invokeBackend<DisplaySettings>("get_display_settings");
      if (currentRequest === requestId.current) {
        setDisplaySettings(settings);
        setError(check?.(settings) ?? null);
      }
    } catch {
      if (currentRequest !== requestId.current) return;
      setDisplaySettings(null);
      setError("read");
    }
  }, []);

  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void import("@tauri-apps/api/event").then(async ({ listen }) => {
      const stop = await listen("app-settings-changed", () => {
        void loadDisplaySettings();
      });
      if (disposed) stop();
      else {
        unlisten = stop;
        void loadDisplaySettings();
      }
    }).catch(() => {
      if (!disposed) void loadDisplaySettings();
    });
    return () => {
      disposed = true;
      requestId.current += 1;
      unlisten?.();
    };
  }, [desktop, loadDisplaySettings]);

  const changeDisplaySetting = async (command: string, args: Record<string, unknown>) => {
    setSaving(true);
    setError(null);
    try {
      await invokeBackend(command, args);
      // Changing tray visibility can also adjust the Dock mode, and vice versa.
      await loadDisplaySettings();
    } catch {
      // The OS may have applied the change even when verification failed.
      await loadDisplaySettings((actual) => {
        if (command === "set_launch_at_login") {
          return actual.launch_at_login === args.enabled ? null : "launch";
        }
        if (command === "set_start_minimized") {
          return actual.start_minimized === args.enabled ? null : "minimized";
        }
        return "display";
      });
    } finally {
      setSaving(false);
    }
  };

  const trayTitle = displaySettings?.tray_display_mode === "hidden" ? null : displaySettings?.tray_title;
  const changeTrayTitle = (change: Partial<TrayTitle>) =>
    void changeDisplaySetting("set_tray_title", { title: { ...trayTitle, ...change } });

  return (
    <Modal labelledBy="settings-title" onCancel={saving ? undefined : onClose}>
      <div className="flex max-h-[min(90dvh,48rem)] flex-col">
        <div className="shrink-0 px-5 py-3 border-b border-gray-100 dark:border-gray-800">
          <h2 id="settings-title" className="text-lg font-semibold text-gray-900 dark:text-gray-100">{t("Settings")}</h2>
        </div>
        <div className="min-h-0 space-y-3 overflow-y-auto overscroll-contain p-5 [overflow-wrap:anywhere]">
          <SectionHeading>{t("General Settings")}</SectionHeading>
          <div className="grid gap-3 min-[500px]:grid-cols-2">
            <div className="min-w-0 space-y-1.5">
              <label htmlFor="ui-language" className="block text-sm font-medium text-gray-900 dark:text-gray-100">{t("Language")}</label>
              <Select
                id="ui-language"
                value={language}
                className={SELECT_CLASS_NAME}
                onChange={(event) => {
                  const request = ++languageRequest.current;
                  setLanguageError(false);
                  void setLanguage(event.target.value).catch(() => {
                    if (request === languageRequest.current) setLanguageError(true);
                  });
                }}
              >
                <option value="system">{desktop ? t("Follow system") : t("Follow browser")}</option>
                {languages.map(([code, name]) => (
                  <option key={code} value={code}>{languageOptionName(code, name)}</option>
                ))}
              </Select>
            </div>
            <div className="min-w-0 space-y-1.5">
              <label htmlFor="clock-format" className="block text-sm font-medium text-gray-900 dark:text-gray-100">{t("Time format")}</label>
              <Select id="clock-format" className={SELECT_CLASS_NAME} value={clockFormat} onChange={(event) => setClockFormat(event.target.value)}>
                <option value="system">{desktop ? t("Follow system") : t("Follow browser")}</option>
                <option value="h12">{t("12-hour (1:30 PM)")}</option>
                <option value="h23">{t("24-hour (13:30)")}</option>
              </Select>
            </div>
            <div className="min-w-0 space-y-1.5">
              <label htmlFor="display-time-zone" className="block text-sm font-medium text-gray-900 dark:text-gray-100">{t("Time zone")}</label>
              <Select id="display-time-zone" className={SELECT_CLASS_NAME} value={displayTimeZone} onChange={(event) => setDisplayTimeZone(event.target.value)}>
                <option value="system">{desktop ? t("Follow system") : t("Follow browser")}</option>
                {timeZoneChoices().map((zone) => (
                  <option key={zone} value={zone}>{zone}</option>
                ))}
              </Select>
            </div>
          </div>
          {languageError && <p role="alert" className="text-sm text-red-600 dark:text-red-300">{t("Could not save language.")}</p>}
          {desktop && (
            <>
              {displaySettings ? (
                <>
                  <div className="grid gap-x-3 gap-y-1 min-[500px]:grid-cols-2">
                    <label className="flex min-h-8 items-center gap-2 text-sm text-gray-900 dark:text-gray-100">
                      <input
                        type="checkbox"
                        className="h-4 w-4 shrink-0 accent-orange-600"
                        checked={displaySettings.launch_at_login === true}
                        disabled={saving || displaySettings.launch_at_login === null}
                        aria-describedby={displaySettings.launch_at_login === null || error === "launch" ? "launch-note" : undefined}
                        onChange={event => void changeDisplaySetting("set_launch_at_login", { enabled: event.target.checked })}
                      />
                      {t("Launch at login")}
                    </label>
                    <label className="flex min-h-8 items-center gap-2 text-sm text-gray-900 dark:text-gray-100">
                      <input
                        type="checkbox"
                        className="h-4 w-4 shrink-0 accent-orange-600"
                        checked={displaySettings.start_minimized}
                        disabled={saving}
                        aria-describedby={error === "minimized" ? "minimized-note" : undefined}
                        onChange={event => void changeDisplaySetting("set_start_minimized", { enabled: event.target.checked })}
                      />
                      {t("Start minimized to tray")}
                    </label>
                    {displaySettings.launch_at_login === null ? (
                      <p id="launch-note" className="col-span-full text-xs text-amber-800 dark:text-amber-300">
                        {t("Launch at login is unavailable on this system.")}
                      </p>
                    ) : error === "launch" && (
                      <p id="launch-note" role="alert" className="col-span-full text-sm text-red-600 dark:text-red-300">
                        {t("Could not change launch at login. Check your system settings.")}
                      </p>
                    )}
                    {error === "minimized" && (
                      <p id="minimized-note" role="alert" className="col-span-full text-sm text-red-600 dark:text-red-300">
                        {t("Could not save the startup window preference. Try again.")}
                      </p>
                    )}
                    {displaySettings.tray_display_mode === "hidden" && displaySettings.start_minimized && (
                      <p role="status" className="col-span-full text-xs text-gray-600 dark:text-gray-400">
                        {t("When the tray icon is hidden, Switcher opens the main window at startup.")}
                      </p>
                    )}
                  </div>
                  <div className={trayTitle ? "grid gap-3 min-[500px]:grid-cols-2" : ""}>
                    <div className="min-w-0 space-y-1.5">
                      <label htmlFor="tray-display-mode" className="block text-sm font-medium text-gray-900 dark:text-gray-100">{t("Tray")}</label>
                      <Select
                        id="tray-display-mode"
                        value={displaySettings.tray_display_mode}
                        disabled={saving}
                        onChange={(event) => void changeDisplaySetting("set_tray_display_mode", { mode: event.target.value })}
                        className={SELECT_CLASS_NAME}
                      >
                        <option value="icon_and_session">{t("Icon + Usage")}</option>
                        <option value="active_usage_text">{t("Usage Only")}</option>
                        <option value="hidden">{t("Hidden")}</option>
                      </Select>
                    </div>
                    {trayTitle && (
                      <div className="min-w-0 space-y-1.5">
                        <label htmlFor="tray-limits" className="block text-sm font-medium text-gray-900 dark:text-gray-100">{t("Limits in the tray")}</label>
                        <Select
                          id="tray-limits"
                          value={trayTitle.limits}
                          disabled={saving}
                          onChange={(event) => changeTrayTitle({ limits: event.target.value as TrayTitle["limits"] })}
                          className={SELECT_CLASS_NAME}
                        >
                          <option value="auto">{t("Automatic")}</option>
                          <option value="session">{t("5-hour")}</option>
                          <option value="week">{t("Weekly")}</option>
                          <option value="both">{t("5-hour and weekly")}</option>
                        </Select>
                      </div>
                    )}
                  </div>
                  {trayTitle && (
                    <>
                      {hasTrayAppChoice(trayTitle, displaySettings.tray_apps) && (
                        <>
                          <label htmlFor="tray-apps" className="block text-sm font-medium text-gray-900 dark:text-gray-100">{t("Apps in the tray")}</label>
                          <Select
                            id="tray-apps"
                            value={trayTitle.follows_tab ? "tab" : "chosen"}
                            disabled={saving}
                            onChange={(event) => changeTrayTitle({ follows_tab: event.target.value === "tab" })}
                            className={SELECT_CLASS_NAME}
                          >
                            <option value="chosen">{t("Chosen apps")}</option>
                            <option value="tab">{t("Selected tab")}</option>
                          </Select>
                          {trayTitle.follows_tab ? (
                            <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                              <input
                                type="checkbox"
                                checked={!trayTitle.hides_tab_name}
                                disabled={saving}
                                onChange={(event) => changeTrayTitle({ hides_tab_name: !event.target.checked })}
                                className="h-4 w-4 accent-orange-600"
                              />
                              {t("Show the app name (GPT, CLD, AGY)")}
                            </label>
                          ) : (
                            <div className="flex flex-wrap gap-x-5 gap-y-2">
                              {displaySettings.tray_apps.map((app) => (
                                <label key={app} className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                                  <input
                                    type="checkbox"
                                    checked={!trayTitle.hidden_apps.includes(app)}
                                    disabled={saving}
                                    onChange={() => changeTrayTitle({ hidden_apps: toggleTrayApp(trayTitle.hidden_apps, app) })}
                                    className="h-4 w-4 accent-orange-600"
                                  />
                                  {PROVIDER_LABELS[app]}
                                </label>
                              ))}
                            </div>
                          )}
                        </>
                      )}
                      <p className="text-xs text-gray-500 dark:text-gray-400">
                        {t("Automatic prioritizes the 5-hour limit. Usage Only shows both limits for a single app. If only a monthly limit is available, it appears instead. Signed-out apps are hidden.")}
                      </p>
                    </>
                  )}
                  {displaySettings.dock_display_mode !== null && (
                    <>
                      <label htmlFor="dock-display-mode" className="block text-sm font-medium text-gray-900 dark:text-gray-100">{t("Dock Icon")}</label>
                      <Select
                        id="dock-display-mode"
                        value={displaySettings.dock_display_mode}
                        disabled={saving}
                        onChange={(event) => void changeDisplaySetting("set_dock_display_mode", { mode: event.target.value })}
                        className={SELECT_CLASS_NAME}
                      >
                        <option value="show_in_dock">{t("Show in Dock")}</option>
                        <option value="menu_bar_only">{t("Menu Bar Only")}</option>
                      </Select>
                      <p className="text-xs text-gray-500 dark:text-gray-400">{t("At least one of the Dock or tray icons stays visible so you can reopen Codex Switcher.")}</p>
                    </>
                  )}
                </>
              ) : !error && <p className="text-sm text-gray-500 dark:text-gray-400">{t("Loading display settings...")}</p>}
              {error === "read" && (
                <div role="alert" className="flex flex-wrap items-center gap-2 text-sm text-red-600 dark:text-red-300">
                  {t("Could not load display settings.")}
                  <button className="font-medium underline" onClick={() => void loadDisplaySettings()}>{t("Retry")}</button>
                </div>
              )}
              {error === "display" && <p role="alert" className="text-sm text-red-600 dark:text-red-300">{t("Could not save display settings. Try again.")}</p>}
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="min-w-0 flex-[1_1_12rem]">
                  <p className="text-sm font-medium text-gray-900 dark:text-gray-100">{t("App updates")}</p>
                  <p className="text-xs text-gray-500 dark:text-gray-400">
                    {appVersion ? `${t("Version")} v${appVersion}. ` : ""}{t("Checks automatically on launch and every 6 hours.")}
                  </p>
                </div>
                <button type="button" onClick={handleCheckForUpdates}
                  className="shrink-0 rounded-lg border border-gray-300 dark:border-gray-700 px-3 py-2 text-xs font-medium text-gray-900 dark:text-gray-100 hover:bg-gray-100 dark:hover:bg-gray-800">
                  {t("Check for Updates")}
                </button>
              </div>
            </>
          )}
          {tab === "codex" && (
            <>
              <SectionHeading>{t("Codex Settings")}</SectionHeading>
              <CloseSettings
                appName="Codex"
                choices={codex}
                savePreference={savePreference}
                reopenHint="Applies to detected Codex desktop apps on macOS and Windows. When switching accounts, the app reopens after the switch succeeds."
              />
              {desktop && /Windows/i.test(navigator.userAgent) && (
                <>
                  <label className="flex items-center gap-2 text-sm font-medium text-gray-900 dark:text-gray-100">
                    <input type="checkbox" checked={keepMinimized} onChange={(event) => saveKeepMinimized(event.target.checked)} className="h-4 w-4 accent-orange-600" />
                    {t("Keep Codex minimized on restart")}
                  </label>
                  <p className="text-sm text-gray-500 dark:text-gray-400">
                    {t("If Codex was minimized before a force close, reopen it in the taskbar. Otherwise, restore its previous window size and position.")}
                  </p>
                  {minimizedError && <p role="alert" className="text-sm text-red-600 dark:text-red-300">{t("Could not save the minimized window preference.")}</p>}
                </>
              )}
              <label className="flex items-center gap-2 text-sm font-medium text-gray-900 dark:text-gray-100">
                <input
                  type="checkbox"
                  checked={autoResumeSessions}
                  onChange={(event) => onAutoResumeSessionsChange(event.target.checked)}
                  className="h-4 w-4 accent-orange-600"
                />
                {t("Auto-resume interrupted conversations after switching")}
              </label>
              <p className="text-sm text-gray-500 dark:text-gray-400">
                {t("With desktop reopening enabled, continue recent quota-stopped conversations after switching. On macOS and Windows, also continue running chats interrupted by the restart. Finished chats and chats waiting for input are left alone. Switcher checks that each continuation starts.")}
              </p>
              <label className="flex items-start gap-2 text-sm font-medium text-gray-900 dark:text-gray-100">
                <input type="checkbox" checked={autoSwitchEnabled} onChange={(event) => onAutoSwitchEnabledChange(event.target.checked)} disabled={!desktop} className="mt-0.5 h-4 w-4 shrink-0 accent-orange-600" />
                {t("Auto-switch when the active account runs out of quota")}
              </label>
              <p className="text-sm text-gray-500 dark:text-gray-400">
                {t("While Switcher is running, check once a minute and use the next saved ChatGPT account with confirmed quota. When only supported desktop sessions are running, automatically close and reopen Codex (even if manual reopening is off) and resume interrupted conversations when enabled above. Use graceful closing unless force close is selected above; unsaved work may be lost. Codex extensions in VS Code and Antigravity are also interrupted after a switch. Pause five minutes after a switch or error.")}
              </p>
            </>
          )}
          {tab === "claude" && canCloseApps && (
            <>
              <SectionHeading>{t("Claude Settings")}</SectionHeading>
              <CloseSettings
                appName="Claude"
                choices={claude}
                savePreference={savePreference}
                reopenHint="Applies to Claude Desktop. When switching accounts, it reopens after the switch succeeds."
                canFollowCodex
              />
              <label className="flex items-start gap-2 text-sm font-medium text-gray-900 dark:text-gray-100">
                <input type="checkbox" checked={carryChats} onChange={(event) => saveCarryChats(event.target.checked)} className="mt-0.5 h-4 w-4 shrink-0 accent-orange-600" />
                {t("Keep Claude Code chats when switching Claude accounts")}
              </label>
              <p className="text-sm text-gray-500 dark:text-gray-400">
                {t("Switching Claude Desktop copies the Code tab's chat list to the account you switch to. Chat titles, project paths and the conversations on this computer from all saved accounts, also of other organizations, are then available there. Turning this off stops further copies and leaves the existing ones.")}
              </p>
              {carryChatsError && <p role="alert" className="text-sm text-red-600 dark:text-red-300">{t("Could not save the Claude chat preference.")}</p>}
            </>
          )}
          {tab === "antigravity" && canCloseApps && (
            <>
              <SectionHeading>{t("Antigravity Settings")}</SectionHeading>
              <CloseSettings
                appName="Antigravity"
                choices={{ close: antigravityClose }}
                savePreference={savePreference}
                canFollowCodex
              />
            </>
          )}
          {canCloseApps && (
            <p className="text-xs text-gray-500 dark:text-gray-400">
              {`${t("For")} ${PROVIDER_TABS.filter((other) => other !== tab).map((other) => PROVIDER_LABELS[other]).join(t(" and "))}${t(", select that tab and open Settings there.")}`}
            </p>
          )}
        </div>
        <div className="flex shrink-0 justify-end px-5 py-3 border-t border-gray-100 dark:border-gray-800">
          <button onClick={onClose} disabled={saving} className="px-4 py-2 text-sm font-medium rounded-lg bg-gray-100 dark:bg-gray-800 hover:bg-gray-200 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200 disabled:opacity-50">{t("Done")}</button>
        </div>
      </div>
    </Modal>
  );
}
