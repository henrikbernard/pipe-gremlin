// Right-hand Precision Workbench Inspector (Node, Wire Tap Conduit, Factory Overview)

import { api } from "./api.js";
import { esc, fmtAgo, fmtMs, fmtNum, state, statusBadge, toast } from "./state.js";

let previewCache = { key: "", nodeId: "", data: null, search: "", sortBy: "", sortDir: "asc", tableOverride: "" };
let profileCache = { nodeId: "", data: null };
let nodeRunsCache = { nodeId: "", data: null };
let wiretapCache = { edgeId: "", data: null };
let renderSeq = 0;

export function invalidateInspectorCaches(resetFilters = false) {
  previewCache.key = "";
  if (resetFilters) {
    previewCache.nodeId = "";
    previewCache.search = "";
    previewCache.sortBy = "";
    previewCache.sortDir = "asc";
    previewCache.tableOverride = "";
  }
  profileCache.nodeId = "";
  nodeRunsCache.nodeId = "";
  wiretapCache.edgeId = "";
}

export function isInspectorEditingCode() {
  const host = document.getElementById("inspector-panel");
  const active = document.activeElement;
  return Boolean(
    host &&
    active &&
    (host.querySelector("[data-dirty]") ||
      (host.contains(active) && ["TEXTAREA", "INPUT", "SELECT"].includes(active.tagName)))
  );
}

export async function renderInspector(callbacks) {
  const host = document.getElementById("inspector-panel");
  if (!host) return;
  const seq = ++renderSeq;

  const node = state.nodes.find((n) => n.id === state.selectedNodeId);
  const edge = !node ? state.edges.find((e) => e.id === state.selectedEdgeId) : null;

  if (node) {
    if (previewCache.nodeId !== node.id) {
      previewCache = { key: "", nodeId: node.id, data: null, search: "", sortBy: "", sortDir: "asc", tableOverride: "" };
    }
    await renderNodeInspector(host, node, callbacks, seq);
  } else if (edge) {
    await renderEdgeWiretap(host, edge, callbacks, seq);
  } else {
    renderFactoryOverview(host, callbacks);
  }
}

function renderFactoryOverview(host, cb) {
  host.innerHTML = `
    <div class="inspector-header">
      <div class="inspector-title-row">
        <span class="inspector-title">Pipeline</span>
        <button class="btn btn-ghost btn-xs" id="ov-export">Export design</button>
      </div>
    </div>
    <div class="inspector-body">
      ${state.nodes.length ? `
        <div class="asset-list">
          ${state.nodes.map(n => `
            <button class="asset-row" data-id="${esc(n.id)}">
              <span>${esc(n.name)}<small>${esc(assetLabel(n))} · ${fmtNum(n.last_row_count)} rows</small></span>
              ${statusBadge(n.status)}
            </button>`).join("")}
        </div>` : `
        <div class="start-guide">
          <h3>Build your first pipeline</h3>
          <ol>
            <li><strong>Connect a database</strong>Place a Database on the floor, choose a table and run it to load the columns.</li>
            <li><strong>Shape the data</strong>Keep the input selected and add a Transform to filter or rename columns.</li>
            <li><strong>Create a mart</strong>Add a Mart and run the pipeline. Check the rows in Preview before deploying.</li>
          </ol>
        </div>`}
      <button class="btn btn-agent" id="ov-agent">Draft or build with an agent</button>
      ${state.recentRuns.length ? `<div class="card-title">Recent runs</div>
        ${state.recentRuns.slice(0, 4).map(r => `
          <div class="run-line">${statusBadge(r.status)} ${esc(r.trigger_type)} · ${fmtNum(r.total_rows)} rows · ${fmtAgo(r.started_at)}</div>
        `).join("")}` : ""}
    </div>
  `;
  host.querySelector("#ov-export").onclick = () => cb.onExportBlueprint();
  host.querySelector("#ov-agent").onclick = () => cb.onForgePrompt();
  host.querySelectorAll(".asset-row").forEach(b => b.onclick = () => cb.onSelectNode(b.dataset.id));
}

function assetLabel(node) {
  if (node.node_type === "sql") return node.layer === "gold" ? "Mart" : "Transform";
  if (node.node_type === "ingestion") return ["sqlite", "clickhouse"].includes(node.subtype) ? "Database" : node.subtype;
  return node.node_type === "sink" ? "Export" : node.node_type;
}

async function renderEdgeWiretap(host, edge, cb, seq) {
  if (wiretapCache.edgeId !== edge.id) {
    try {
      const wtData = await api(`/api/edges/${edge.id}/wiretap`);
      if (seq !== renderSeq || state.selectedEdgeId !== edge.id) return;
      wiretapCache.data = wtData;
      wiretapCache.edgeId = edge.id;
    } catch (e) {
      if (seq === renderSeq) toast(e.message, "error");
      return;
    }
  }
  if (seq !== renderSeq || state.selectedEdgeId !== edge.id) return;
  const wt = wiretapCache.data;
  const cols = wt?.sample?.columns || [];
  const rows = wt?.sample?.rows || [];
  const masked = wt?.sample?.masked_columns || [];

  host.innerHTML = `
    <div class="inspector-header">
      <div class="inspector-title-row">
        <span class="inspector-title">Connection</span>
        ${statusBadge(edge.status || "flowing")}
      </div>
      <div class="mono" style="font-size:11px;color:var(--cyan)">
        ${esc(wt?.source?.name || edge.source_id)} ──▶ ${esc(wt?.target?.name || edge.target_id)}
      </div>
      <div class="inspector-actions">
        <button class="btn btn-danger-soft btn-xs" id="wt-delete">✕ Disconnect</button>
      </div>
    </div>
    <div class="inspector-body">
      <div class="kpi-grid" style="grid-template-columns:1fr 1fr">
        <div class="kpi-card">
          <span class="kpi-label">Rows Flowing</span>
          <span class="kpi-value" style="font-size:18px">${fmtNum(edge.last_rows)}</span>
        </div>
        <div class="kpi-card">
          <span class="kpi-label">Upstream Latency</span>
          <span class="kpi-value" style="font-size:18px">${fmtMs(edge.last_latency_ms)}</span>
        </div>
      </div>

      ${masked.length ? `<div class="banner-pii">🔒 RBAC Active (${esc(state.role)}): Masked PII columns [${esc(masked.join(", "))}]</div>` : ""}

      <div class="card-title">Sample (${rows.length} of ${fmtNum(wt?.sample?.total_rows || 0)} rows)</div>
      ${renderMiniTable(cols, rows, masked)}
    </div>
  `;

  host.querySelector("#wt-delete")?.addEventListener("click", () => cb.onDeleteEdge(edge.id));
}

