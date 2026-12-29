// Tokens belong to the unlocked page only. Never use URL parameters or browser storage.
type WebSession = {
  token: string;
  controller: AbortController;
  onLock: () => void;
};

let active: WebSession | undefined;

function webRequest(path: string, token: string, signal?: AbortSignal, body?: string) {
  const headers = new Headers();
  if (token) headers.set("Authorization", `Bearer ${token}`);
  if (body !== undefined) headers.set("Content-Type", "application/json");
  return fetch(path, {
    method: body === undefined ? "GET" : "POST",
    headers,
    body,
    signal,
    mode: "same-origin",
    credentials: "omit",
    redirect: "error",
    cache: "no-store",
  });
}

export async function openWebSession(token: string, onLock: () => void, signal?: AbortSignal) {
  const response = await webRequest("/api/session", token, signal);
  if (response.status === 401) return false;
  if (!response.ok || (await response.json())?.ok !== true) {
    throw new Error("Could not verify dashboard access");
  }
  signal?.throwIfAborted();
  active?.controller.abort();
  active = { token, controller: new AbortController(), onLock };
  return true;
}

export function canLockWebSession(): boolean {
  return Boolean(active?.token);
}

export function lockWebSession() {
  const previous = active;
  active = undefined;
  previous?.controller.abort();
  previous?.onLock();
}

export async function requestWebCommand(command: string, args?: Record<string, unknown>) {
  const session = active;
  if (!session) throw new Error("Dashboard is locked");
  const response = await webRequest(
    `/api/invoke/${encodeURIComponent(command)}`,
    session.token,
    session.controller.signal,
    JSON.stringify(args ?? {})
  );
  // Delayed failures from a previous session must not lock a newly opened one.
  if (response.status === 401 && active === session) lockWebSession();
  return response;
}
