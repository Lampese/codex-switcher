import { useCallback, useEffect, useState } from "react";
import {
  CODEX_CLOSE_PREFERENCE_STORAGE_KEY,
  parseCodexClosePreference,
  rememberedCodexClosePreference,
  type CodexClosePreference,
} from "../lib/codexClosePreference";

/** `inherited` applies while no own choice is saved under `storageKey`; saving `null` returns to it.
 * With `isAlwaysOffered` the choice shows also when one is saved, and first counts for this time only. */
export function useCodexClosePreference(
  confirmOpen: boolean,
  storageKey = CODEX_CLOSE_PREFERENCE_STORAGE_KEY,
  inherited: CodexClosePreference = "ask",
  isAlwaysOffered = false,
) {
  const [saved, setSaved] = useState<CodexClosePreference | null>(() => {
    try {
      const value = window.localStorage.getItem(storageKey);
      return value === null ? null : parseCodexClosePreference(value);
    } catch {
      return null;
    }
  });
  const preference = saved ?? inherited;
  const [forceClose, setForceClose] = useState(false);
  const [remember, setRemember] = useState(false);

  useEffect(() => {
    if (!confirmOpen) return;
    setForceClose(preference === "force");
    setRemember(preference !== "ask" && !isAlwaysOffered);
  }, [confirmOpen, isAlwaysOffered, preference]);

  const savePreference = useCallback((value: CodexClosePreference | null) => {
    if (value === null) window.localStorage.removeItem(storageKey);
    else window.localStorage.setItem(storageKey, value);
    setSaved(value);
  }, [storageKey]);

  const rememberSelection = () => {
    const next = rememberedCodexClosePreference(forceClose, remember);
    // There an inherited choice can be kept as an own one
    if (next !== (isAlwaysOffered ? saved : preference)) savePreference(next);
  };

  return {
    saved,
    preference,
    savePreference,
    forceClose,
    setForceClose,
    remember,
    setRemember,
    rememberSelection,
  };
}
