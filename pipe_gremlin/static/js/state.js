// Centralized reactive store and formatting utilities

export const state = {
  workspaces: [],
  workspaceId: null,
  env: "dev",
  role: "engineer",
  activeView: "factory",

  nodes: [],
  edges: [],
  agents: [],
  recentRuns: [],
  schedules: [],
  openAlerts: 0,

  selectedNodeId: null,
  selectedEdgeId: null,
  inspectorTab: "code", // code | preview | profile | runs

  showPackets: true,
  showDrones: false,
  viewMode3D: true,
  workspaceFiles: [],
  activeEdgePulses: new Map(), // edgeId -> timestamp ms
  runningNodes: new Set(),

  // Cached view data
  lineageData: null,
  observabilityData: null,
  governanceData: null,
  deploymentsData: null,
  agentsData: null,
  runsData: [],
  tablesData: [],
  blueprints: [],
};

const listeners = new Set();

export function subscribe(fn) {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

export function notify(topic = "all") {
  for (const fn of listeners) {
    try {
      fn(topic);
    } catch (e) {
      console.error("Subscriber error:", e);
    }
  }
}

export function esc(str) {
  return String(str ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

export function fmtNum(n) {
  if (n === null || n === undefined || Number.isNaN(Number(n))) return "—";
  return Number(n).toLocaleString();
}

export function fmtMs(ms) {
  if (ms === null || ms === undefined) return "—";
  const v = Number(ms);
  if (v < 1000) return `${Math.round(v)}ms`;
  return `${(v / 1000).toFixed(2)}s`;
}

export function fmtAgo(iso) {
  if (!iso) return "never";
  const d = new Date(iso);
  const diff = Math.max(0, (Date.now() - d.getTime()) / 1000);
  if (diff < 5) return "just now";
  if (diff < 60) return `${Math.round(diff)}s ago`;
  if (diff < 3600) return `${Math.round(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.round(diff / 3600)}h ago`;
  return `${Math.round(diff / 86400)}d ago`;
}

export function statusBadge(status) {
  const s = (status || "idle").toLowerCase();
  const cls =
    s === "success" || s === "passed" || s === "deployed" || s === "applied" || s === "executed" || s === "resolved"
      ? "badge-success"
      : s === "failed" || s === "error" || s === "critical" || s === "blocked" || s === "rejected"
      ? "badge-failed"
      : s === "running" || s === "warn" || s === "warning" || s === "partial" || s === "proposed" || s === "open"
      ? "badge-warn"
      : s === "patrolling" || s === "analyzing" || s === "patching"
      ? "badge-violet"
      : "badge-muted";
  return `<span class="badge ${cls}">${esc(status || "idle")}</span>`;
}

export function toast(message, kind = "info") {
  const stack = document.getElementById("toast-stack");
  if (!stack) return;
  const el = document.createElement("div");
  el.className = `toast ${kind}`;
  el.textContent = message;
  if (kind === "success" || kind === "info") stack.querySelectorAll(".success, .info").forEach(t => t.remove());
  stack.appendChild(el);
  setTimeout(() => {
    el.style.opacity = "0";
    el.style.transform = "translateY(6px)";
    el.style.transition = "all 0.2s";
    setTimeout(() => el.remove(), 220);
  }, 3600);
}
