// Full Platform Views: Orchestrator, SQL Workbench, Lineage, Observability, Governance, Deployments, AI Agent Swarm

import { api } from "./api.js";
import { invalidateInspectorCaches, renderMiniTable } from "./inspector.js";
import { esc, fmtAgo, fmtMs, fmtNum, state, statusBadge, toast } from "./state.js";

function csvCell(v) {
  const s = String(v ?? "");
  return /[",\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

export function resetPanelCaches({ keepSqlText = false } = {}) {
  selectedRunId = null;
  lastSqlResult = null;
  lineageFocus = { nodeId: null, column: null, blast: null };
  if (!keepSqlText) {
    sqlQueryText = `SELECT *\nFROM mart_executive_kpis\nLIMIT 50`;
  }
}

// =========================================================================
// 1. ORCHESTRATOR VIEW (Runs, Gantt Waterfall, Schedules, Backfills)
// =========================================================================

let selectedRunId = null;

export async function renderOrchestratorView(cb) {
  const el = document.getElementById("view-orchestrator");
  if (!el) return;
  const [runsRes, schRes] = await Promise.all([
    api(`/api/workspaces/${state.workspaceId}/runs?env=${state.env}&limit=30`),
    api(`/api/workspaces/${state.workspaceId}/schedules?env=${state.env}`),
  ]);
  const runs = runsRes.runs || [];
  const schedules = schRes.schedules || [];
  if (!selectedRunId || !runs.find((r) => r.id === selectedRunId)) {
    selectedRunId = runs[0]?.id || null;
  }
  const activeRun = runs.find((r) => r.id === selectedRunId);

  el.innerHTML = `
    <div class="panel-page">
      <div class="panel-header">
        <div>
          <h2 class="panel-title">ORCHESTRATOR & EXECUTION WATERFALL // ${esc(state.env.toUpperCase())}</h2>
          <div class="panel-sub">Topological parallel stage runner, cron/interval schedules, and multi-partition backfills.</div>
        </div>
        <div style="display:flex;gap:8px">
          <button class="btn btn-cyan btn-sm" id="orch-backfill-btn">◷ Run 3-Day Backfill</button>
          <button class="btn btn-primary btn-sm" id="orch-run-now">▶ Trigger Full Run</button>
        </div>
      </div>

      <div class="grid-sidebar" style="grid-template-columns:340px 1fr">
        <div class="card">
          <div class="card-title"><span>EXECUTION HISTORY</span><span>${runs.length}</span></div>
          <div style="display:flex;flex-direction:column;gap:5px;max-height:460px;overflow-y:auto">
            ${runs.map((r) => `
              <div class="check-item" data-run-id="${esc(r.id)}" style="cursor:pointer;border-color:${r.id === selectedRunId ? "var(--cyan)" : "var(--border)"}">
                <div style="display:flex;justify-content:space-between;align-items:center">
                  ${statusBadge(r.status)}
                  <span class="mono" style="font-size:10px;color:var(--text-2)">${fmtAgo(r.started_at)}</span>
                </div>
                <div class="mono" style="font-size:11px;color:var(--text-0)">
                  ${esc(r.trigger_type)} by ${esc(r.triggered_by)}
                </div>
                <div class="mono" style="font-size:10px;color:var(--text-2)">
                  ${r.nodes_succeeded}/${r.nodes_total} ok · ${fmtNum(r.total_rows)} rows · ${fmtMs(r.duration_ms)}
                </div>
              </div>
            `).join("") || `<div style="color:var(--text-2)">No runs recorded yet.</div>`}
          </div>
        </div>

        <div class="card">
          <div class="card-title">
            <span>GANTT WATERFALL ${activeRun ? `— ${esc(activeRun.id)}` : ""}</span>
            ${activeRun ? `<span class="mono">${fmtMs(activeRun.duration_ms)} total</span>` : ""}
          </div>
          ${activeRun ? renderGantt(activeRun) : `<div style="color:var(--text-2)">Select a run to inspect stage waterfall.</div>`}
        </div>
      </div>

      <div class="card">
        <div class="card-title">
          <span>AUTOMATED SCHEDULES (CRON & INTERVAL)</span>
          <button class="btn btn-cyan btn-xs" id="sch-new-toggle">+ New Schedule</button>
        </div>
        <div id="sch-form" class="hidden" style="display:grid;grid-template-columns:1.5fr 1fr 1fr auto;gap:8px;align-items:end;padding:8px;background:var(--bg-0);border-radius:4px">
          <div class="field"><label>Schedule Name</label><input id="sch-name" class="input" placeholder="e.g. Every 15s Stream Pulse" /></div>
          <div class="field"><label>Interval (sec)</label><input id="sch-interval" type="number" class="input mono" value="30" /></div>
          <div class="field"><label>Or 5-Field Cron</label><input id="sch-cron" class="input mono" placeholder="*/5 * * * *" /></div>
          <button class="btn btn-emerald btn-sm" id="sch-create">Create</button>
        </div>
        <div class="table-wrap">
          <table class="data-table">
            <thead>
              <tr><th>Name</th><th>Cadence</th><th>Last Run</th><th>Next Run</th><th>State</th><th>Actions</th></tr>
            </thead>
            <tbody>
              ${schedules.map((s) => `
                <tr>
                  <td><strong>${esc(s.name)}</strong></td>
                  <td>${s.cron_expr ? `cron(${esc(s.cron_expr)})` : `every ${s.interval_seconds}s`}</td>
                  <td>${fmtAgo(s.last_run_at)}</td>
                  <td>${esc(s.next_run_at || "—")}</td>
                  <td>${statusBadge(s.enabled ? "success" : "idle")}</td>
                  <td>
                    <button class="btn btn-xs ${s.enabled ? "btn-warn-soft" : "btn-emerald"} sch-toggle" data-id="${esc(s.id)}" data-en="${s.enabled ? "0" : "1"}">
                      ${s.enabled ? "Pause" : "Enable"}
                    </button>
                    <button class="btn btn-xs btn-danger-soft sch-del" data-id="${esc(s.id)}">✕</button>
                  </td>
                </tr>
              `).join("") || `<tr><td colspan="6" style="text-align:center;color:var(--text-2);padding:14px">No schedules configured.</td></tr>`}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  `;

  el.querySelector("#orch-run-now")?.addEventListener("click", async () => {
    await cb.onRunFactory("all");
    await renderOrchestratorView(cb);
  });
  el.querySelector("#orch-backfill-btn")?.addEventListener("click", async () => {
    const today = new Date();
    const dates = [2, 1, 0].map((d) => new Date(today.getTime() - d * 86400000).toISOString().slice(0, 10));
    toast(`Running backfill for partitions: ${dates.join(", ")}...`, "info");
    try {
      const res = await api(`/api/workspaces/${state.workspaceId}/backfill`, {
        method: "POST",
        body: { env: state.env, dates },
      });
      toast(`Backfill completed: ${res.count} partition runs materialized!`, "success");
      await cb.refreshGraph();
      await renderOrchestratorView(cb);
    } catch (e) {
      toast(e.message, "error");
    }
  });
  el.querySelectorAll("[data-run-id]").forEach((row) => {
    row.addEventListener("click", () => {
      selectedRunId = row.dataset.runId;
      renderOrchestratorView(cb);
    });
  });
  el.querySelector("#sch-new-toggle")?.addEventListener("click", () => {
    el.querySelector("#sch-form")?.classList.toggle("hidden");
  });
  el.querySelector("#sch-create")?.addEventListener("click", async () => {
    const name = el.querySelector("#sch-name").value.trim() || "Custom Schedule";
    const interval_seconds = Number(el.querySelector("#sch-interval").value || 0);
    const cron_expr = el.querySelector("#sch-cron").value.trim();
    try {
      await api(`/api/workspaces/${state.workspaceId}/schedules`, {
        method: "POST",
        body: { env: state.env, name, interval_seconds: cron_expr ? 0 : interval_seconds, cron_expr, enabled: true },
      });
      toast(`Schedule "${name}" created & enabled`, "success");
      await renderOrchestratorView(cb);
    } catch (e) {
      toast(e.message, "error");
    }
  });
  el.querySelectorAll(".sch-toggle").forEach((b) => {
    b.addEventListener("click", async () => {
      try {
        await api(`/api/schedules/${b.dataset.id}`, { method: "PATCH", body: { enabled: b.dataset.en === "1" } });
        toast("Schedule updated", "success");
        await renderOrchestratorView(cb);
      } catch (e) { toast(e.message, "error"); }
    });
  });
  el.querySelectorAll(".sch-del").forEach((b) => {
    b.addEventListener("click", async () => {
      try {
        await api(`/api/schedules/${b.dataset.id}`, { method: "DELETE" });
        await renderOrchestratorView(cb);
      } catch (e) { toast(e.message, "error"); }
    });
  });
}

function renderGantt(run) {
  const nrs = run.node_runs || [];
  if (!nrs.length) return `<div style="color:var(--text-2)">No node runs.</div>`;
  const t0 = new Date(run.started_at || Date.now()).getTime();
  const totalSpan = Math.max(run.duration_ms || 1, 10);

  return `
    <div>
      <div class="gantt-row" style="color:var(--text-2);font-size:10px;border-bottom:1px solid var(--border)">
        <span>MACHINE</span><span>EXECUTION TIMELINE</span><span style="text-align:right">ROWS</span><span style="text-align:right">TIME</span>
      </div>
      ${nrs.map((nr) => {
        const nrTs = new Date(nr.started_at || run.started_at || Date.now()).getTime();
        const startOffset = Number.isFinite(nrTs - t0) ? Math.max(0, nrTs - t0) : 0;
        const leftPct = Math.min(96, (startOffset / totalSpan) * 100);
        const widthPct = Math.max(2.5, Math.min(100 - leftPct, ((nr.duration_ms || 1) / totalSpan) * 100));
        return `
          <div class="gantt-row">
            <span title="${esc(nr.node_name)}" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${esc(nr.node_name)}</span>
            <div class="gantt-track" title="${esc(nr.status)} · ${fmtMs(nr.duration_ms)}">
              <div class="gantt-bar ${esc(nr.status)}" style="left:${leftPct.toFixed(1)}%;width:${widthPct.toFixed(1)}%"></div>
            </div>
            <span style="text-align:right;color:var(--text-1)">${fmtNum(nr.rows_out)}</span>
            <span style="text-align:right;color:var(--text-2)">${fmtMs(nr.duration_ms)}</span>
          </div>
        `;
      }).join("")}
      <div style="margin-top:10px;font-size:11px;color:var(--text-2)" class="mono">${esc(run.summary)}</div>
    </div>
  `;
}

// =========================================================================
// 2. SQL WORKBENCH VIEW
// =========================================================================

let sqlQueryText = `SELECT\n  region,\n  total_orders,\n  total_revenue_usd,\n  high_risk_rate_pct,\n  web_sessions,\n  web_conversions\nFROM mart_executive_kpis\nORDER BY total_revenue_usd DESC\nLIMIT 50`;
let lastSqlResult = null;

export async function renderSqlView() {
  const el = document.getElementById("view-sql");
  if (!el) return;
  const tblRes = await api(`/api/workspaces/${state.workspaceId}/tables?env=${state.env}`);
  const tables = tblRes.tables || [];

  el.innerHTML = `
    <div class="panel-page" style="height:100%">
      <div class="panel-header">
        <div>
          <h2 class="panel-title">SQL ANALYTICAL WORKBENCH // ${esc(state.env.toUpperCase())}</h2>
          <div class="panel-sub">Direct SQLite 3.54 warehouse query console with EXPLAIN QUERY PLAN & dynamic RBAC PII masking.</div>
        </div>
        <div style="display:flex;gap:8px">
          <button class="btn btn-ghost btn-sm" id="sql-export-csv" ${lastSqlResult?.rows?.length ? "" : "disabled"}>⤓ Export CSV</button>
          <button class="btn btn-primary btn-sm" id="sql-run-btn">▶ Run Query</button>
        </div>
      </div>

      <div class="grid-sidebar" style="flex:1">
        <div class="card" style="overflow-y:auto;max-height:620px">
          <div class="card-title"><span>WAREHOUSE TABLES</span><span>${tables.length}</span></div>
          ${tables.map((t) => `
            <div class="check-item sql-tbl-pick" data-tbl="${esc(t.name)}" style="cursor:pointer">
              <div style="display:flex;justify-content:space-between;align-items:center">
                <strong class="mono" style="font-size:11px;color:var(--cyan)">${esc(t.name)}</strong>
                <span class="mono" style="font-size:10px;color:var(--text-2)">${fmtNum(t.row_count)} r</span>
              </div>
              <div class="mono" style="font-size:9px;color:var(--text-2)">${esc(t.schema.map((c) => c.name).slice(0, 6).join(", "))}${t.schema.length > 6 ? "…" : ""}</div>
            </div>
          `).join("") || `<div style="color:var(--text-2)">No tables yet. Execute the factory first.</div>`}
        </div>

        <div style="display:flex;flex-direction:column;gap:12px;min-width:0">
          <div class="card">
            <textarea id="sql-console-input" class="code-editor" style="min-height:150px" spellcheck="false">${esc(sqlQueryText)}</textarea>
          </div>

          <div class="card" style="flex:1">
            <div class="card-title">
              <span>RESULTS ${lastSqlResult ? `(${lastSqlResult.row_count} rows · ${lastSqlResult.duration_ms}ms)` : ""}</span>
              ${lastSqlResult?.masked_columns?.length ? `<span class="badge badge-warn">🔒 PII MASKED (${esc(lastSqlResult.role)})</span>` : ""}
            </div>
            ${lastSqlResult?.query_plan?.length ? `
              <div class="log-box" style="max-height:90px;color:var(--cyan)">EXPLAIN QUERY PLAN:\n${esc(lastSqlResult.query_plan.join("\n"))}</div>
            ` : ""}
            ${lastSqlResult ? renderMiniTable(lastSqlResult.columns, lastSqlResult.rows, lastSqlResult.masked_columns || []) : `<div style="color:var(--text-2);font-size:12px">Click "Run Query" or click any warehouse table on the left to inspect data.</div>`}
          </div>
        </div>
      </div>
    </div>
  `;

  el.querySelectorAll(".sql-tbl-pick").forEach((item) => {
    item.addEventListener("click", () => {
      sqlQueryText = `SELECT *\nFROM "${item.dataset.tbl}"\nLIMIT 50`;
      el.querySelector("#sql-console-input").value = sqlQueryText;
      runQuery();
    });
  });

  const runQuery = async () => {
    sqlQueryText = el.querySelector("#sql-console-input").value;
    try {
      lastSqlResult = await api(`/api/workspaces/${state.workspaceId}/sql/query`, {
        method: "POST",
        body: { env: state.env, sql: sqlQueryText, limit: 250 },
      });
      await renderSqlView();
    } catch (e) {
      toast(e.message, "error");
    }
  };

  el.querySelector("#sql-run-btn")?.addEventListener("click", runQuery);
  el.querySelector("#sql-export-csv")?.addEventListener("click", () => {
    if (!lastSqlResult?.rows?.length) return;
    const cols = lastSqlResult.columns;
    const lines = [cols.map(csvCell).join(",")];
    for (const r of lastSqlResult.rows) {
      lines.push(cols.map((c) => csvCell(r[c])).join(","));
    }
    const blob = new Blob([lines.join("\n")], { type: "text/csv;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `query_${state.env}.csv`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  });
}

// =========================================================================
// 3. LINEAGE & IMPACT EXPLORER VIEW
// =========================================================================

let lineageFocus = { nodeId: null, column: null, blast: null };

export async function renderLineageView() {
  const el = document.getElementById("view-lineage");
  if (!el) return;
  const data = await api(`/api/workspaces/${state.workspaceId}/lineage?env=${state.env}`);
  const assets = data.assets || [];
  const colEdges = data.column_edges || [];

  if (!assets.some((a) => a.id === lineageFocus.nodeId)) {
    lineageFocus = { nodeId: assets[0]?.id || null, column: null, blast: null };
  }
  if (lineageFocus.nodeId) {
    const qs = new URLSearchParams({ env: state.env, node_id: lineageFocus.nodeId });
    if (lineageFocus.column) qs.set("column", lineageFocus.column);
    lineageFocus.blast = await api(`/api/workspaces/${state.workspaceId}/lineage/blast-radius?${qs}`);
  }
  const b = lineageFocus.blast;

  el.innerHTML = `
    <div class="panel-page">
      <div class="panel-header">
        <div>
          <h2 class="panel-title">COLUMN-LEVEL LINEAGE & BLAST RADIUS // ${esc(state.env.toUpperCase())}</h2>
          <div class="panel-sub">Parsed from SQL SELECT projections & Python AST — click any asset or column to compute exact upstream provenance & downstream impact.</div>
        </div>
        <div class="mono" style="font-size:11px;color:var(--cyan)">
          ${assets.length} assets · ${colEdges.length} column lineage edges
        </div>
      </div>

      <div class="grid-sidebar" style="grid-template-columns:340px 1fr">
        <div class="card" style="max-height:600px;overflow-y:auto">
          <div class="card-title">SELECT ASSET OR COLUMN</div>
          ${assets.map((a) => `
            <div class="check-item" style="border-color:${a.id === lineageFocus.nodeId ? "var(--cyan)" : "var(--border)"}">
              <div class="lin-asset" data-nid="${esc(a.id)}" style="display:flex;justify-content:space-between;cursor:pointer">
                <strong class="mono" style="font-size:11px">${esc(a.name)}</strong>
                <span class="badge badge-muted">${esc(a.layer)}</span>
              </div>
              <div style="display:flex;flex-wrap:wrap;gap:4px;margin-top:4px">
                ${a.columns.map((c) => `
                  <button class="btn btn-xs ${a.id === lineageFocus.nodeId && lineageFocus.column === c ? "btn-cyan" : "btn-ghost"} lin-col" data-nid="${esc(a.id)}" data-col="${esc(c)}" style="font-family:var(--font-mono);font-size:10px;padding:2px 5px">
                    ${esc(c)}
                  </button>
                `).join("")}
              </div>
            </div>
          `).join("")}
        </div>

        <div style="display:flex;flex-direction:column;gap:12px">
          ${b && !b.error ? `
            <div class="kpi-grid" style="grid-template-columns:repeat(3,1fr)">
              <div class="kpi-card">
                <span class="kpi-label">Focus Target</span>
                <span class="kpi-value" style="font-size:14px;color:var(--cyan)">${esc(b.node_name)}${b.column ? `.${esc(b.column)}` : ""}</span>
              </div>
              <div class="kpi-card">
                <span class="kpi-label">Upstream Sources</span>
                <span class="kpi-value" style="font-size:20px">${b.upstream_nodes.length}</span>
              </div>
              <div class="kpi-card">
                <span class="kpi-label">Downstream Blast Radius</span>
                <span class="kpi-value" style="font-size:20px;color:${b.impact_count > 0 ? "var(--amber)" : "var(--emerald)"}">${b.impact_count} asset(s)</span>
              </div>
            </div>

            <div class="grid-2">
              <div class="card">
                <div class="card-title">⟰ UPSTREAM PROVENANCE</div>
                ${b.upstream_nodes.length ? b.upstream_nodes.map((u) => `
                  <div class="mono" style="font-size:11px;padding:4px 0;border-bottom:1px solid rgba(35,48,68,0.45)">
                    ${esc(u.name)} <span class="badge badge-muted">${esc(u.layer)}</span>
                  </div>
                `).join("") : `<div style="color:var(--text-2);font-size:11px">Origin extractor (no upstream nodes).</div>`}
                ${b.upstream_columns?.length ? `
                  <div class="card-title" style="margin-top:8px">COLUMN SOURCES</div>
                  ${b.upstream_columns.map((c) => `<div class="mono" style="font-size:11px;color:var(--cyan)">← ${esc(c.table_name)}.${esc(c.column)} (${esc(c.transform)})</div>`).join("")}
                ` : ""}
              </div>

              <div class="card">
                <div class="card-title">⟱ DOWNSTREAM IMPACTED ASSETS</div>
                ${b.downstream_nodes.length ? b.downstream_nodes.map((d) => `
                  <div class="mono" style="font-size:11px;padding:4px 0;border-bottom:1px solid rgba(35,48,68,0.45)">
                    ${esc(d.name)} <span class="badge badge-warn">${esc(d.layer)}</span>
                  </div>
                `).join("") : `<div style="color:var(--text-2);font-size:11px">Terminal sink (0 downstream dependencies).</div>`}
                ${b.downstream_columns?.length ? `
                  <div class="card-title" style="margin-top:8px">IMPACTED COLUMNS</div>
                  ${b.downstream_columns.map((c) => `<div class="mono" style="font-size:11px;color:var(--amber)">→ ${esc(c.table_name)}.${esc(c.column)} (${esc(c.transform)})</div>`).join("")}
                ` : ""}
              </div>
            </div>
          ` : ""}

          <div class="card">
            <div class="card-title">COMPLETE COLUMN-LEVEL LINEAGE MATRIX (${colEdges.length} edges)</div>
            <div class="table-wrap" style="max-height:260px">
              <table class="data-table">
                <thead><tr><th>Source Table.Column</th><th>Transform</th><th>Target Table.Column</th></tr></thead>
                <tbody>
                  ${colEdges.slice(0, 120).map((e) => `
                    <tr>
                      <td style="color:var(--cyan)">${esc(e.source_table)}.${esc(e.source_column)}</td>
                      <td><span class="badge badge-muted">${esc(e.transform)}</span></td>
                      <td style="color:var(--emerald)">${esc(e.target_table)}.${esc(e.target_column)}</td>
                    </tr>
                  `).join("")}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      </div>
    </div>
  `;

  el.querySelectorAll(".lin-asset").forEach((n) => {
    n.addEventListener("click", () => {
      lineageFocus.nodeId = n.dataset.nid;
      lineageFocus.column = null;
      renderLineageView();
    });
  });
  el.querySelectorAll(".lin-col").forEach((b) => {
    b.addEventListener("click", () => {
      lineageFocus.nodeId = b.dataset.nid;
      lineageFocus.column = b.dataset.col;
      renderLineageView();
    });
  });
}

// =========================================================================
// 4. OBSERVABILITY & TELEMETRY VIEW
// =========================================================================

export async function renderObservabilityView(cb) {
  const el = document.getElementById("view-observability");
  if (!el) return;
  const obs = await api(`/api/workspaces/${state.workspaceId}/observability?env=${state.env}`);
  const k = obs.kpis;
  const alerts = obs.alerts || [];
  const logs = obs.logs || [];

  el.innerHTML = `
    <div class="panel-page">
      <div class="panel-header">
        <div>
          <h2 class="panel-title">OBSERVABILITY & TELEMETRY CONTROL ROOM // ${esc(state.env.toUpperCase())}</h2>
          <div class="panel-sub">Real-time throughput, SLA compliance, anomaly & drift alerts, and structured execution logs.</div>
        </div>
        <button class="btn btn-ghost btn-sm" id="obs-refresh">↻ Refresh Telemetry</button>
      </div>

      <div class="kpi-grid">
        <div class="kpi-card">
          <span class="kpi-label">Run SLA Success</span>
          <span class="kpi-value" style="color:${k.success_rate_pct >= 90 ? "var(--emerald)" : "var(--amber)"}">${k.success_rate_pct}%</span>
          <span class="kpi-sub">${k.runs_recorded} runs tracked</span>
        </div>
        <div class="kpi-card">
          <span class="kpi-label">Avg Pipeline Latency</span>
          <span class="kpi-value">${fmtMs(k.avg_run_duration_ms)}</span>
          <span class="kpi-sub">End-to-end DAG runtime</span>
        </div>
        <div class="kpi-card">
          <span class="kpi-label">Materialized Rows</span>
          <span class="kpi-value" style="color:var(--cyan)">${fmtNum(k.total_materialized_rows)}</span>
          <span class="kpi-sub">${k.healthy_nodes}/${k.total_nodes} machines healthy</span>
        </div>
        <div class="kpi-card">
          <span class="kpi-label">Open Incidents</span>
          <span class="kpi-value" style="color:${k.open_alerts > 0 ? "var(--red)" : "var(--emerald)"}">${k.open_alerts}</span>
          <span class="kpi-sub">Drift / Quality / Faults</span>
        </div>
      </div>

      <div class="grid-2">
        <div class="card">
          <div class="card-title"><span>RUN DURATION TREND (MS)</span></div>
          ${renderSvgBarChart(obs.series.run_duration_ms, "#22d3ee", "ms")}
        </div>
        <div class="card">
          <div class="card-title"><span>TOTAL ROWS MATERIALIZED PER RUN</span></div>
          ${renderSvgBarChart(obs.series.run_total_rows, "#10b981", "rows")}
        </div>
      </div>

      <div class="grid-2">
        <div class="card">
          <div class="card-title"><span>INCIDENTS & ALERTS (${alerts.length})</span></div>
          <div style="display:flex;flex-direction:column;gap:7px;max-height:320px;overflow-y:auto">
            ${alerts.map((a) => `
              <div class="check-item">
                <div style="display:flex;justify-content:space-between;align-items:center;gap:6px">
                  <div>
                    ${statusBadge(a.severity)}
                    <span class="badge badge-muted">${esc(a.category)}</span>
                    ${a.assigned_agent ? `<span class="badge badge-violet">${esc(a.assigned_agent)}</span>` : ""}
                  </div>
                  <span class="mono" style="font-size:10px;color:var(--text-2)">${fmtAgo(a.created_at)}</span>
                </div>
                <strong style="font-size:12px">${esc(a.title)}</strong>
                <div style="font-size:11px;color:var(--text-1)">${esc(a.message)}</div>
                <div style="display:flex;gap:6px;align-items:center">
                  ${statusBadge(a.status)}
                  ${a.status !== "resolved" ? `<button class="btn btn-emerald btn-xs obs-resolve" data-id="${esc(a.id)}">✓ Resolve</button>` : ""}
                  ${a.status === "open" ? `<button class="btn btn-agent btn-xs obs-triage">◈ Dispatch PATCH-01</button>` : ""}
                </div>
              </div>
            `).join("") || `<div style="color:var(--emerald);font-size:12px">✓ Zero active incidents — all factory telemetry nominal.</div>`}
          </div>
        </div>

        <div class="card">
          <div class="card-title"><span>MACHINE HEALTH MATRIX</span></div>
          <div class="table-wrap" style="max-height:320px">
            <table class="data-table">
              <thead><tr><th>Machine</th><th>Status</th><th>Rows</th><th>Latency</th><th>Throughput</th></tr></thead>
              <tbody>
                ${(obs.node_health || []).map((n) => `
                  <tr>
                    <td><strong>${esc(n.name)}</strong></td>
                    <td>${statusBadge(n.status)}</td>
                    <td>${fmtNum(n.last_row_count)}</td>
                    <td>${fmtMs(n.last_duration_ms)}</td>
                    <td style="color:var(--cyan)">${fmtNum(n.throughput_rps)} r/s</td>
                  </tr>
                `).join("")}
              </tbody>
            </table>
          </div>
        </div>
      </div>

      <div class="card">
        <div class="card-title"><span>STRUCTURED EXECUTION LOGS</span><input id="obs-log-filter" class="input" placeholder="Filter logs..." style="width:240px;padding:3px 7px;font-size:11px" /></div>
        <div id="obs-logs-list" style="display:flex;flex-direction:column;gap:6px;max-height:280px;overflow-y:auto">
          ${logs.slice(0, 30).map((l) => `
            <div class="log-box" data-log-text="${esc((l.node_name + " " + l.logs + " " + l.error).toLowerCase())}" style="padding:6px 8px">
              <div style="display:flex;justify-content:space-between;margin-bottom:3px">
                <strong>${esc(l.node_name)} ${statusBadge(l.status)}</strong>
                <span style="color:var(--text-2)">${fmtMs(l.duration_ms)} · ${fmtAgo(l.ts)}</span>
              </div>
              ${l.error ? `<div style="color:#fca5a5">${esc(l.error)}</div>` : ""}
              <div>${esc(l.logs)}</div>
            </div>
          `).join("")}
        </div>
      </div>
    </div>
  `;

  el.querySelector("#obs-refresh")?.addEventListener("click", () => renderObservabilityView(cb));
  el.querySelectorAll(".obs-resolve").forEach((b) => {
    b.addEventListener("click", async () => {
      try {
        await api(`/api/alerts/${b.dataset.id}`, { method: "PATCH", body: { status: "resolved" } });
        toast("Alert resolved", "success");
        await cb.refreshGraph();
        await renderObservabilityView(cb);
      } catch (e) { toast(e.message, "error"); }
    });
  });
  el.querySelectorAll(".obs-triage").forEach((b) => {
    b.addEventListener("click", () => cb.onSwarmSweep());
  });
  el.querySelector("#obs-log-filter")?.addEventListener("input", (e) => {
    const q = e.target.value.toLowerCase();
    el.querySelectorAll("[data-log-text]").forEach((row) => {
      row.classList.toggle("hidden", q && !row.dataset.logText.includes(q));
    });
  });
}

function renderSvgBarChart(points, color, unit) {
  if (!points || !points.length) {
    return `<div style="height:120px;display:flex;align-items:center;justify-content:center;color:var(--text-2);font-size:11px">No telemetry samples yet.</div>`;
  }
  const vals = points.slice(-24);
  const maxV = Math.max(...vals.map((p) => Number(p.metric_value) || 0), 1);
  const w = 520, h = 120;
  const barW = Math.max(6, Math.floor((w - 20) / vals.length) - 4);
  const bars = vals.map((p, i) => {
    const v = Number(p.metric_value) || 0;
    const bh = Math.max(3, Math.round((v / maxV) * (h - 24)));
    const x = 10 + i * (barW + 4);
    const y = h - 16 - bh;
    return `<rect x="${x}" y="${y}" width="${barW}" height="${bh}" rx="2" fill="${color}" opacity="0.85"><title>${v} ${unit}</title></rect>`;
  }).join("");

  return `
    <svg viewBox="0 0 ${w} ${h}" style="width:100%;height:120px;background:var(--bg-0);border:1px solid var(--border);border-radius:4px">
      ${bars}
      <text x="10" y="14" fill="#687a94" font-size="10" font-family="JetBrains Mono, monospace">max: ${fmtNum(Math.round(maxV))} ${esc(unit)} (${vals.length} samples)</text>
    </svg>
  `;
}

// =========================================================================
// 5. GOVERNANCE, CATALOG, PII & AUDIT VIEW
// =========================================================================

export async function renderGovernanceView(cb) {
  const el = document.getElementById("view-governance");
  if (!el) return;
  const gov = await api(`/api/workspaces/${state.workspaceId}/governance?env=${state.env}`);
  const cols = gov.columns || [];
  const piiCols = cols.filter((c) => c.classification === "PII_HIGH" || c.classification === "CONFIDENTIAL");

  el.innerHTML = `
    <div class="panel-page">
      <div class="panel-header">
        <div>
          <h2 class="panel-title">DATA GOVERNANCE, PII MASKING & AUDIT // ${esc(state.env.toUpperCase())}</h2>
          <div class="panel-sub">Automated PII classification, live role-based dynamic masking policies, asset catalog, and immutable audit trail.</div>
        </div>
        <button class="btn btn-cyan btn-sm" id="gov-rescan">🔍 Re-Scan All Tables for PII</button>
      </div>

      <div class="banner-pii">
        🛡 Active RBAC Role: <strong>${esc(state.role.toUpperCase())}</strong> — Switch the topbar Role dropdown to <strong>Analyst (PII Masked)</strong> to watch PII columns mask dynamically in Data Previews, Wire Taps, and the SQL Workbench!
      </div>

      <div class="card">
        <div class="card-title"><span>SENSITIVE & PII COLUMN MASKING POLICIES (${piiCols.length} flagged of ${cols.length} total columns)</span></div>
        <div class="table-wrap" style="max-height:300px">
          <table class="data-table">
            <thead><tr><th>Table</th><th>Column</th><th>PII Type</th><th>Classification</th><th>Masking Strategy</th></tr></thead>
            <tbody>
              ${cols.map((c) => `
                <tr>
                  <td style="color:var(--cyan)">${esc(c.table_name)}</td>
                  <td><strong>${esc(c.column_name)}</strong></td>
                  <td>${esc(c.pii_type || "—")}</td>
                  <td>
                    <select class="input gov-cls" data-idx="${esc(c.id)}" data-node="${esc(c.node_id)}" data-tbl="${esc(c.table_name)}" data-col="${esc(c.column_name)}" data-dtype="${esc(c.data_type)}" data-pii="${esc(c.pii_type)}" style="padding:2px 5px;font-size:11px">
                      ${["PUBLIC", "INTERNAL", "CONFIDENTIAL", "PII_HIGH"].map((k) => `<option value="${k}" ${c.classification === k ? "selected" : ""}>${k}</option>`).join("")}
                    </select>
                  </td>
                  <td>
                    <select class="input gov-mask" data-node="${esc(c.node_id)}" data-tbl="${esc(c.table_name)}" data-col="${esc(c.column_name)}" data-dtype="${esc(c.data_type)}" data-pii="${esc(c.pii_type)}" data-cls="${esc(c.classification)}" style="padding:2px 5px;font-size:11px">
                      ${["none", "email_mask", "partial", "redact", "hash"].map((m) => `<option value="${m}" ${c.mask_strategy === m ? "selected" : ""}>${m}</option>`).join("")}
                    </select>
                  </td>
                </tr>
              `).join("")}
            </tbody>
          </table>
        </div>
      </div>

      <div class="grid-2">
        <div class="card">
          <div class="card-title"><span>DATA ASSET CATALOG (${gov.catalog.length})</span></div>
          <div class="table-wrap" style="max-height:300px">
            <table class="data-table">
              <thead><tr><th>Asset</th><th>Layer</th><th>Owner</th><th>Rows</th><th>PII Cols</th></tr></thead>
              <tbody>
                ${gov.catalog.map((a) => `
                  <tr>
                    <td><strong>${esc(a.name)}</strong></td>
                    <td><span class="badge badge-muted">${esc(a.layer)}</span></td>
                    <td>${esc(a.owner)}</td>
                    <td>${fmtNum(a.row_count)}</td>
                    <td>${a.pii_count > 0 ? `<span class="badge badge-warn">${a.pii_count} PII</span>` : "0"}</td>
                  </tr>
                `).join("")}
              </tbody>
            </table>
          </div>
        </div>

        <div class="card">
          <div class="card-title"><span>IMMUTABLE AUDIT LOG (${gov.audit_log.length})</span></div>
          <div class="table-wrap" style="max-height:300px">
            <table class="data-table">
              <thead><tr><th>Time</th><th>Actor</th><th>Action</th><th>Summary</th></tr></thead>
              <tbody>
                ${gov.audit_log.map((a) => `
                  <tr>
                    <td>${fmtAgo(a.ts)}</td>
                    <td>${esc(a.actor)}</td>
                    <td><span class="badge badge-info">${esc(a.action)}</span></td>
                    <td title="${esc(a.summary)}">${esc(a.summary)}</td>
                  </tr>
                `).join("")}
              </tbody>
            </table>
          </div>
        </div>
      </div>
    </div>
  `;

  el.querySelector("#gov-rescan")?.addEventListener("click", async () => {
    try {
      const r = await api(`/api/workspaces/${state.workspaceId}/governance/scan`, { method: "POST", body: { env: state.env } });
      toast(`Scanned ${r.scanned_columns} columns for PII`, "success");
      await renderGovernanceView(cb);
    } catch (e) { toast(e.message, "error"); }
  });

  const savePolicy = async (tr) => {
    const clsEl = tr.querySelector(".gov-cls");
    const maskEl = tr.querySelector(".gov-mask");
    try {
      await api("/api/governance/column", {
        method: "PATCH",
        body: {
          workspace_id: state.workspaceId,
          env: state.env,
          node_id: clsEl.dataset.node,
          table_name: clsEl.dataset.tbl,
          column_name: clsEl.dataset.col,
          data_type: clsEl.dataset.dtype,
          pii_type: clsEl.dataset.pii,
          classification: clsEl.value,
          mask_strategy: maskEl.value,
        },
      });
      invalidateInspectorCaches();
      lastSqlResult = null;
      toast(`Policy saved for ${clsEl.dataset.tbl}.${clsEl.dataset.col}`, "success");
      await renderGovernanceView(cb);
    } catch (e) {
      toast(e.message, "error");
      await renderGovernanceView(cb);
    }
  };

  el.querySelectorAll(".gov-cls, .gov-mask").forEach((sel) => {
    sel.addEventListener("change", () => savePolicy(sel.closest("tr")));
  });
}

// =========================================================================
// 6. DEPLOYMENTS, ENVIRONMENTS, DIFF & ROLLBACK VIEW
// =========================================================================

let depSource = "dev";
let depTarget = "staging";

export async function renderDeploymentsView(cb) {
  const el = document.getElementById("view-deployments");
  if (!el) return;
  const dep = await api(`/api/workspaces/${state.workspaceId}/deployments?source_env=${depSource}&target_env=${depTarget}`);
  const diff = dep.diff;
  const val = dep.validation;

  el.innerHTML = `
    <div class="panel-page">
      <div class="panel-header">
        <div>
          <h2 class="panel-title">DEPLOYMENTS, ENVIRONMENT PROMOTION & ROLLBACK</h2>
          <div class="panel-sub">Isolated DEV / STAGING / PROD warehouses with pre-deploy verification gates, code diffs, and immutable releases.</div>
        </div>
        <div style="display:flex;gap:8px">
          <button class="btn btn-ghost btn-sm" id="dep-export">⤓ Export Blueprint JSON</button>
          <button class="btn btn-ghost btn-sm" id="dep-import">⤒ Import Blueprint JSON</button>
        </div>
      </div>

      <div class="kpi-grid" style="grid-template-columns:repeat(3,1fr)">
        ${["dev", "staging", "prod"].map((e) => `
          <div class="kpi-card">
            <span class="kpi-label">${e.toUpperCase()} ENVIRONMENT</span>
            <span class="kpi-value">${dep.env_counts[e] || 0} <span style="font-size:12px;color:var(--text-2)">machines</span></span>
            <span class="kpi-sub">Isolated SQLite analytical warehouse</span>
          </div>
        `).join("")}
      </div>

      <div class="grid-2">
        <div class="card">
          <div class="card-title"><span>PROMOTE RELEASE PIPELINE</span></div>
          <div class="field-row">
            <div class="field">
              <label>Source Environment</label>
              <select id="dep-src" class="input">
                <option value="dev" ${depSource === "dev" ? "selected" : ""}>DEV</option>
                <option value="staging" ${depSource === "staging" ? "selected" : ""}>STAGING</option>
              </select>
            </div>
            <div class="field">
              <label>Target Environment</label>
              <select id="dep-tgt" class="input">
                <option value="staging" ${depTarget === "staging" ? "selected" : ""}>STAGING</option>
                <option value="prod" ${depTarget === "prod" ? "selected" : ""}>PROD</option>
              </select>
            </div>
          </div>
          <div class="field">
            <label>Release Commit Message</label>
            <input id="dep-msg" class="input" placeholder="e.g. Deploy updated fraud scorer & revenue mart" />
          </div>
          <div class="card-title" style="margin-top:4px">
            <span>PRE-DEPLOY VERIFICATION GATE</span>
            ${statusBadge(val.passed ? "passed" : "failed")}
          </div>
          ${val.checks.map((c) => `
            <div class="mono" style="font-size:11px;color:${c.passed ? "var(--emerald)" : "#fca5a5"}">
              ${c.passed ? "✓" : "✕"} ${esc(c.name)}: ${esc(c.message)}
            </div>
          `).join("")}
          <button class="btn btn-primary" id="dep-promote-btn" ${val.passed && depSource !== depTarget ? "" : "disabled"}>
            ⇪ Promote ${depSource.toUpperCase()} → ${depTarget.toUpperCase()} & Verify Run
          </button>
        </div>

        <div class="card">
          <div class="card-title">
            <span>STRUCTURAL & CODE DIFF (${depSource.toUpperCase()} vs ${depTarget.toUpperCase()})</span>
            ${diff.has_changes ? `<span class="badge badge-warn">CHANGES PENDING</span>` : `<span class="badge badge-success">IN SYNC</span>`}
          </div>
          <div class="mono" style="font-size:11px;color:var(--text-1)">
            +${diff.added_nodes.length} nodes · −${diff.removed_nodes.length} nodes · ~${diff.modified_nodes.length} modified · +${diff.added_edges.length}/−${diff.removed_edges.length} conduits
          </div>
          ${diff.added_nodes.map((n) => `<div class="mono diff-add" style="font-size:11px">+ [${esc(n.node_type)}] ${esc(n.name)}</div>`).join("")}
          ${diff.removed_nodes.map((n) => `<div class="mono diff-del" style="font-size:11px">- [${esc(n.node_type)}] ${esc(n.name)}</div>`).join("")}
          ${diff.modified_nodes.map((m) => `
            <div style="margin-top:6px">
              <div class="mono" style="font-size:11px;color:var(--amber)">~ ${esc(m.name)} (${esc(m.fields.join(", "))})</div>
              ${m.code_diff ? `<div class="diff-block">${esc(m.code_diff)}</div>` : ""}
            </div>
          `).join("")}
          ${!diff.has_changes ? `<div style="color:var(--emerald);font-size:12px">Target environment matches source snapshot identically.</div>` : ""}
        </div>
      </div>

      <div class="card">
        <div class="card-title"><span>IMMUTABLE RELEASE HISTORY (${dep.releases.length})</span></div>
        <div class="table-wrap">
          <table class="data-table">
            <thead><tr><th>Version</th><th>Promotion</th><th>Message</th><th>Author</th><th>Deployed</th><th>Action</th></tr></thead>
            <tbody>
              ${dep.releases.map((r) => `
                <tr>
                  <td><strong style="color:var(--cyan)">${esc(r.version)}</strong></td>
                  <td>${esc(r.source_env)} → <strong>${esc(r.target_env)}</strong></td>
                  <td>${esc(r.commit_message)}</td>
                  <td>${esc(r.author)}</td>
                  <td>${fmtAgo(r.deployed_at || r.created_at)}</td>
                  <td><button class="btn btn-warn-soft btn-xs dep-rollback" data-id="${esc(r.id)}" data-ver="${esc(r.version)}" data-env="${esc(r.target_env)}">↶ Rollback</button></td>
                </tr>
              `).join("")}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  `;

  el.querySelector("#dep-src")?.addEventListener("change", (e) => {
    depSource = e.target.value;
    if (depSource === depTarget) depTarget = depSource === "staging" ? "prod" : "staging";
    renderDeploymentsView(cb);
  });
  el.querySelector("#dep-tgt")?.addEventListener("change", (e) => {
    depTarget = e.target.value;
    if (depSource === depTarget) depSource = depTarget === "staging" ? "dev" : "staging";
    renderDeploymentsView(cb);
  });
  el.querySelector("#dep-export")?.addEventListener("click", () => cb.onExportBlueprint());
  el.querySelector("#dep-import")?.addEventListener("click", () => cb.onImportBlueprintModal());

  el.querySelector("#dep-promote-btn")?.addEventListener("click", async () => {
    const commit_message = el.querySelector("#dep-msg").value.trim() || `Promote ${depSource} -> ${depTarget}`;
    toast(`Promoting ${depSource} → ${depTarget}...`, "info");
    try {
      const res = await api(`/api/workspaces/${state.workspaceId}/deployments/promote`, {
        method: "POST",
        body: { source_env: depSource, target_env: depTarget, commit_message, run_after_deploy: true },
      });
      toast(`Released ${res.release.version} to ${depTarget.toUpperCase()} (${res.run?.status || "ok"})!`, "success");
      await renderDeploymentsView(cb);
    } catch (e) { toast(e.message, "error"); }
  });

  el.querySelectorAll(".dep-rollback").forEach((b) => {
    b.addEventListener("click", async () => {
      try {
        const res = await api(`/api/workspaces/${state.workspaceId}/deployments/${b.dataset.id}/rollback`, {
          method: "POST",
          body: { env: b.dataset.env || state.env, run_after_rollback: true },
        });
        toast(`Rolled back to ${b.dataset.ver} as ${res.release.version}`, "warn");
        await cb.refreshGraph();
        await renderDeploymentsView(cb);
      } catch (e) { toast(e.message, "error"); }
    });
  });
}

// =========================================================================
// 7. AUTONOMOUS AI AGENT SWARM CONSOLE VIEW
// =========================================================================

export async function renderAgentsView(cb) {
  const el = document.getElementById("view-agents");
  if (!el) return;
  const { workspaceId, env } = state;
  el.replaceChildren();
  const data = await api(`/api/workspaces/${workspaceId}/agents?env=${env}`);
  if (state.activeView !== "agents" || workspaceId !== state.workspaceId || env !== state.env) return;
  const agents = data.agents || [];
  const actions = data.actions || [];
  const providerNames = { openai: "OpenAI (ChatGPT)", gemini: "Google Gemini", anthropic: "Anthropic Claude" };
  const options = build => state.nodes.filter(n => n.enabled && (build || n.node_type !== "sink")).map(n =>
    `<option value="${esc(n.id)}" ${state.selectedNodeId === n.id ? "selected" : ""}>${build ? "Through " : ""}${esc(n.name)}</option>`
  ).join("");
  state.agents = agents;

  el.innerHTML = `
    <div class="panel-page">
      <div class="panel-header">
        <div>
          <h2 class="panel-title">Agents · ${esc(state.env)}</h2>
          <div class="panel-sub">Review proposed changes, then build the saved design.</div>
        </div>
        <button class="btn btn-ghost btn-sm" id="ag-run-sweep">Check pipeline health</button>
      </div>
      ${state.env !== "dev" ? '<div class="card">Switch to Dev to draft or build a pipeline.</div>' : `
        <div class="agent-work">
          <div class="card">
            <h3>Draft new assets</h3>
            <div class="field-row">
              <div class="field"><label for="ag-source">Start from</label>
                <select class="input" id="ag-source">${options(false)}</select>
              </div>
              <div class="field"><label for="ag-provider">Provider</label>
                <select class="input" id="ag-provider">
                  <option value="local">Local summary</option>
                  ${Object.entries(data.providers || {}).map(([id, p]) => `<option value="${esc(id)}">${esc(providerNames[id] || id)}${p.configured ? " · server key" : ""}</option>`).join("")}
                </select>
              </div>
            </div>
            <div id="ag-credentials" class="field-row hidden">
              <div class="field"><label for="ag-model">Model</label><input id="ag-model" class="input" /></div>
              <div class="field"><label for="ag-key">API key</label><input id="ag-key" autocomplete="off" type="password" class="input" /></div>
            </div>
            <textarea rows="3" class="textarea" id="ag-forge-input" aria-label="Request for the agent" placeholder="Summarize amount by region"></textarea>
            <div class="hint" id="ag-privacy"></div>
            <button id="ag-forge-submit" class="btn btn-agent">Request SQL draft</button>
          </div>
          <div class="card">
            <h3>Build the saved design</h3>
            <div class="field"><label for="ag-target">Build scope</label>
              <select class="input" id="ag-target">
                <option value="">Entire pipeline</option>${options(true)}
              </select>
            </div>
            <div class="hint">The agent runs these assets in development, including configured exports. Deployment is separate.</div>
            <div id="ag-plan" class="build-plan"></div>
            <button id="ag-build" class="btn btn-primary">Ask agent to build</button>
          </div>
        </div>`}

      <!-- AGENT ACTION & PATCH QUEUE -->
      <div class="card">
        <div class="card-title"><span>Proposals and activity (${actions.length})</span></div>
        <div style="display:flex;flex-direction:column;gap:10px">
          ${actions.map((a) => `
            <div class="check-item" style="padding:10px;gap:6px">
              <div style="display:flex;justify-content:space-between;align-items:center;flex-wrap:wrap;gap:6px">
                <div style="display:flex;gap:6px;align-items:center">
                  <span class="badge badge-violet">${esc(a.agent_name)}</span>
                  <strong style="font-size:12px">${esc(a.title)}</strong>
                </div>
                <div style="display:flex;gap:6px;align-items:center">
                  ${statusBadge(a.status)}
                  <span class="mono" style="font-size:10px;color:var(--text-2)">${fmtAgo(a.created_at)}</span>
                </div>
              </div>
              <div style="font-size:11px;color:var(--text-1)">${esc(a.reasoning)}</div>
              ${(a.proposed_patch?.steps || []).map(step => `
                <div><strong>${esc(step.name)}</strong> · ${esc(step.subtype)}</div>
                <pre class="diff-block">${esc(step.code)}</pre>`).join("")}
              ${a.proposed_patch?.new_code ? `
                <div class="diff-block" style="max-height:150px">${esc(a.proposed_patch.new_code)}</div>
              ` : ""}
              ${a.result_summary ? `<div class="mono" style="font-size:11px;color:var(--emerald)">→ ${esc(a.result_summary)}</div>` : ""}
              ${a.status === "proposed" ? `
                <div style="display:flex;gap:6px;margin-top:4px">
                  <button class="btn btn-emerald btn-xs ag-apply" data-id="${esc(a.id)}">${a.action_type === "draft_pipeline" ? "Add to floor" : "Approve & apply"}</button>
                  <button class="btn btn-danger-soft btn-xs ag-reject" data-id="${esc(a.id)}">✕ Reject</button>
                </div>
              ` : ""}
            </div>
          `).join("") || `<div style="color:var(--text-2)">Requested drafts and build results will appear here.</div>`}
        </div>
      </div>
      <details class="advanced"><summary>Agent settings and diagnostics</summary>
      <!-- 5 AGENT DRONE CARDS -->
      <div class="agent-grid">
        ${agents.map((ag) => `
          <div class="agent-card">
            <div style="display:flex;justify-content:space-between;align-items:center">
              <strong class="mono" style="color:var(--violet);font-size:13px">◈ ${esc(ag.name)}</strong>
              ${statusBadge(ag.status)}
            </div>
            <div style="font-size:11px;color:var(--text-1)">${esc(ag.role)}</div>
            <div class="agent-thought">${esc(ag.last_thought || "Standing by.")}</div>
            <div style="display:flex;justify-content:space-between;align-items:center;margin-top:auto;padding-top:4px">
              <span class="mono" style="font-size:10px;color:var(--text-2)">${ag.autopilot ? "AUTOPILOT ON" : "HUMAN APPROVAL"}</span>
              ${ag.agent_id === "GREMLIN-05" ? `
                <div style="display:flex;gap:4px">
                  <button class="btn btn-danger-soft btn-xs ag-chaos" data-sc="schema_drift">Drift Drill</button>
                  <button class="btn btn-warn-soft btn-xs ag-chaos" data-sc="dirty_burst">Dirty Burst</button>
                  <button class="btn btn-ghost btn-xs ag-chaos" data-sc="restore">Restore</button>
                </div>
              ` : `
                <button class="btn btn-xs ${ag.autopilot ? "btn-emerald" : "btn-ghost"} ag-auto-toggle" data-id="${esc(ag.agent_id)}" data-next="${ag.autopilot ? "0" : "1"}">
                  ${ag.autopilot ? "✓ Autopilot" : "Enable Autopilot"}
                </button>
              `}
            </div>
          </div>
        `).join("")}
      </div>

      </details>
    </div>
  `;

  el.querySelector("#ag-run-sweep")?.addEventListener("click", async () => {
    await cb.onSwarmSweep();
  });

  const provider = el.querySelector("#ag-provider");
  if (provider) {
    const target = el.querySelector("#ag-target");
    const key = el.querySelector("#ag-key");
    const model = el.querySelector("#ag-model");
    const input = el.querySelector("#ag-forge-input");
    const source = el.querySelector("#ag-source");
    const draft = el.querySelector("#ag-forge-submit");
    const build = el.querySelector("#ag-build");
    const base = `/api/workspaces/${state.workspaceId}/agents`;
    provider.onchange = () => {
      const p = data.providers[provider.value];
      el.querySelector("#ag-credentials").classList.toggle("hidden", !p);
      key.value = "";
      key.placeholder = p?.configured ? "Use server key" : "For this request only";
      model.value = p?.model || "";
      input.placeholder = p ? "Filter paid orders, then build a daily revenue mart" : "Summarize amount by region";
      el.querySelector("#ag-privacy").textContent = p
        ? "Sends your request, input name and column names and types to this provider. The request and draft are shared with your workspace. Keep secrets out of the prompt."
        : "Offline template for counts and totals. Mention a text column to group by and a number column to sum.";
    };
    provider.onchange();
    if (!source.value) {
      draft.disabled = true;
      input.placeholder = "Add an input in the builder first";
    }
    let expectedAssets;
    target.onchange = () => {
      const enabled = state.nodes.filter(n => n.enabled);
      const scope = new Set([target.value]);
      if (target.value) {
        for (const id of scope) {
          for (const edge of state.edges) {
            if (edge.target_id === id && enabled.some(n => n.id === edge.source_id)) scope.add(edge.source_id);
          }
        }
      }
      const assets = enabled.filter(n => !target.value || scope.has(n.id));
      expectedAssets = Object.fromEntries(assets.map(n => [n.id, n.updated_at]));
      el.querySelector("#ag-plan").innerHTML = assets.map(n => `<span class="badge ${n.node_type === "sink" ? "badge-warn" : "badge-muted"}">${esc(n.name)}${n.node_type === "sink" ? " · export" : ""}</span>`).join("") || "No assets yet";
      build.disabled = !assets.length;
    };
    target.onchange();
    async function request(button, action, body) {
      const label = button.textContent;
      button.disabled = true;
      button.textContent = action === "draft" ? "Drafting…" : "Building…";
      try {
        const result = await api(`${base}/${action}`, { method: "POST", body: { env: "dev", ...body } });
        if (action === "draft") toast("Draft ready for review", "agent");
        else toast(result.summary, result.status === "success" ? "success" : "error");
        if (button.isConnected && state.workspaceId === workspaceId && state.env === env) {
          await cb.refreshGraph();
          await renderAgentsView(cb);
        }
      } catch (e) { toast(e.message, "error"); }
      finally { button.disabled = false; button.textContent = label; }
    }
    draft.onclick = () => {
      if (!input.value.trim()) return toast("Describe what to draft.", "warn");
      const api_key = key.value;
      key.value = "";
      request(draft, "draft", { prompt: input.value, source_id: source.value, provider: provider.value, model: model.value, api_key });
    };
    build.onclick = () => request(build, "build", {
      scope: target.value ? "upstream" : "all", target_node_id: target.value || undefined,
      expected_assets: expectedAssets,
    });
  }

  el.querySelectorAll(".ag-auto-toggle").forEach((b) => {
    b.addEventListener("click", async () => {
      try {
        await api(`/api/workspaces/${state.workspaceId}/agents/${b.dataset.id}/autopilot`, {
          method: "POST",
          body: { enabled: b.dataset.next === "1" },
        });
        toast(`${b.dataset.id} autopilot ${b.dataset.next === "1" ? "ENGAGED" : "disabled"}`, "agent");
        await renderAgentsView(cb);
      } catch (e) { toast(e.message, "error"); }
    });
  });

  el.querySelectorAll(".ag-chaos").forEach((b) => {
    b.addEventListener("click", async () => {
      await cb.onChaosDrill(b.dataset.sc);
      await renderAgentsView(cb);
    });
  });

  el.querySelectorAll(".ag-apply").forEach((b) => {
    b.addEventListener("click", async () => {
      try {
        const res = await api(`/api/agent-actions/${b.dataset.id}/apply`, { method: "POST" });
        toast(res.action?.result_summary || "Patch applied!", "success");
        if (res.nodes?.length) return cb.onShowAsset(res.nodes.at(-1).id);
        await cb.refreshGraph();
        await renderAgentsView(cb);
      } catch (e) { toast(e.message, "error"); }
    });
  });

  el.querySelectorAll(".ag-reject").forEach((b) => {
    b.addEventListener("click", async () => {
      try {
        await api(`/api/agent-actions/${b.dataset.id}/reject`, { method: "POST" });
        toast("Proposal rejected", "info");
        await renderAgentsView(cb);
      } catch (e) { toast(e.message, "error"); }
    });
  });
}
