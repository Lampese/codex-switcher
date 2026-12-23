const CARRY_CHATS_STORAGE_KEY = "claude-carry-chats";

/** Whether a switch takes the Claude Code chats along. On unless turned off, but
 * off when that cannot be read, as it may have been turned off. */
export function readCarryChats(): boolean {
  try {
    return window.localStorage.getItem(CARRY_CHATS_STORAGE_KEY) !== "false";
  } catch {
    return false;
  }
}

export function writeCarryChats(enabled: boolean): void {
  window.localStorage.setItem(CARRY_CHATS_STORAGE_KEY, String(enabled));
}