async function renderNodeInspector(host, node, cb, seq = ++renderSeq) {
  const tab = state.inspectorTab || "code";

  host.innerHTML = `
    <div class="inspector-header">
      <div class="inspector-title-row">
        <span class="inspector-title">${esc(node.name)}</span>
        <div style="display:flex;gap:5px;align-items:center">
          <span class="badge badge-cyan">${esc(assetLabel(node))}</span>
          ${statusBadge(node.status)}
          <button id="close-asset" class="btn btn-ghost btn-xs" aria-label="Close asset">✕</button>
        </div>
      </div>
      <div class="mono" style="font-size:10px;color:var(--text-2)">
        table: ${esc(node.table_name)} · ${fmtNum(node.last_row_count)} rows · ${fmtMs(node.last_duration_ms)} · ${fmtAgo(node.last_run_at)}
      </div>
      <div class="inspector-actions">
        <button class="btn btn-primary btn-xs" id="nd-run-single">Run asset</button>
        <button class="btn btn-cyan btn-xs" id="nd-run-down">Run downstream</button>
        <button class="btn btn-ghost btn-xs" id="nd-run-up">Run with inputs</button>
        <button class="btn btn-danger-soft btn-xs" id="nd-delete" style="margin-left:auto">🗑</button>
      </div>
    </div>
    <div class="tabs">
      <button class="tab-btn ${tab === "code" ? "active" : ""}" data-tab="code">Configure</button>
      <button class="tab-btn ${tab === "preview" ? "active" : ""}" data-tab="preview">Preview</button>
      <button class="tab-btn ${tab === "profile" ? "active" : ""}" data-tab="profile">Schema</button>
      <button class="tab-btn ${tab === "runs" ? "active" : ""}" data-tab="runs">Runs</button>
    </div>
    <div class="inspector-body" id="inspector-tab-body">
      <div style="color:var(--text-2);font-size:11px">Loading...</div>
    </div>
  `;

  host.querySelector("#close-asset").onclick = () => cb.onClearSelection();
  host.querySelector("#nd-run-single")?.addEventListener("click", () => cb.onRunFactory("single", [node.id]));
  host.querySelector("#nd-run-down")?.addEventListener("click", () => cb.onRunFactory("downstream", [node.id]));
  host.querySelector("#nd-run-up")?.addEventListener("click", () => cb.onRunFactory("upstream", [node.id]));
  host.querySelector("#nd-delete")?.addEventListener("click", () => cb.onDeleteNode(node.id));

  host.querySelectorAll(".tab-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.inspectorTab = btn.dataset.tab;
      renderNodeInspector(host, node, cb);
    });
  });

  const body = host.querySelector("#inspector-tab-body");
  if (tab === "code") renderCodeConfigTab(body, node, cb);
  else if (tab === "preview") await renderPreviewTab(body, node, seq);
  else if (tab === "profile") await renderProfileTab(body, node, seq);
  else if (tab === "runs") await renderRunsTab(body, node, seq);
}

function mappingEditor(input) {
  if (!input) return '<div class="hint">Connect an input to generate SQL or enter a query below.</div>';
  const columns = input.schema || [];
  if (!columns.length) return `<div class="hint">Run ${esc(input.name)} to load columns for filtering and mapping.</div>`;
  return `
    <details class="mapping" open>
      <summary>Filter and map · ${esc(input.name)}</summary>
      <div class="map-fields">
        ${columns.map((c, i) => `<div class="map-row">
          <label><input type="checkbox" checked data-index="${i}"> ${esc(c.name)}</label>
          <input class="input" aria-label="Rename ${esc(c.name)}" placeholder="Rename to…" />
        </div>`).join("")}
      </div>
      <div class="filter-fields">
        <select class="input" id="map-column" aria-label="Filter column"><option value="">No filter</option>
          ${columns.map(c => `<option>${esc(c.name)}</option>`).join("")}
        </select>
        <select class="input" id="map-op" aria-label="Operator">
          ${["=", "!=", ">", ">=", "<", "<=", "LIKE", "IS NULL", "IS NOT NULL"].map(op => `<option>${esc(op)}</option>`).join("")}
        </select>
        <input class="input" id="map-value" placeholder="Value" aria-label="Filter value" />
      </div>
      <button class="btn btn-cyan btn-xs" id="map-generate">Replace SQL with these rules</button>
    </details>`;
}

function generateMapping(body, input) {
  const quote = s => '"' + s.replaceAll('"', '""') + '"';
  const fields = [];
  const aliases = Object.create(null);
  for (const row of body.querySelectorAll(".map-row")) {
    const check = row.querySelector("[data-index]");
    if (!check.checked) continue;
    const alias = row.querySelector(".input").value.trim();
    const name = input.schema[check.dataset.index].name;
    aliases[name] = alias;
    fields.push(quote(name) + (alias ? " AS " + quote(alias) : ""));
  }
  if (!fields.length) return toast("Select at least one column", "warn");
  let sql = `SELECT ${fields.join(", ")}\nFROM {{ ref('${input.table_name}') }}`;
  const column = body.querySelector("#map-column").value;
  const op = body.querySelector("#map-op").value;
  const value = body.querySelector("#map-value").value;
  if (column) {
    let rhs = "";
    if (!op.endsWith("NULL")) {
      const colMeta = (input.schema || []).find(c => c.name === column);
      const colType = String(colMeta?.type || "").toUpperCase();
      const isNumeric = /(INT|REAL|NUM|DEC|FLOAT|DOUB)/.test(colType);
      const trimmed = value.trim();
      rhs = isNumeric && op !== "LIKE" && /^-?\d+(\.\d+)?$/.test(trimmed)
        ? ` ${trimmed}`
        : ` '${value.replaceAll("'", "''")}'`;
    }
    sql += `\nWHERE ${quote(column)} ${op}${rhs}`;
  }
  body.querySelector("#ed-code").value = sql;
  return { aliases, column, op, value, sql };
}

