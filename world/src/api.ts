export type Kind = "source" | "seed" | "view" | "table" | "incremental" | "snapshot" | "ephemeral" | "exposure" | "origin" | "step";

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
  /** Machines with the same one stand together. That's the schema, for a pipeline of someone's own code. */
  group: string | null;
  /** The steps that make it. Empty for dbt on DuckDB, and for a raw table that nothing uses. */
  makers: { step: string; run: string }[];
  /** Whether the gremlin can break a copy of it. */
  breakable: boolean;
  /** Whether it only starts over when someone asks for that. */
  lasts: boolean;
}

export interface Project {
  name: string;
  target: string;
  /** Who does the work: Gremlin on DuckDB, the dbt that someone has, or someone's own code. */
  way: "dbt" | "dbt-on-postgres" | "own";
  /** The step where the dbt that someone has does its work, also when it's one of several. */
  dbt?: string;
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
  /** The raw table that the gremlin is attacking. Null for a normal run. */
  raid: string | null;
  /** The number that everything has that it finds out this time. */
  raid_number: number;
  /** The step that's running, in a pipeline of someone's own code. */
  now: string | null;
}

/** Something the gremlin can do to a copy of a raw table. */
export interface Attack {
  id: string;
  trick: "twice" | "lost" | "nothing" | "empty" | "gone" | "strange" | "wild" | "ahead";
  column: string | null;
  text: string;
}

export interface Alarm {
  node: string;
  /** Null when the machine couldn't be built at all. */
  check: string | null;
  /** The step of someone's own code that stopped with an error. */
  step: string | null;
  stops: boolean;
  failures: number | null;
  message: string | null;
  /** The machines that the step had already changed by then. */
  changed: string[];
}

/** What an attack did to one machine. */
export interface Fate {
  /** Held means that it wasn't rebuilt, so its last good version is still there. */
  state: "clean" | "broken" | "held";
  before: number | null;
  rows: number | null;
  columns: string[];
  readable: boolean;
}

export type Outcome = "caught" | "too_late" | "missed" | "harmless";

export interface Report extends Attack {
  node: string;
  outcome: Outcome;
  /** How many rows were broken, out of how many. */
  broken: number;
  total: number;
  alarms: Alarm[];
  nodes: Record<string, Fate>;
  /** The ends of the line that got broken data. */
  reached: string[];
  /** How far it got when that's none of them. After an alarm, only what comes after it. */
  far: string[];
  /** The checks that didn't get to look at what's new, on machines that aren't held: the machine and the check. */
  waiting: [string, string][];
  outdated: boolean;
  /** Another number for every time the gremlin was let loose. */
  raid: number;
}

/** An attack that was carried out, although nobody can say what came of it. */
export interface Unclear extends Attack {
  why: string;
  /** The same as in a report. */
  raid: number;
}

/** What an earlier raid found stays until there's something new about the same attack. */
export interface Trial {
  reports: Report[];
  unclear: Unclear[];
  notes: string[];
}

/** By raw table. */
export type Trials = Record<string, Trial>;

/** Which check would have noticed. */
export interface Advice {
  text: string;
  file: string | null;
  code: string | null;
  /** The lines in gremlin.yml that say what that file is about. */
  listing: string | null;
}

export interface Evidence {
  sample: Rows | null;
  changes: { node: string; before: Rows; now: Rows }[];
  advice: Advice | null;
}

/** A project, and what came of it. The workshop is one, and so is the release on the launch pad. */
export interface Factory {
  project: Project;
  states: States;
  run: Run;
  trials: Trials;
}

/** A line in the list of releases that production keeps itself. */
export interface Entry {
  number: number;
  id: string;
  target: string;
  what: "deploy" | "refresh" | "undo";
  released_at: number;
  moment: string;
  git_commit: string | null;
  /** The number of the deploy that brought this version of the project. */
  version: number;
  /** Every table and view that isn't what it was before. */
  tables: string[];
  attacks: number;
  got_through: string[];
  /** The number of the release that this one took back. */
  undoes: number | null;
}

export interface Release extends Entry {
  live: boolean;
  undone: boolean;
  /** Whether it can be undone right now. */
  undo: boolean;
  /** Whether Gremlin can't tell any more if someone changed its tables since then. */
  blind: boolean;
}

/** Somewhere a release can go: an output in profiles.yml, or a target in gremlin.yml. */
export interface Target {
  name: string;
  /** The one that the workshop uses. */
  usual: boolean;
  file: string | null;
  problem: string | null;
}

export interface Column {
  name: string;
  type: string;
}

