export type Kind = "source" | "seed" | "view" | "table" | "incremental" | "ephemeral" | "exposure";

export interface Check {
  id: string;
  name: string;
  column: string | null;
}

export interface ProjectNode {
  id: string;
  name: string;
  kind: Kind;
  file: string | null;
  description: string;
  tags: string[];
  parents: string[];
  checks: Check[];
  columns: Record<string, string>;
  error: string | null;
  /** Changes whenever there is something else to read here. */
  revision: string;
}

export interface Project {
  name: string;
  target: string;
  nodes: ProjectNode[];
  notices: string[];
}

export interface CheckState {
  status: "waiting" | "running" | "passed" | "failed" | "error";
  failures: number | null;
  message: string | null;
  /** Nothing after this machine is built until this is fixed. */
  stops: boolean;
}

export interface NodeState {
  status: "new" | "queued" | "running" | "built" | "changed" | "error" | "skipped";
  rows: number | null;
  ms: number | null;
  finished_at: number | null;
  message: string | null;
  checks: Record<string, CheckState>;
}

export type States = Record<string, NodeState>;

export interface Run {
  running: boolean;
  total: number;
  done: number;
  stopped: boolean;
  ms: number;
}

export type ServerEvent =
  | { type: "snapshot"; project: Project; states: States; run: Run }
  | { type: "node"; id: string; state: NodeState }
  | { type: "run"; run: Run }
  | { type: "trouble"; message: string };

export interface Rows {
  columns: { name: string; type: string }[];
  rows: (string | null)[][];
  more: boolean;
}

export interface Sql {
  written: string;
  compiled: string;
  compiled_next: string | null;
  relation: string | null;
}

const SAVED = "gremlin-key";
let key = "";

/** With browser storage switched off, everything works until the tab is reloaded. */
function storage<T>(use: (store: Storage) => T): T | null {
  try {
    return use(sessionStorage);
  } catch {
    return null;
  }
}

/** Takes the key from the link, or from before this tab was reloaded. */
export async function enter(): Promise<void> {
  const link = new URLSearchParams(location.hash.slice(1));
  // Out of the address bar, so nobody shares it by accident.
  if (location.hash) history.replaceState(null, "", location.pathname);
  const ticket = link.get("ticket");
  const saved = storage((s) => s.getItem(SAVED));
  if (ticket) {
    try {
      key = (await post<{ key: string }>("/api/enter", { ticket })).key;
    } catch (error) {
      if (!saved) throw error;
      key = saved;
    }
  } else key = link.get("key") ?? saved ?? "";
  storage((s) => s.setItem(SAVED, key));
}

const signed = () => ({ Authorization: `Bearer ${key}` });

async function ask<T>(path: string, init: RequestInit = {}): Promise<T> {
  let response: Response;
  try {
    response = await fetch(path, { ...init, headers: { ...signed(), ...init.headers } });
  } catch {
    throw new Error("Gremlin isn't answering. Is it still running in the terminal?");
  }
  const body = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(body.error ?? `Gremlin answered with error ${response.status}`);
  return body as T;
}

const query = (values: Record<string, string>) => new URLSearchParams(values).toString();
const post = <T = object>(path: string, body: object) =>
  ask<T>(path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });

export const api = {
  rows: (node: string) => ask<Rows>(`/api/rows?${query({ node })}`),
  sql: (node: string) => ask<Sql>(`/api/sql?${query({ node })}`),
  columns: (node: string) => ask<(string | null)[][]>(`/api/columns?${query({ node })}`),
  failures: (node: string, check: string) => ask<Rows>(`/api/failures?${query({ node, check })}`),
  run: (options: { node?: string; downstream?: boolean; full_refresh?: boolean } = {}) => post("/api/run", options),
  stop: () => post("/api/stop", {}),
};

/** Everything that happens, as it happens. Resolves when Gremlin doesn't recognise the key. */
export async function listen(onEvent: (event: ServerEvent) => void, onContact: (connected: boolean) => void): Promise<void> {
  for (;;) {
    try {
      const response = await fetch("/api/events", { headers: signed() });
      if (response.status === 401) return;
      if (response.ok && response.body) {
        onContact(true);
        for await (const data of messages(response.body)) {
          try {
            onEvent(JSON.parse(data) as ServerEvent);
          } catch (error) {
            // A drawing mistake must not look like lost contact.
            reportError(error);
          }
        }
      }
    } catch {
      // Gremlin was closed, or is just starting.
    }
    onContact(false);
    await new Promise((done) => setTimeout(done, 1500));
  }
}

/** Server-sent events by hand, because EventSource can't send the key along. */
async function* messages(body: ReadableStream<Uint8Array>): AsyncGenerator<string> {
  const reader = body.pipeThrough(new TextDecoderStream() as ReadableWritablePair<string, Uint8Array>).getReader();
  let text = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) return;
    text += value;
    const blocks = text.split("\n\n");
    text = blocks.pop()!;
    for (const block of blocks) {
      const lines = block.split("\n").filter((line) => line.startsWith("data:"));
      if (lines.length) yield lines.map((line) => line.slice(5).replace(/^ /, "")).join("\n");
    }
  }
}