function renderCodeConfigTab(body, node, cb) {
  const cfg = node.config || {};
  const inputs = state.edges.filter(e => e.target_id === node.id).map(e => state.nodes.find(n => n.id === e.source_id)).filter(Boolean);
  let typeSpecific = "";

  if (node.node_type === "sql") {
    typeSpecific = `
      <div class="field-row">
        <div class="field">
          <label>Materialization</label>
          <select id="ed-mat" class="input">
            <option value="table" ${cfg.materialization === "table" ? "selected" : ""}>Table (Atomic Swap)</option>
            <option value="view" ${cfg.materialization === "view" ? "selected" : ""}>View</option>
            <option value="incremental" ${cfg.materialization === "incremental" ? "selected" : ""}>Incremental (Merge)</option>
          </select>
        </div>
        <div class="field">
          <label>Unique Key (Incremental)</label>
          <input id="ed-ukey" class="input mono" value="${esc(cfg.unique_key || "")}" placeholder="e.g. order_id" />
        </div>
      </div>
      <div class="field">
        ${mappingEditor(inputs[0])}
        <label>SQL query</label>
        <textarea id="ed-code" class="code-editor" spellcheck="false">${esc(node.code || "")}</textarea>
      </div>
    `;
  } else if (node.node_type === "python") {
    typeSpecific = `
      <div style="font-size:11px;color:var(--text-2);background:var(--bg-0);border:1px solid var(--border);padding:6px 8px;border-radius:4px">
        SDK: <code class="mono">ctx.input("upstream")</code> · <code class="mono">ctx.sql("SELECT ...")</code> · <code class="mono">ctx.log(...)</code> · <code class="mono">ctx.metric(k, v)</code> · <code class="mono">return rows</code>
      </div>
      <div class="field">
        <label>Python Transform (Isolated Subprocess)</label>
        <textarea id="ed-code" class="code-editor" spellcheck="false" style="min-height:260px">${esc(node.code || "")}</textarea>
      </div>
    `;
  } else if (node.node_type === "ingestion") {
    const subtype = node.subtype || "file";
    const webhookUrl = `${window.location.origin}/api/webhooks/${node.id}?trigger=1`;
    const wsFiles = state.workspaceFiles || [];
    typeSpecific = `
      <div class="field-row">
        <div class="field">
          <label>Connector Type</label>
          <select id="ed-subtype" class="input">
            <option value="file" ${subtype === "file" ? "selected" : ""}>Local / Uploaded File (CSV/TSV/JSON)</option>
            <option value="clickhouse" ${subtype === "clickhouse" ? "selected" : ""}>ClickHouse · HTTPS</option>
            <option value="sqlite" ${subtype === "sqlite" ? "selected" : ""}>External SQLite Database (.db)</option>
            <option value="http" ${subtype === "http" ? "selected" : ""}>REST / HTTP JSON or CSV API</option>
            <option value="webhook" ${subtype === "webhook" ? "selected" : ""}>Live Webhook Receiver</option>
            <option value="csv" ${subtype === "csv" ? "selected" : ""}>Inline CSV Editor</option>
            <option value="json" ${subtype === "json" ? "selected" : ""}>Inline JSON / NDJSON Editor</option>
            <option value="synthetic" ${subtype === "synthetic" ? "selected" : ""}>Synthetic Stream (Dev/Test)</option>
          </select>
        </div>
        <div class="field">
          <label>Load Mode</label>
          <select id="ed-loadmode" class="input">
            <option value="replace" ${cfg.load_mode === "replace" ? "selected" : ""}>Full Replace</option>
            <option value="append" ${cfg.load_mode === "append" ? "selected" : ""}>Append</option>
            <option value="upsert" ${cfg.load_mode === "upsert" ? "selected" : ""}>CDC Upsert (PK)</option>
          </select>
        </div>
      </div>

      ${subtype === "file" ? `
        <div class="field">
          <label>File Path or Glob (*.csv, *.json, *.ndjson, *.tsv)</label>
          <input id="ed-filepath" class="input mono" value="${esc(cfg.file_path || "")}" placeholder="/path/to/data.csv or upload below" />
        </div>
        <div style="display:flex;gap:6px;align-items:center">
          <select id="ed-pick-wsfile" class="input" style="flex:1">
            <option value="">Pick an uploaded workspace file (${wsFiles.length})...</option>
            ${wsFiles.map((f) => `<option value="${esc(f.path)}" ${cfg.file_path === f.path ? "selected" : ""}>${esc(f.name)} (${fmtNum(f.size_bytes)} B)</option>`).join("")}
          </select>
          <button class="btn btn-cyan btn-xs" id="ed-upload-for-node">⤒ Upload File</button>
        </div>
        <div class="field-row">
          <div class="field"><label>Delimiter (optional)</label><input id="ed-delim" class="input mono" value="${esc(cfg.delimiter || "")}" placeholder="auto (, or tab)" /></div>
          <div class="field"><label>Primary Key (Upsert)</label><input id="ed-pk" class="input mono" value="${esc(cfg.primary_key || "")}" placeholder="e.g. id" /></div>
        </div>
      ` : ""}

      ${subtype === "clickhouse" ? `
        <div class="field-row">
          <div class="field"><label>Host or IPv4</label><input class="input" id="ed-host" value="${esc(cfg.host)}" placeholder="db.example.org" /></div>
          <div class="field"><label>HTTPS port</label><input class="input" type="number" id="ed-port" value="${esc(cfg.port || 8443)}" /></div>
          <div class="field"><label>Database</label><input class="input" id="ed-database" value="${esc(cfg.database || 'default')}" /></div>
          <div class="field"><label>User</label><input class="input" id="ed-user" value="${esc(cfg.user || 'default')}" /></div>
        </div>
        <div class="field"><label>Password</label><input type="password" autocomplete="off" class="input" id="ed-password" placeholder="Kept in server memory until restart" /></div>
        <button class="btn btn-cyan btn-sm" id="ed-discover-sqlite">Connect and discover tables</button>
        <div class="hint">Connect before running. Reconnect after restarting the server.</div>
        <div class="field-row">
          <div class="field"><label>Source table</label><input id="ed-srctbl" class="input mono" value="${esc(cfg.source_table)}" /></div>
          <div class="field"><label>Row limit (optional)</label><input id="ed-ch-limit" type="number" min="1" class="input mono" value="${esc(cfg.limit || "")}" placeholder="e.g. 50000" /></div>
        </div>
        <div id="ed-sqlite-tables" class="table-choices"></div>
      ` : ""}

      ${subtype === "sqlite" ? `
        <div class="field">
          <label>External SQLite DB File Path (.db / .sqlite)</label>
          <div style="display:flex;gap:6px">
            <input id="ed-dbpath" class="input mono" style="flex:1" value="${esc(cfg.db_path || cfg.file_path || "")}" placeholder="/path/to/source.db" />
            <button class="btn btn-cyan btn-xs" id="ed-discover-sqlite">Discover Tables</button>
          </div>
        </div>
        <div class="field">
          <label>Source Table (or custom SQL query below)</label>
          <input id="ed-srctbl" class="input mono" value="${esc(cfg.source_table || "")}" placeholder="e.g. orders" />
          <div id="ed-sqlite-tables" style="display:flex;gap:4px;flex-wrap:wrap;margin-top:4px"></div>
        </div>
        <div class="field">
          <label>Optional Custom Extract SQL</label>
          <textarea id="ed-code" class="code-editor" style="min-height:110px" placeholder="SELECT * FROM my_table WHERE updated_at > '2026-01-01'">${esc(node.code || "")}</textarea>
        </div>
      ` : ""}

      ${subtype === "synthetic" ? `
        <div class="field-row">
          <div class="field">
            <label>Stream Dataset</label>
            <select id="ed-dataset" class="input">
              <option value="ecommerce_orders" ${cfg.dataset === "ecommerce_orders" ? "selected" : ""}>E-Commerce Orders</option>
              <option value="crm_customers" ${cfg.dataset === "crm_customers" ? "selected" : ""}>CRM Customers (PII)</option>
              <option value="web_clickstream" ${cfg.dataset === "web_clickstream" ? "selected" : ""}>Web Clickstream</option>
              <option value="iot_sensors" ${cfg.dataset === "iot_sensors" ? "selected" : ""}>IoT Turbine Sensors</option>
              <option value="fintech_ledger" ${cfg.dataset === "fintech_ledger" ? "selected" : ""}>FinTech Ledger</option>
            </select>
          </div>
          <div class="field">
            <label>Batch Size</label>
            <input id="ed-batch" type="number" class="input mono" value="${esc(cfg.batch_size ?? 120)}" />
          </div>
        </div>
        <div class="field-row">
          <div class="field">
            <label>Null Rate (0..1)</label>
            <input id="ed-nullrate" type="number" step="0.01" class="input mono" value="${esc(cfg.null_rate ?? 0.02)}" />
          </div>
          <div class="field">
            <label>Schema Drift Chaos</label>
            <select id="ed-drift" class="input">
              <option value="false" ${!cfg.schema_drift ? "selected" : ""}>Disabled (Normal)</option>
              <option value="true" ${cfg.schema_drift ? "selected" : ""}>ACTIVE (Rename Column)</option>
            </select>
          </div>
        </div>
      ` : ""}

      ${subtype === "http" ? `
        <div class="field-row">
          <div class="field">
            <label>HTTP URL</label>
            <input id="ed-url" class="input mono" value="${esc(cfg.url || "")}" placeholder="https://api.example.com/v1/records" />
          </div>
          <div class="field">
            <label>Method</label>
            <select id="ed-method" class="input">
              <option value="GET" ${(cfg.method || "GET") === "GET" ? "selected" : ""}>GET</option>
              <option value="POST" ${cfg.method === "POST" ? "selected" : ""}>POST</option>
            </select>
          </div>
        </div>
        <div class="field">
          <label>JSON Root Path (optional, e.g. data.items)</label>
          <input id="ed-jpath" class="input mono" value="${esc(cfg.json_path || "")}" placeholder="Leave blank if root is array" />
        </div>
      ` : ""}

      ${(subtype === "csv" || subtype === "json") ? `
        <div class="field">
          <label>Inline ${subtype.toUpperCase()} Payload</label>
          <textarea id="ed-code" class="code-editor" style="min-height:180px" placeholder="Paste CSV or JSON rows...">${esc(node.code || "")}</textarea>
        </div>
      ` : ""}

      <div class="card" style="padding:8px">
        <div class="card-title">
          <span>LIVE WEBHOOK ENDPOINT</span>
          <button class="btn btn-emerald btn-xs" id="ed-send-test-wh">⚡ Push Test Event</button>
        </div>
        <div class="mono" style="font-size:10px;color:var(--cyan);word-break:break-all">curl -X POST "${esc(webhookUrl)}" -H "Content-Type: application/json" -d '[{"id":"EVT-1","value":420.5,"status":"ok"}]'</div>
      </div>
    `;
  } else if (node.node_type === "quality") {
    const checks = cfg.checks || [];
    typeSpecific = `
      <div class="card-title">
        <span>DATA CONTRACT ASSERTIONS (${checks.length})</span>
        <button class="btn btn-emerald btn-xs" id="qg-add-check">+ Add Check</button>
      </div>
      <div id="qg-checks-list" style="display:flex;flex-direction:column;gap:7px">
        ${checks.map((c, i) => `
          <div class="check-item" data-idx="${i}">
            <div style="display:flex;justify-content:space-between;align-items:center;gap:6px">
              <strong class="mono" style="font-size:11px">${esc(c.name || c.type)}</strong>
              <div style="display:flex;gap:5px;align-items:center">
                <span class="badge ${c.severity === "block" ? "badge-failed" : "badge-warn"}">${esc(c.severity || "block")}</span>
                <button class="btn btn-ghost btn-xs qg-del-check" data-idx="${i}">✕</button>
              </div>
            </div>
            <div class="mono" style="font-size:10px;color:var(--text-2)">
              type=${esc(c.type)} ${c.column ? `· col=${esc(c.column)}` : ""} ${c.min !== undefined && c.min !== null ? `· min=${esc(c.min)}` : ""} ${c.max !== undefined && c.max !== null ? `· max=${esc(c.max)}` : ""} ${c.values ? `· values=[${esc(c.values.join(","))}]` : ""}
            </div>
          </div>
        `).join("")}
      </div>
      <div id="qg-new-form" class="card hidden" style="padding:10px">
        <div class="field-row">
          <div class="field">
            <label>Check Type</label>
            <select id="new-chk-type" class="input">
              <option value="not_null">not_null</option>
              <option value="unique">unique</option>
              <option value="range">range</option>
              <option value="row_count">row_count</option>
              <option value="accepted_values">accepted_values</option>
              <option value="freshness">freshness</option>
            </select>
          </div>
          <div class="field">
            <label>Severity</label>
            <select id="new-chk-sev" class="input">
              <option value="block">block (Halt Pipeline)</option>
              <option value="warn">warn (Alert Only)</option>
            </select>
          </div>
        </div>
        <div class="field-row">
          <div class="field"><label>Column</label><input id="new-chk-col" class="input mono" placeholder="e.g. order_id" /></div>
          <div class="field"><label>Min / Max (or Values CSV)</label><input id="new-chk-val" class="input mono" placeholder="e.g. 0,50000" /></div>
        </div>
        <button class="btn btn-emerald btn-xs" id="qg-confirm-add">Save Check</button>
      </div>
    `;
  } else if (node.node_type === "sink") {
    const fmt = cfg.format || "json";
    const fname = `${node.workspace_id}_${node.env}_${node.table_name}.${fmt === "csv" ? "csv" : fmt === "ndjson" ? "ndjson" : "json"}`;
    typeSpecific = `
      <div class="field">
        <label>Export / Activation Destination</label>
        <select id="ed-fmt" class="input">
          <option value="json" ${fmt === "json" ? "selected" : ""}>JSON Artifact (.json)</option>
          <option value="csv" ${fmt === "csv" ? "selected" : ""}>CSV File (.csv)</option>
          <option value="ndjson" ${fmt === "ndjson" ? "selected" : ""}>NDJSON Stream (.ndjson)</option>
          <option value="sqlite" ${fmt === "sqlite" ? "selected" : ""}>External SQLite Database (.db)</option>
          <option value="webhook" ${fmt === "webhook" ? "selected" : ""}>HTTP POST Webhook Push</option>
        </select>
      </div>
      ${fmt === "sqlite" ? `
        <div class="field-row">
          <div class="field"><label>Target SQLite DB Path</label><input id="ed-tdb" class="input mono" value="${esc(cfg.target_db_path || "")}" placeholder="(default exports/<ws>_export.db)" /></div>
          <div class="field"><label>Target Table Name</label><input id="ed-ttbl" class="input mono" value="${esc(cfg.target_table || node.table_name)}" /></div>
        </div>
      ` : fmt === "webhook" ? `
        <div class="field"><label>Webhook Destination URL</label><input id="ed-whurl" class="input mono" value="${esc(cfg.webhook_url || "")}" placeholder="https://hooks.example.com/ingest" /></div>
      ` : `
        <div class="card" style="padding:10px">
          <div class="card-title">LATEST ARTIFACT</div>
          <div class="mono" style="font-size:11px;color:var(--text-1)">${esc(fname)}</div>
          <a class="btn btn-cyan btn-xs" href="/api/exports/${encodeURIComponent(fname)}" target="_blank" style="text-decoration:none;margin-top:4px">⤓ Download Export Artifact</a>
        </div>
      `}
    `;
  }

  body.innerHTML = `
    <div class="field-row">
      <div class="field">
        <label>Asset name</label>
        <input id="ed-name" class="input mono" value="${esc(node.name)}" />
      </div>
      <div class="field">
        <label>Layer</label>
        <select id="ed-layer" class="input">
          <option value="bronze" ${node.layer === "bronze" ? "selected" : ""}>Bronze (Raw)</option>
          <option value="silver" ${node.layer === "silver" ? "selected" : ""}>Silver (Refined)</option>
          <option value="gold" ${node.layer === "gold" ? "selected" : ""}>Gold (Mart/Certified)</option>
          <option value="ops" ${node.layer === "ops" ? "selected" : ""}>Ops (Quality/SLA)</option>
        </select>
      </div>
    </div>
    ${inputs.length ? `<div class="hint">Inputs · ${inputs.map(n => esc(n.name)).join(", ")}</div>` : ""}
    ${typeSpecific}
    <details class="advanced"><summary>Advanced settings</summary>
    <div class="field-row">
      <div class="field">
        <label>Owner Team</label>
        <input id="ed-owner" class="input" value="${esc(node.owner || "")}" />
      </div>
      <div class="field">
        <label>Retries on Fault</label>
        <input id="ed-retries" type="number" min="0" max="5" class="input mono" value="${esc(cfg.retries ?? 0)}" />
      </div>
    </div>
    <div class="field">
      <label>Description</label>
      <input id="ed-desc" class="input" value="${esc(node.description || "")}" />
    </div>

    </details>
    <div class="save-row">
      <button class="btn btn-cyan" id="ed-save" style="flex:1">Save</button>
      <button class="btn btn-primary" id="ed-save-run" style="flex:1">Save & run</button>
    </div>
  `;

  body.oninput = () => { body.dataset.dirty = "true"; };
  let mapping = cfg.mapping?.sql === node.code ? cfg.mapping : null;
  const mapCol = body.querySelector("#map-column");
  const mapOp = body.querySelector("#map-op");
  const mapVal = body.querySelector("#map-value");
  const syncFilterInputs = () => {
    if (!mapCol || !mapOp || !mapVal) return;
    mapVal.disabled = !mapCol.value || mapOp.value.endsWith("NULL");
  };
  if (mapping && mapCol) {
    const savedAliases = mapping.aliases && typeof mapping.aliases === "object" ? mapping.aliases : null;
    if (savedAliases) {
      body.querySelectorAll(".map-row").forEach((row, i) => {
        const name = inputs[0].schema[i].name;
        row.querySelector("[data-index]").checked = Object.hasOwn(savedAliases, name);
        row.querySelector(".input").value = savedAliases[name] || "";
      });
    }
    mapCol.value = mapping.column || "";
    mapOp.value = mapping.op || "=";
    mapVal.value = mapping.value || "";
  }
  mapCol?.addEventListener("change", syncFilterInputs);
  mapOp?.addEventListener("change", syncFilterInputs);
  syncFilterInputs();
  body.querySelector("#map-generate")?.addEventListener("click", () => {
    mapping = generateMapping(body, inputs[0]) || mapping;
    body.dataset.dirty = "true";
  });
  // Quality Gate check list mutations (clone before mutating so failed PATCH doesn't corrupt local array)
  const baseChecks = JSON.parse(JSON.stringify(cfg.checks || []));
  body.querySelector("#qg-add-check")?.addEventListener("click", () => {
    body.querySelector("#qg-new-form")?.classList.toggle("hidden");
  });
  body.querySelectorAll(".qg-del-check").forEach((b) => {
    b.addEventListener("click", async () => {
      const nextChecks = baseChecks.filter((_, idx) => idx !== Number(b.dataset.idx));
      await cb.onUpdateNode(node.id, { config: { ...cfg, checks: nextChecks } });
    });
  });
  body.querySelector("#qg-confirm-add")?.addEventListener("click", async () => {
    const ctype = body.querySelector("#new-chk-type").value;
    const sev = body.querySelector("#new-chk-sev").value;
    const col = body.querySelector("#new-chk-col").value.trim();
    const rawVal = body.querySelector("#new-chk-val").value.trim();
    const item = { name: `${ctype}_${col || "tbl"}`, type: ctype, column: col, severity: sev };
    if (ctype === "range" || ctype === "row_count") {
      const parts = rawVal.split(",").map((s) => s.trim());
      if (parts[0] !== "" && parts[0] !== undefined) {
        const n0 = Number(parts[0]);
        if (!Number.isFinite(n0)) return toast("Invalid numeric min bound.", "warn");
        item.min = n0;
      }
      if (parts[1] !== "" && parts[1] !== undefined) {
        const n1 = Number(parts[1]);
        if (!Number.isFinite(n1)) return toast("Invalid numeric max bound.", "warn");
        item.max = n1;
      }
    } else if (ctype === "accepted_values") {
      item.values = rawVal.split(",").map((s) => s.trim()).filter(Boolean);
    } else if (ctype === "freshness") {
      const sec = Number(rawVal);
      item.max_age_seconds = Number.isFinite(sec) && sec > 0 ? sec : 3600;
    }
    const nextChecks = [...baseChecks, item];
    await cb.onUpdateNode(node.id, { config: { ...cfg, checks: nextChecks } });
  });

  // Switch ingestion subtype or sink format immediately re-renders fields
  body.querySelector("#ed-subtype")?.addEventListener("change", async (e) => {
    const name = body.querySelector("#ed-name").value;
    renderCodeConfigTab(body, { ...node, name, subtype: e.target.value, code: "", config: {} }, cb);
  });
  body.querySelector("#ed-fmt")?.addEventListener("change", async (e) => {
    await cb.onUpdateNode(node.id, { subtype: e.target.value, config: { ...cfg, format: e.target.value } });
  });

  // Real builder connector interactions (file picker, upload, SQLite discovery, test webhook)
  body.querySelector("#ed-pick-wsfile")?.addEventListener("change", (e) => {
    if (e.target.value) body.querySelector("#ed-filepath").value = e.target.value;
  });
  body.querySelector("#ed-upload-for-node")?.addEventListener("click", () => {
    cb.onUploadFileForNode?.(node.id);
  });
  const connectionFields = () => ({
    host: body.querySelector("#ed-host").value.trim(),
    port: Number(body.querySelector("#ed-port").value) || 8443,
    database: body.querySelector("#ed-database").value.trim(),
    user: body.querySelector("#ed-user").value.trim(),
  });
  body.querySelector("#ed-discover-sqlite")?.addEventListener("click", async () => {
    const remote = node.subtype === "clickhouse";
    const password = body.querySelector("#ed-password");
    const fields = remote ? { ...connectionFields(), password: password.value || undefined }
      : { db_path: body.querySelector("#ed-dbpath").value.trim() };
    if (!remote && !fields.db_path) return toast("Enter the SQLite path first", "warn");
    try {
      const res = await api(`/api/workspaces/${state.workspaceId}/connectors/${node.subtype}-tables`, {
        method: "POST", body: fields,
      });
      if (password) password.value = "";
      const hostTbls = body.querySelector("#ed-sqlite-tables");
      hostTbls.innerHTML = (res.tables || []).map((t) =>
        `<button class="btn btn-ghost btn-xs sq-pick" data-t="${esc(t.name)}">${esc(t.name)}</button>`
      ).join("") || `<span class="mono" style="font-size:10px;color:var(--text-2)">No tables found</span>`;
      hostTbls.querySelectorAll(".sq-pick").forEach((b) => {
        b.addEventListener("click", () => {
          body.querySelector("#ed-srctbl").value = b.dataset.t;
          body.dataset.dirty = "true";
        });
      });
      toast(`Found ${(res.tables || []).length} tables`, "success");
    } catch (e) {
      toast(e.message, "error");
    }
  });
  body.querySelector("#ed-send-test-wh")?.addEventListener("click", async () => {
    try {
      const res = await api(`/api/webhooks/${node.id}?trigger=1`, {
        method: "POST",
        body: [{ event_id: `WH-${Date.now() % 10000}`, source: "ui_test", amount_usd: 199.5, status: "ok" }],
      });
      toast(`Webhook event ingested -> run ${res.run?.status || "queued"}!`, "success");
      await cb.refreshGraph();
    } catch (e) {
      toast(e.message, "error");
    }
  });

  const collectPatch = () => {
    const nextCfg = { ...cfg, retries: Number(body.querySelector("#ed-retries")?.value || 0) };
    const patch = {
      name: body.querySelector("#ed-name").value.trim() || node.name,
      layer: body.querySelector("#ed-layer").value,
      owner: body.querySelector("#ed-owner").value.trim(),
      description: body.querySelector("#ed-desc").value.trim(),
      config: nextCfg,
    };
    const codeEl = body.querySelector("#ed-code");
    if (codeEl) patch.code = codeEl.value;
    if (node.node_type === "sql") {
      if (mapping && mapping.sql === patch.code) nextCfg.mapping = mapping;
      else delete nextCfg.mapping;
      nextCfg.materialization = body.querySelector("#ed-mat").value;
      nextCfg.unique_key = body.querySelector("#ed-ukey").value.trim();
    } else if (node.node_type === "ingestion") {
      patch.subtype = body.querySelector("#ed-subtype").value;
      patch.code = codeEl?.value || "";
      if (patch.subtype === "clickhouse") {
        Object.assign(nextCfg, connectionFields());
        const rawLim = body.querySelector("#ed-ch-limit")?.value.trim();
        if (rawLim) nextCfg.limit = Number(rawLim);
        else delete nextCfg.limit;
      }
      nextCfg.load_mode = body.querySelector("#ed-loadmode").value;
      if (body.querySelector("#ed-filepath")) nextCfg.file_path = body.querySelector("#ed-filepath").value.trim();
      if (body.querySelector("#ed-delim")) nextCfg.delimiter = body.querySelector("#ed-delim").value;
      if (body.querySelector("#ed-pk")) nextCfg.primary_key = body.querySelector("#ed-pk").value.trim();
      if (body.querySelector("#ed-dbpath")) nextCfg.db_path = body.querySelector("#ed-dbpath").value.trim();
      if (body.querySelector("#ed-srctbl")) nextCfg.source_table = body.querySelector("#ed-srctbl").value.trim();
      if (body.querySelector("#ed-dataset")) nextCfg.dataset = body.querySelector("#ed-dataset").value;
      if (body.querySelector("#ed-batch")) nextCfg.batch_size = Number(body.querySelector("#ed-batch").value || 120);
      if (body.querySelector("#ed-nullrate")) nextCfg.null_rate = Number(body.querySelector("#ed-nullrate").value || 0);
      if (body.querySelector("#ed-drift")) nextCfg.schema_drift = body.querySelector("#ed-drift").value === "true";
      if (body.querySelector("#ed-url")) nextCfg.url = body.querySelector("#ed-url").value.trim();
      if (body.querySelector("#ed-method")) nextCfg.method = body.querySelector("#ed-method").value;
      if (body.querySelector("#ed-jpath")) nextCfg.json_path = body.querySelector("#ed-jpath").value.trim();
    } else if (node.node_type === "sink") {
      nextCfg.format = body.querySelector("#ed-fmt").value;
      patch.subtype = nextCfg.format;
      if (body.querySelector("#ed-tdb")) nextCfg.target_db_path = body.querySelector("#ed-tdb").value.trim();
      if (body.querySelector("#ed-ttbl")) nextCfg.target_table = body.querySelector("#ed-ttbl").value.trim();
      if (body.querySelector("#ed-whurl")) nextCfg.webhook_url = body.querySelector("#ed-whurl").value.trim();
    }
    return patch;
  };

  async function save(run) {
    if (body.querySelector("#ed-password")?.value) return toast("Connect and discover tables first", "warn");
    const patch = collectPatch();
    const ok = await cb.onUpdateNode(node.id, patch);
    if (!ok) return;
    if (run) await cb.onRunFactory("single", [node.id]);
    else toast(`Saved ${patch.name}`, "success");
  }
  body.querySelector("#ed-save").onclick = () => save(false);
  body.querySelector("#ed-save-run").onclick = () => save(true);
}