/** What a release does to one table or view. */
export interface Cargo {
  node: string;
  name: string;
  kind: Kind;
  change: "new" | "changed" | "shuffled" | "same" | "gone";
  /** How many rows there are in production now, and how many there will be. */
  before: number | null;
  after: number | null;
  /** Rows that are only in the new version, and only in the old one. */
  arriving: number | null;
  leaving: number | null;
  added: Column[];
  gone: Column[];
  /** The name of a column, the type it had and the type it gets. */
  retyped: [string, string, string][];
  values: string[];
  /** Nothing differs by more than a millionth. */
  tiny: boolean;
  lost: string[];
}

export type Stage = "empty" | "building" | "comparing" | "attacking" | "ready" | "settled" | "blocked" | "leaving";

/** Everything there is to know about the release that's on the launch pad. */
export interface Pad {
  stage: Stage;
  id: string;
  target: string;
  /** The number of the release that this version of the project comes from. Null for the files on disk. */
  from: number | null;
  /** What else someone asked for. */
  full_refresh: boolean;
  no_attacks: boolean;
  file: string;
  /** Whether that database doesn't exist yet. */
  fresh: boolean;
  live: Entry | null;
  problems: string[];
  notes: string[];
  cargo: Cargo[];
  /** What changes besides tables and views, in words. */
  also: string[];
  others: string[];
  attacks: number;
  /** The attacks that nothing stopped. */
  holes: { node: string; attack: string; text: string }[];
  /** Until when it can be confirmed, in seconds since 1970. */
  until: number | null;
  /** The program that Gremlin is waiting for, and what that's doing with the database. */
  waiting: string | null;
  /** What Gremlin last did to production, until there's something new on the launch pad. */
  last: Entry | null;
}

export interface Wish {
  target: string;
  from?: number | null;
  full_refresh?: boolean;
  no_attacks?: boolean;
}

export type ServerEvent =
  | { type: "all"; workshop: Factory; pad: Pad; release: Factory | null }
  | { type: "pad"; pad: Pad }
  | ({ type: "snapshot"; release: boolean } & Factory)
  | { type: "node"; release: boolean; id: string; state: NodeState }
  | { type: "run"; release: boolean; run: Run }
  | { type: "attack"; release: boolean; report: Report; notes: string[] }
  /** Someone changed the files, and there's nothing wrong with them. */
  | { type: "files"; release: boolean }
  /** With `files` it's about what's in them, so another version of them can solve it. */
  | { type: "trouble"; message: string; files?: boolean };

export interface Rows {
  columns: Column[];
  rows: (string | null)[][];
  more: boolean;
}

/** One version or file of what makes a machine, or what a program said. */
export interface Code {
  label: string;
  text: string;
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
/** A question about the workshop, or about a release. That one has to be named, because there can be another one by now. */
const about = (release: string | null, values: Record<string, string>) => query(release === null ? values : { ...values, release });
const post = <T = object>(path: string, body: object) =>
  ask<T>(path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });

export const api = {
  rows: (node: string, release: string | null) => ask<Rows>(`/api/rows?${about(release, { node })}`),
  code: (node: string, release: string | null) => ask<Code[]>(`/api/code?${about(release, { node })}`),
  output: (node: string, release: string | null) => ask<Code[]>(`/api/output?${about(release, { node })}`),
  columns: (node: string, release: string | null) => ask<(string | null)[][]>(`/api/columns?${about(release, { node })}`),
  failures: (node: string, check: string, release: string | null) => ask<Rows>(`/api/failures?${about(release, { node, check })}`),
  run: (options: { node?: string; downstream?: boolean; full_refresh?: boolean; load?: boolean } = {}) => post("/api/run", options),
  stop: () => post("/api/stop", {}),
  attacks: (node: string, release: string | null) => ask<Attack[]>(`/api/attacks?${about(release, { node })}`),
  evidence: (node: string, attack: string, release: string | null) => ask<Evidence>(`/api/evidence?${about(release, { node, attack })}`),
  /** Every attack there is when none are named. */
  attack: (node: string, attacks: string[] = []) => post("/api/attack", { node, attacks }),
  targets: () => ask<Target[]>("/api/targets"),
  releases: (target: string) => ask<Release[]>(`/api/releases?${query({ target })}`),
  /** Some of the rows that a release would change. */
  changes: (node: string, release: string) => ask<{ before: Rows; now: Rows }>(`/api/changes?${about(release, { node })}`),
  rehearse: (wish: Wish) => post("/api/rehearse", wish),
  launch: (id: string, name: string) => post<Entry>("/api/launch", { id, name }),
  undo: (target: string, id: string, name: string) => post<Entry>("/api/undo", { target, id, name }),
  clear: () => post("/api/clear", {}),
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
