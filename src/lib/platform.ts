import { t } from "../i18n/index.ts";
import { importFileName } from "./accountImport.ts";
import type { ImportAccountsSummary } from "../types";
import { requestWebCommand } from "./webSession.ts";

export type FileSource = string | File;

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function invokeBackend<T>(
  command: string,
  args?: Record<string, unknown>
): Promise<T> {
  if (isTauriRuntime()) {
    const { invoke } = await import("@tauri-apps/api/core");
    return invoke<T>(command, args);
  }

  const response = await requestWebCommand(command, args);
  const payload = await readJsonResponse(response);
  if (!response.ok) {
    const message =
      typeof payload?.error === "string"
        ? payload.error
        : `Request failed with status ${response.status}`;
    throw new Error(message);
  }

  return payload as T;
}

export async function openExternalUrl(url: string): Promise<void> {
  if (isTauriRuntime()) {
    const { openUrl } = await import("@tauri-apps/plugin-opener");
    await openUrl(url);
    return;
  }

  window.open(url, "_blank", "noopener,noreferrer");
}

export async function pickAuthJsonFiles(): Promise<FileSource[]> {
  if (isTauriRuntime()) {
    const { open } = await import("@tauri-apps/plugin-dialog");
    return await open({
      multiple: true,
      filters: [{ name: "JSON", extensions: ["json"] }],
      title: t("Select one or more auth.json files"),
    }) ?? [];
  }
  return pickBrowserFiles(".json,application/json", true);
}

export async function pickCredentialFile(): Promise<FileSource | null> {
  if (isTauriRuntime()) {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const selected = await open({
      multiple: false,
      title: t("Select credentials file"),
    });

    if (!selected || Array.isArray(selected)) return null;
    return selected;
  }

  return pickBrowserFile("*");
}

export async function exportFullBackupFile(passphrase: string): Promise<boolean> {
  if (isTauriRuntime()) {
    const { save } = await import("@tauri-apps/plugin-dialog");
    const selected = await save({
      title: t("Export Full Encrypted Account Config"),
      defaultPath: "codex-switcher-full.cswf",
      filters: [{ name: t("Codex Switcher Full Backup"), extensions: ["cswf"] }],
    });

    if (!selected) return false;
    await invokeBackend("export_accounts_full_encrypted_file", { path: selected, passphrase });
    return true;
  }

  const contentsBase64 = await invokeBackend<string>("export_accounts_full_encrypted_bytes", { passphrase });
  downloadBase64File(
    contentsBase64,
    "codex-switcher-full.cswf",
    "application/octet-stream"
  );
  return true;
}

export async function pickFullBackupFile(): Promise<FileSource | null> {
  if (isTauriRuntime()) {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const selected = await open({
      multiple: false,
      title: t("Import Full Encrypted Account Config"),
      filters: [{ name: t("Codex Switcher Full Backup"), extensions: ["cswf"] }],
    });

    return Array.isArray(selected) ? null : selected;
  }
  return pickBrowserFile(".cswf,application/octet-stream");
}

export function importFullBackupFile(source: FileSource, passphrase: string): Promise<ImportAccountsSummary> {
  return typeof source === "string"
    ? invokeBackend("import_accounts_full_encrypted_file", { path: source, passphrase })
    : uploadWebBackup(source, passphrase);
}

// Each 1 MiB slice stays below the 2 MiB request cap after Base64 and JSON encoding.
export async function uploadWebBackup(file: Blob, passphrase?: string): Promise<ImportAccountsSummary> {
  const chunkSize = 1024 * 1024;
  const command = "import_accounts_full_encrypted_bytes";
  if (file.size > 8 * chunkSize) throw new Error("Encrypted file exceeds 8 MiB");
  if (file.size <= chunkSize) {
    return invokeBackend(command, { contentsBase64: await fileToBase64(file), passphrase });
  }

  let uploadId: string | undefined;
  for (let offset = 0; offset < file.size; offset += chunkSize) {
    const args = {
      contentsBase64: await fileToBase64(file.slice(offset, offset + chunkSize)),
      chunk: { uploadId, offset, total: file.size },
    };
    if (offset + chunkSize >= file.size) return invokeBackend(command, { ...args, passphrase });
    const pending = await invokeBackend<{ uploadId: string }>(command, args);
    if (!pending.uploadId) throw new Error("Backup upload interrupted");
    uploadId = pending.uploadId;
  }
  throw new Error("Backup upload interrupted");
}

export function describeFileSource(source: FileSource | null): string {
  if (!source) return t("No file selected");
  return importFileName(source);
}

async function fileToBase64(file: Blob): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";

  for (let index = 0; index < bytes.length; index += 0x8000) {
    const chunk = bytes.subarray(index, index + 0x8000);
    binary += String.fromCharCode(...chunk);
  }

  return btoa(binary);
}

function downloadBase64File(
  base64: string,
  fileName: string,
  mimeType: string
): void {
  const binary = window.atob(base64);
  const bytes = new Uint8Array(binary.length);

  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index);
  }

  const blob = new Blob([bytes], { type: mimeType });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = fileName;
  link.style.display = "none";
  document.body.appendChild(link);
  link.click();
  document.body.removeChild(link);
  URL.revokeObjectURL(url);
}

async function pickBrowserFile(accept: string): Promise<File | null> {
  return (await pickBrowserFiles(accept, false))[0] ?? null;
}

async function pickBrowserFiles(accept: string, multiple: boolean): Promise<File[]> {
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = accept;
    input.multiple = multiple;
    input.style.display = "none";
    let settled = false;

    const finish = () => {
      if (settled) return;
      settled = true;
      window.removeEventListener("focus", handleWindowFocus);
      input.remove();
      resolve(Array.from(input.files ?? []));
    };

    const handleWindowFocus = () => window.setTimeout(finish, 0);
    input.addEventListener("change", finish, { once: true });
    input.addEventListener("cancel", finish, { once: true });

    document.body.appendChild(input);
    window.addEventListener("focus", handleWindowFocus, { once: true });
    input.click();
  });
}

async function readJsonResponse(response: Response): Promise<any> {
  const text = await response.text();
  if (!text) return null;

  try {
    return JSON.parse(text);
  } catch {
    return { error: text };
  }
}