async function renderPreviewTab(body, node, seq = ++renderSeq) {
  const key = `${node.id}:${state.role}:${previewCache.search}:${previewCache.sortBy}:${previewCache.sortDir}:${previewCache.tableOverride}`;
  if (previewCache.key !== key) {
    try {
      const qs = new URLSearchParams({
        limit: "80",
        search: previewCache.search,
        sort_by: previewCache.sortBy,
        sort_dir: previewCache.sortDir,
      });
      if (previewCache.tableOverride) qs.set("table", previewCache.tableOverride);
      const data = await api(`/api/nodes/${node.id}/preview?${qs}`);
      if (seq !== renderSeq || state.selectedNodeId !== node.id) return;
      previewCache.data = data;
      previewCache.key = key;
    } catch (e) {
      if (seq === renderSeq) body.innerHTML = `<div class="badge badge-failed">${esc(e.message)}</div>`;
      return;
    }
  }
  if (seq !== renderSeq || state.selectedNodeId !== node.id) return;

  const d = previewCache.data;
  const masked = d.masked_columns || [];

  body.innerHTML = `
    <div style="display:flex;gap:6px;align-items:center">
      <input id="prev-search" class="input" placeholder="Filter rows..." value="${esc(previewCache.search)}" style="flex:1" />
      ${node.node_type === "quality" ? `
        <button class="btn btn-warn-soft btn-xs" id="prev-toggle-q">
          ${previewCache.tableOverride ? "View Clean" : "Quarantine"}
        </button>
      ` : ""}
      <button class="btn btn-ghost btn-xs" id="prev-refresh">↻</button>
    </div>
    ${masked.length ? `<div class="banner-pii">🔒 Dynamic PII Masking active for role <strong>${esc(d.role)}</strong>: ${esc(masked.join(", "))}</div>` : ""}
    <div class="mono" style="font-size:10px;color:var(--text-2)">
      ${d.exists ? `Table "${esc(d.table_name)}" · Showing ${d.rows.length} of ${fmtNum(d.total_rows)} rows` : `Table "${esc(d.table_name)}" not materialized yet — run this machine first.`}
    </div>
    ${d.exists ? renderMiniTable(d.columns, d.rows, masked, true) : ""}
  `;

  body.querySelector("#prev-search")?.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      previewCache.search = e.target.value.trim();
      renderPreviewTab(body, node, ++renderSeq);
    }
  });
  body.querySelector("#prev-refresh")?.addEventListener("click", () => {
    previewCache.key = "";
    renderPreviewTab(body, node, ++renderSeq);
  });
  body.querySelector("#prev-toggle-q")?.addEventListener("click", () => {
    previewCache.tableOverride = previewCache.tableOverride ? "" : `${node.table_name}__quarantine`;
    previewCache.key = "";
    renderPreviewTab(body, node, ++renderSeq);
  });
  body.querySelectorAll("th[data-col]").forEach((th) => {
    th.addEventListener("click", () => {
      const col = th.dataset.col;
      if (previewCache.sortBy === col) previewCache.sortDir = previewCache.sortDir === "asc" ? "desc" : "asc";
      else { previewCache.sortBy = col; previewCache.sortDir = "asc"; }
      renderPreviewTab(body, node, ++renderSeq);
    });
  });
}

