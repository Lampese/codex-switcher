import type { AccountInfo } from "../types";
import type { FileSource } from "./platform";

export interface Replacement {
  confirmation_id: string;
  account_id: string;
}

export type Addition = AccountInfo | Replacement;
export interface ImportReport {
  added: number;
  skipped: number;
  failed: string[];
}

// Keep parent directories out of both the file picker summary and errors.
export function importFileName(source: FileSource): string {
  const path = typeof source === "string" ? source : source.name;
  return path.split(/[\\/]/).pop() || "auth.json";
}

type ImportCommand = (
  command: string, args: Record<string, unknown>
) => Promise<Addition | { skipped: true }>;

// Send one file at a time. This bounds memory and makes the first file with a
// given name the winner, even if later files could be read faster.
export async function importAuthFiles(
  sources: FileSource[], name: string, invoke: ImportCommand
): Promise<Addition | ImportReport> {
  const batch = sources.length > 1;
  const report: ImportReport = { added: 0, skipped: 0, failed: [] };
  const options = { name: batch ? "" : name, skipDuplicate: batch };
  for (const source of sources) {
    try {
      let result;
      if (typeof source === "string") {
        result = await invoke("add_account_from_file", { ...options, path: source });
      } else {
        if (source.size > 2 * 1024 * 1024) throw new Error("File exceeds the 2 MiB request limit");
        result = await invoke("add_account_from_auth_json_text", { ...options, contents: await source.text() });
      }
      if ("skipped" in result) report.skipped++;
      else if (!batch) return result;
      else if ("confirmation_id" in result) report.skipped++;
      else report.added++;
    } catch (error) {
      if (!batch) throw error;
      report.failed.push(importFileName(source));
    }
  }
  return report;
}
