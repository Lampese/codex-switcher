export const models = {
  "gpt-6.3-astra": "GPT-6.3 Astra",
  "gpt-6.2-sol": "GPT-6.2 Sol",
  "gpt-5.6-luna": "GPT-5.6 Luna",
  "gpt-6-luna": "GPT-6 Luna",
};
export const checks = {
  audio: ["Audio recognition", 1],
  sample: ["Single sample", 1],
  fingerprint: ["Fingerprint", 3],
  repeat: ["Repeat fingerprint", 3],
  tokenizer: ["Tokenizer", 12],
} as const;
export type Check = keyof typeof checks;
export type Metadata = { input: number | null; reasoning: number | null; buffered: boolean | null; echo: boolean | null };
export type Report = {
  error?: string;
  checkedAt?: number;
  metadata?: Metadata[];
  audio?: "passed" | "missing" | "mismatch" | "unreadable";
  ranking?: { model: string; probability: number | null }[];
  used?: number;
  aligned?: number;
  deltas?: number[];
  expected?: number[];
};
export type RoutingResult = {
  time: number;
  // Older history entries retain the checks that actually ran.
  mode?: "Quick" | "Standard" | "Deep";
  requested: string;
  reports: Partial<Record<Check, Report>>;
};

export function plan(model: string, mode?: RoutingResult["mode"]): Check[] {
  const audio = model === "gpt-6.3-astra";
  if (mode === "Quick") return [audio ? "audio" : "sample"];
  const list: Check[] = audio ? ["fingerprint", "audio"] : ["fingerprint"];
  if (mode === "Deep") list.push("repeat", "tokenizer");
  return list;
}
export function budget(tasks: Check[]) {
  return tasks.reduce((sum, task) => sum + checks[task][1], 0);
}
export function percent(n: number) {
  if (n > 0 && n < 0.0001) return "<0.01%";
  if (n > 0.9999 && n < 1) return ">99.99%";
  return (n * 100).toFixed(2) + "%";
}
export const errors: Record<string, string> = {
  auth: "Sign in again",
  network: "Network error or timeout",
  limit: "Rate limit reached",
  setup: "Check Node.js 22+ and the local Dubias installation",
  unsupported: "Request rejected or capability unavailable",
  rejected: "Server rejected the request",
  busy: "Another check is running",
  format: "Unexpected reply format",
  short: "Too few valid numbers",
  report: "Invalid detector report",
  scorer: "Local scoring failed",
  incomplete: "Response ended early",
  oversized: "Response too large",
  bank: "Tokenizer reference unavailable",
  usage: "Input token counts unavailable",
  drift: "Baseline token counts changed",
  skipped: "Skipped after an earlier error",
};
export function outcome(r: RoutingResult) {
  const { audio, fingerprint, repeat, sample } = r.reports;
  const first = fingerprint?.ranking?.[0];
  const again = repeat?.ranking?.[0];
  const p = first?.probability;
  const other = first?.model !== r.requested;
  const audioFailed = audio?.audio && audio.audio !== "passed";
  const partial = Object.values(r.reports).some(item => item.error);
  const label = (text: string, status = "") => ({ text, status, partial });
  if (first && again && (first.model !== again.model || (again.probability ?? 0) < 0.9 && (p ?? 0) >= 0.9)) return label("Mixed results", "warning");
  if (first && p != null) {
    if (p < 0.7) return label("Uncertain");
    if (p < 0.9) return label("Weak match");
    if (other) return label("Possible rerouting", "warning");
    if (audioFailed) return label("Mixed results", "warning");
    return label(p >= 0.99 ? "Strong match" : "Likely match", "ok");
  }
  if (sample?.ranking || first) return label("Uncalibrated");
  if (fingerprint?.error) return label("Check failed", "warning");
  if (audio?.audio === "passed") return label("Audio recognized", "ok");
  if (audioFailed) return label("Audio not verified", "warning");
  return label("Check failed", "warning");
}