async function renderProfileTab(body, node, seq = ++renderSeq) {
  const profKey = `${node.id}:${state.role}`;
  if (profileCache.nodeId !== profKey) {
    try {
      const profData = await api(`/api/nodes/${node.id}/profile`);
      if (seq !== renderSeq || state.selectedNodeId !== node.id) return;
      profileCache.data = profData;
      profileCache.nodeId = profKey;
    } catch (e) {
      if (seq === renderSeq) body.innerHTML = `<div class="badge badge-failed">${esc(e.message)}</div>`;
      return;
    }
  }
  if (seq !== renderSeq || state.selectedNodeId !== node.id) return;
  const p = profileCache.data;
  if (!p?.exists) {
    body.innerHTML = `<div style="color:var(--text-2)">Run this node to compute statistical column profiles.</div>`;
    return;
  }

  body.innerHTML = `
    <div style="display:flex;justify-content:space-between;align-items:center">
      <span class="mono" style="font-size:11px;color:var(--cyan)">${fmtNum(p.row_count)} rows · ${p.columns.length} columns</span>
      <span class="mono" style="font-size:10px;color:var(--text-2)">Indexes: ${p.indexes?.length ? esc(p.indexes.join(", ")) : "none"}</span>
    </div>
    <div style="display:flex;flex-direction:column;gap:8px">
      ${p.columns.map((c) => `
        <div class="card" style="padding:9px;gap:5px">
          <div style="display:flex;justify-content:space-between;align-items:center">
            <strong class="mono" style="font-size:12px">${esc(c.name)}${c.masked ? " 🔒" : ""}</strong>
            <span class="badge badge-muted">${esc(c.type)}</span>
          </div>
          <div class="mono" style="font-size:10px;color:var(--text-1);display:flex;gap:10px;flex-wrap:wrap">
            <span>Nulls: <strong style="color:${c.null_pct > 0 ? "var(--amber)" : "var(--emerald)"}">${c.null_pct}%</strong></span>
            <span>Distinct: <strong>${fmtNum(c.distinct_count)}</strong></span>
            ${c.avg != null ? `<span>Avg: <strong>${esc(c.avg)}</strong></span>` : ""}
          </div>
          <div class="mono" style="font-size:10px;color:var(--text-2)">
            min=${esc(c.min ?? "—")} · max=${esc(c.max ?? "—")}
          </div>
        </div>
      `).join("")}
    </div>
  `;
}

async function renderRunsTab(body, node, seq = ++renderSeq) {
  if (nodeRunsCache.nodeId !== node.id) {
    try {
      const rdata = await api(`/api/nodes/${node.id}/runs`);
      if (seq !== renderSeq || state.selectedNodeId !== node.id) return;
      nodeRunsCache.data = rdata;
      nodeRunsCache.nodeId = node.id;
    } catch (e) {
      if (seq === renderSeq) body.innerHTML = `<div class="badge badge-failed">${esc(e.message)}</div>`;
      return;
    }
  }
  if (seq !== renderSeq || state.selectedNodeId !== node.id) return;
  const runs = nodeRunsCache.data?.node_runs || [];
  if (!runs.length) {
    body.innerHTML = `<div style="color:var(--text-2)">No execution history for this node yet.</div>`;
    return;
  }

  body.innerHTML = runs.slice(0, 8).map((r) => `
    <div class="card" style="padding:10px;gap:6px">
      <div style="display:flex;justify-content:space-between;align-items:center">
        ${statusBadge(r.status)}
        <span class="mono" style="font-size:10px;color:var(--text-2)">${fmtMs(r.duration_ms)} · ${fmtNum(r.rows_out)} rows · ${fmtAgo(r.finished_at || r.started_at)}</span>
      </div>
      ${r.error ? `<div class="log-box" style="color:#fca5a5;border-color:rgba(239,68,68,0.4)">${esc(r.error)}</div>` : ""}
      ${r.quality?.results?.length ? `
        <div style="display:flex;flex-direction:column;gap:3px">
          ${r.quality.results.map((q) => `
            <div class="mono" style="font-size:10px;color:${q.passed ? "var(--emerald)" : "#fca5a5"}">
              ${q.passed ? "✓" : "✕"} ${esc(q.name)}: ${esc(q.message)}
            </div>
          `).join("")}
        </div>
      ` : ""}
      ${r.schema_diff?.has_drift ? `
        <div class="banner-pii">Schema Drift: +[${esc((r.schema_diff.added || []).join(","))}] -[${esc((r.schema_diff.removed || []).join(","))}]</div>
      ` : ""}
      ${r.logs ? `<div class="log-box">${esc(r.logs)}</div>` : ""}
    </div>
  `).join("");
}

export function renderMiniTable(cols, rows, maskedCols = [], sortable = false) {
  if (!cols || !cols.length) {
    return `<div style="color:var(--text-2);font-size:11px">No columns to display.</div>`;
  }
  const mset = new Set(maskedCols);
  return `
    <div class="table-wrap">
      <table class="data-table">
        <thead>
          <tr>
            ${cols.map((c) => `<th ${sortable ? `data-col="${esc(c)}"` : ""}>${esc(c)}${mset.has(c) ? " 🔒" : ""}</th>`).join("")}
          </tr>
        </thead>
        <tbody>
          ${rows.length ? rows.map((r) => `
            <tr>
              ${cols.map((c) => `<td class="${mset.has(c) ? "masked-cell" : ""}" title="${esc(r[c] ?? "")}">${esc(r[c] ?? "NULL")}</td>`).join("")}
            </tr>
          `).join("") : `<tr><td colspan="${cols.length}" style="color:var(--text-2);text-align:center;padding:16px">0 rows</td></tr>`}
        </tbody>
      </table>
    </div>
  `;
}
