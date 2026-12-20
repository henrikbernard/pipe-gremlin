// Main Pipe Gremlin Application Bootstrap: 3D Foundry, Real File Builder, Live SSE & Command Palette

import { api, connectSSE, setAuthContext } from "./api.js";
import { FactoryCanvas } from "./canvas.js";
import { Factory3D } from "./factory3d.js";
import { invalidateInspectorCaches, isInspectorEditingCode, renderInspector } from "./inspector.js";
import {
  renderAgentsView,
  renderDeploymentsView,
  renderGovernanceView,
  renderLineageView,
  renderObservabilityView,
  renderOrchestratorView,
  renderSqlView,
  resetPanelCaches,
} from "./panels.js";
import { esc, fmtAgo, fmtNum, state, toast } from "./state.js";

let canvas2D = null;
let foundry3D = null;
let pendingUploadNodeId = null;

const NEW_NODE_TEMPLATES = {
  ingestion: {
    name: "src_dataset",
    node_type: "ingestion",
    subtype: "file",
    layer: "bronze",
    owner: "data-eng",
    description: "Real file, SQLite, REST API, or Webhook data extractor.",
    config: { file_path: "", load_mode: "replace" },
    code: "",
  },
  sql: {
    name: "sql_smelter",
    node_type: "sql",
    subtype: "smelter",
    layer: "silver",
    owner: "analytics-eng",
    description: "SQL transformation smelter.",
    config: { materialization: "table" },
    code: "-- Reference any upstream machine with {{ ref('node_name') }}\nSELECT *\nFROM {{ ref('src_dataset') }}\nLIMIT 200",
  },
  python: {
    name: "py_refinery",
    node_type: "python",
    subtype: "refinery",
    layer: "silver",
    owner: "ml-eng",
    description: "Isolated Python transform refinery.",
    config: { load_mode: "replace" },
    code: `def transform(ctx):\n    tbl = ctx.input()\n    ctx.log(f"Loaded {len(tbl)} upstream rows")\n    ctx.metric("processed_rows", len(tbl))\n    return [{**r, "refined_by": "pipe_gremlin_py"} for r in tbl]\n`,
  },
  quality: {
    name: "qg_scanner",
    node_type: "quality",
    subtype: "contract",
    layer: "ops",
    owner: "data-reliability",
    description: "Blocking data quality gate with quarantine table.",
    config: {
      checks: [{ name: "non_empty", type: "row_count", min: 1, severity: "block" }],
    },
    code: "",
  },
  sink: {
    name: "sink_export",
    node_type: "sink",
    subtype: "csv",
    layer: "gold",
    owner: "bi-delivery",
    description: "Exports materialized data to CSV/JSON/NDJSON/SQLite/Webhook.",
    config: { format: "csv" },
    code: "",
  },
};

function smartSqlTemplate() {
  const src = state.nodes.find((n) => n.node_type === "ingestion" || n.node_type === "sql");
  const refName = src ? src.name : "src_dataset";
  return `-- Connected to ${refName}\nSELECT *\nFROM {{ ref('${refName}') }}\nLIMIT 200`;
}

function updateBuildBanner({ buildMode, wireMode } = {}) {
  const banner = document.getElementById("build-banner");
  const wireBtn = document.getElementById("btn-wire-mode");
  document.querySelectorAll("[data-add-type]").forEach((el) => {
    el.classList.toggle("placing", Boolean(buildMode && el.dataset.addType === buildMode));
  });
  if (wireBtn) wireBtn.classList.toggle("active", !!wireMode);

  if (!banner) return;
  if (buildMode) {
    banner.textContent = `⬡ STAMP MODE: ${buildMode.toUpperCase()} — Click 3D floor to place (Shift+Click multi-place · Right-Click / Esc to exit)`;
    banner.classList.remove("hidden");
  } else if (wireMode) {
    banner.textContent = `⛓ CONVEYOR WIRE MODE — Click source machine, then click target machine (Shift+Click chain · Esc to exit)`;
    banner.classList.remove("hidden");
  } else {
    banner.classList.add("hidden");
  }
}

function readFileForUpload(file) {
  return new Promise((resolve, reject) => {
    const ext = "." + (file.name.split(".").pop() || "").toLowerCase();
    const isBinary = [".db", ".sqlite", ".sqlite3"].includes(ext);
    const reader = new FileReader();
    reader.onerror = () => reject(new Error(`Failed to read ${file.name}`));
    if (isBinary) {
      reader.onload = () => {
        const b64 = String(reader.result || "").split(",")[1] || "";
        resolve({ filename: file.name, content_base64: b64 });
      };
      reader.readAsDataURL(file);
    } else {
      reader.onload = () => resolve({ filename: file.name, content_text: String(reader.result || "") });
      reader.readAsText(file);
    }
  });
}

async function handleRealFileUploads(files, x = 220, y = 240, targetNodeId = null) {
  for (let i = 0; i < files.length; i++) {
    const f = files[i];
    try {
      const payload = await readFileForUpload(f);
      const res = await api(`/api/workspaces/${state.workspaceId}/files/upload`, {
        method: "POST",
        body: {
          ...payload,
          env: state.env,
          create_node: !targetNodeId,
          auto_run: !targetNodeId,
          x: x + i * 40,
          y: y + i * 140,
        },
      });
      await loadWorkspaceFiles();
      if (res.tick_imported) {
        toast(
          `Imported tick snapshot "${res.source_database}" (${res.source_dialect}): ${res.nodes_created} machines, ${res.edges_created} belts, ${res.governance_policies_imported} PII/gov rules!`,
          "success"
        );
        await loadGraph();
        await foundry3D?.syncGraph();
        fitActiveView();
        continue;
      }
      if (targetNodeId) {
        const node = state.nodes.find((n) => n.id === targetNodeId);
        const nextCfg = { ...(node?.config || {}), file_path: res.file.path };
        const patch = { config: nextCfg };
        if ([".db", ".sqlite", ".sqlite3"].includes(res.file.ext)) {
          nextCfg.db_path = res.file.path;
          patch.subtype = "sqlite";
        }
        await api(`/api/nodes/${targetNodeId}`, { method: "PATCH", body: patch });
        toast(`Bound '${res.file.name}' to ${node?.name || "extractor"}`, "success");
        await loadGraph();
      } else if (res.node) {
        toast(`Ingested '${res.file.name}' -> ${res.node.name} (${fmtNum(res.run?.total_rows || 0)} rows)!`, "success");
        await loadGraph();
        state.selectedNodeId = res.node.id;
        state.selectedEdgeId = null;
        state.inspectorTab = "preview";
        await renderInspector(callbacks);
        foundry3D?.syncGraph();
        foundry3D?.fitToView();
      }
    } catch (e) {
      toast(`Upload error (${f.name}): ${e.message}`, "error");
    }
  }
}

const callbacks = {
  async refreshGraph() {
    await loadGraph();
  },

  onModeChanged(modes) {
    updateBuildBanner(modes);
  },

  onWireStatus(msg) {
    const banner = document.getElementById("build-banner");
    if (banner) {
      banner.textContent = `⛓ ${msg}`;
      banner.classList.remove("hidden");
    }
  },

  async onSelectNode(nodeId) {
    state.selectedNodeId = nodeId;
    state.selectedEdgeId = null;
    invalidateInspectorCaches();
    foundry3D?.syncGraph();
    await renderInspector(callbacks);
  },

  async onSelectEdge(edgeId) {
    state.selectedNodeId = null;
    state.selectedEdgeId = edgeId;
    invalidateInspectorCaches();
    foundry3D?.syncGraph();
    await renderInspector(callbacks);
  },

  async onClearSelection() {
    state.selectedNodeId = null;
    state.selectedEdgeId = null;
    foundry3D?.syncGraph();
    await renderInspector(callbacks);
  },

  onSelectAgent(agentId) {
    switchView("agents");
    toast(`Focused agent ${agentId}`, "agent");
  },

  async onMoveNode(nodeId, x, y) {
    try {
      await api(`/api/nodes/${nodeId}`, { method: "PATCH", body: { x, y } });
    } catch (e) {
      toast(e.message, "error");
    }
  },

  async onConnectNodes(sourceId, targetId) {
    try {
      await api(`/api/workspaces/${state.workspaceId}/edges`, {
        method: "POST",
        body: { env: state.env, source_id: sourceId, target_id: targetId, label: "belt" },
      });
      toast("3D Conveyor Belt wired!", "success");
      await loadGraph();
    } catch (e) {
      toast(e.message, "error");
    }
  },

  async onDropNewNode(ntype, x, y, overrides = {}) {
    const tpl = NEW_NODE_TEMPLATES[ntype] || NEW_NODE_TEMPLATES.sql;
    const suffix = Math.floor(Math.random() * 900 + 100);
    const code = ntype === "sql" && !overrides.code ? smartSqlTemplate() : (overrides.code ?? tpl.code);
    try {
      const created = await api(`/api/workspaces/${state.workspaceId}/nodes`, {
        method: "POST",
        body: {
          ...tpl,
          ...overrides,
          config: { ...tpl.config, ...(overrides.config || {}) },
          code,
          env: state.env,
          name: overrides.name || `${tpl.name}_${suffix}`,
          x,
          y,
        },
      });
      toast(`Constructed 3D ${created.name} on foundry floor`, "success");
      await loadGraph();
      state.selectedNodeId = created.id;
      state.selectedEdgeId = null;
      state.inspectorTab = "code";
      foundry3D?.syncGraph();
      await renderInspector(callbacks);
    } catch (e) {
      toast(e.message, "error");
    }
  },

  async onDropRealFiles(files, x, y) {
    await handleRealFileUploads(files, x, y, null);
  },

  onUploadFileForNode(nodeId) {
    pendingUploadNodeId = nodeId;
    document.getElementById("real-file-input")?.click();
  },

  async onUpdateNode(nodeId, patch) {
    try {
      await api(`/api/nodes/${nodeId}`, { method: "PATCH", body: patch });
      await loadGraph();
      return true;
    } catch (e) {
      toast(e.message, "error");
      return false;
    }
  },

  async onDeleteNode(nodeId) {
    try {
      await api(`/api/nodes/${nodeId}`, { method: "DELETE" });
      state.selectedNodeId = null;
      toast("Machine decommissioned", "info");
      await loadGraph();
    } catch (e) {
      toast(e.message, "error");
    }
  },

  async onDeleteEdge(edgeId) {
    try {
      await api(`/api/edges/${edgeId}`, { method: "DELETE" });
      state.selectedEdgeId = null;
      toast("Conveyor belt dismantled", "info");
      await loadGraph();
    } catch (e) {
      toast(e.message, "error");
    }
  },

  async onRunFactory(scope = "all", targetNodeIds = null) {
    const btn = document.getElementById("btn-run-factory");
    if (btn) btn.disabled = true;
    try {
      const run = await api(`/api/workspaces/${state.workspaceId}/run`, {
        method: "POST",
        body: {
          env: state.env,
          scope,
          target_node_ids: targetNodeIds,
          async: false,
        },
      });
      const kind = run.status === "success" ? "success" : run.status === "partial" ? "warn" : "error";
      toast(`Run ${run.status.toUpperCase()}: ${run.summary}`, kind);
      invalidateInspectorCaches();
      await loadGraph();
      if (state.activeView !== "factory") await refreshActiveModuleView();
    } catch (e) {
      toast(e.message, "error");
    } finally {
      if (btn) btn.disabled = false;
    }
  },

  async onSwarmSweep() {
    toast("Dispatching PATCH-01, TURBO-02, AEGIS-03 across factory...", "agent");
    try {
      const res = await api(`/api/workspaces/${state.workspaceId}/agents/sweep`, {
        method: "POST",
        body: { env: state.env },
      });
      toast(`Swarm sweep complete: ${res.total_actions} action(s) proposed/executed.`, "agent");
      await loadGraph();
      if (state.activeView === "agents") await renderAgentsView(callbacks);
    } catch (e) {
      toast(e.message, "error");
    }
  },

  async onForgePrompt(prompt) {
    toast("FORGE-04 synthesizing & materializing pipeline...", "agent");
    try {
      const res = await api(`/api/workspaces/${state.workspaceId}/agents/forge`, {
        method: "POST",
        body: { env: state.env, prompt, auto_execute: true },
      });
      const createdNodes = res.nodes || [];
      toast(`FORGE-04 built ${createdNodes.map((n) => n.name).join(" → ")}!`, "success");
      await loadGraph();
      if (createdNodes[0]) {
        state.selectedNodeId = createdNodes[0].id;
        state.selectedEdgeId = null;
        await foundry3D?.syncGraph();
        await renderInspector(callbacks);
      }
      fitActiveView();
    } catch (e) {
      toast(e.message, "error");
    }
  },

  async onChaosDrill(scenario) {
    toast(`GREMLIN-05 injecting chaos drill (${scenario})...`, "warn");
    try {
      const res = await api(`/api/workspaces/${state.workspaceId}/agents/chaos`, {
        method: "POST",
        body: { env: state.env, scenario },
      });
      toast(`Chaos drill "${scenario}" ran -> ${res.run?.status}. Check Swarm for PATCH-01 remediation!`, "warn");
      await loadGraph();
    } catch (e) {
      toast(e.message, "error");
    }
  },

  async onExportBlueprint() {
    try {
      const snap = await api(`/api/workspaces/${state.workspaceId}/export?env=${state.env}`);
      const blob = new Blob([JSON.stringify(snap, null, 2)], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `pipe_gremlin_${state.workspaceId}_${state.env}.json`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      toast("Exported blueprint JSON", "success");
    } catch (e) {
      toast(e.message, "error");
    }
  },

  onImportBlueprintModal() {
    openModal(`
      <h3 class="panel-title">IMPORT PIPELINE BLUEPRINT JSON (${esc(state.env.toUpperCase())})</h3>
      <textarea id="imp-json" class="code-editor" style="min-height:220px" placeholder='Paste exported {"nodes":[...], "edges":[...]} JSON here...'></textarea>
      <div style="display:flex;justify-content:flex-end;gap:8px">
        <button class="btn btn-ghost" id="m-close">Cancel</button>
        <button class="btn btn-primary" id="m-do-import">Import into ${esc(state.env.toUpperCase())}</button>
      </div>
    `);
    document.getElementById("m-close")?.addEventListener("click", closeModal);
    document.getElementById("m-do-import")?.addEventListener("click", async () => {
      try {
        const parsed = JSON.parse(document.getElementById("imp-json").value);
        await api(`/api/workspaces/${state.workspaceId}/import`, {
          method: "POST",
          body: { env: state.env, nodes: parsed.nodes || [], edges: parsed.edges || [] },
        });
        closeModal();
        toast("Blueprint imported!", "success");
        await loadGraph();
        fitActiveView();
      } catch (e) {
        toast(`Import error: ${e.message}`, "error");
      }
    });
  },
};

// ---- GRAPH, FILES & VIEW MODE SYNC ----

function fitActiveView() {
  if (state.viewMode3D) foundry3D?.fitToView();
  else canvas2D?.fitToView();
}

function setRenderMode(is3D) {
  state.viewMode3D = !!is3D;
  if (!state.viewMode3D && foundry3D) {
    foundry3D.setBuildMode(null);
    foundry3D.setWireMode(false);
  }
  const wrap3d = document.getElementById("factory-3d-wrap");
  const c2d = document.getElementById("factory-canvas");
  wrap3d?.classList.toggle("hidden", !state.viewMode3D);
  c2d?.classList.toggle("hidden", state.viewMode3D);
  document.getElementById("btn-mode-3d")?.classList.toggle("active", state.viewMode3D);
  document.getElementById("btn-mode-2d")?.classList.toggle("active", !state.viewMode3D);
  if (state.viewMode3D) {
    foundry3D?.resize();
    foundry3D?.syncGraph();
  } else {
    canvas2D?._resize();
    canvas2D?.fitToView();
  }
}

function resetContextState({ keepSqlText = false } = {}) {
  state.selectedNodeId = null;
  state.selectedEdgeId = null;
  state.runningNodes.clear();
  state.activeEdgePulses.clear();
  invalidateInspectorCaches(true);
  resetPanelCaches({ keepSqlText });
  if (foundry3D) {
    foundry3D.setBuildMode(null);
    foundry3D.setWireMode(false);
  }
}

async function loadWorkspaceFiles() {
  if (!state.workspaceId) return;
  try {
    const res = await api(`/api/workspaces/${state.workspaceId}/files`);
    state.workspaceFiles = res.files || [];
  } catch {
    state.workspaceFiles = [];
  }
}

async function loadGraph({ preserveEditor = false } = {}) {
  if (!state.workspaceId) return;
  const [data] = await Promise.all([
    api(`/api/workspaces/${state.workspaceId}/graph?env=${state.env}`),
    loadWorkspaceFiles(),
  ]);
  state.nodes = data.nodes || [];
  state.edges = data.edges || [];
  state.agents = data.agents || [];
  state.recentRuns = data.recent_runs || [];
  state.openAlerts = data.open_alerts || 0;
  state.schedules = data.schedules || [];

  updateHud();
  await foundry3D?.syncGraph();
  if (!(preserveEditor && isInspectorEditingCode())) {
    await renderInspector(callbacks);
  }
}

function updateHud() {
  const nc = document.getElementById("hud-node-count");
  const ec = document.getElementById("hud-edge-count");
  const rc = document.getElementById("hud-row-count");
  const lr = document.getElementById("hud-last-run");
  const ac = document.getElementById("topbar-alert-count");

  const totalRows = state.nodes.reduce((s, n) => s + (n.last_row_count || 0), 0);
  if (nc) nc.textContent = String(state.nodes.length);
  if (ec) ec.textContent = String(state.edges.length);
  if (rc) rc.textContent = `${fmtNum(totalRows)} rows`;
  if (lr) {
    const r = state.recentRuns[0];
    lr.textContent = r ? `${r.status.toUpperCase()} · ${fmtAgo(r.finished_at || r.started_at)}` : "—";
  }
  if (ac) {
    ac.textContent = String(state.openAlerts);
    ac.className = `badge ${state.openAlerts > 0 ? "badge-failed" : "badge-muted"}`;
  }
}

async function autoLayoutNodes() {
  const indeg = new Map(state.nodes.map((n) => [n.id, 0]));
  const adj = new Map(state.nodes.map((n) => [n.id, []]));
  for (const e of state.edges) {
    if (adj.has(e.source_id) && indeg.has(e.target_id)) {
      adj.get(e.source_id).push(e.target_id);
      indeg.set(e.target_id, indeg.get(e.target_id) + 1);
    }
  }
  const layerOf = new Map();
  let q = state.nodes.filter((n) => indeg.get(n.id) === 0).map((n) => n.id);
  let depth = 0;
  while (q.length) {
    const next = [];
    for (const id of q) {
      layerOf.set(id, Math.max(layerOf.get(id) ?? 0, depth));
      for (const c of adj.get(id) || []) {
        indeg.set(c, indeg.get(c) - 1);
        if (indeg.get(c) === 0) next.push(c);
      }
    }
    q = next;
    depth++;
  }
  const cols = new Map();
  for (const n of state.nodes) {
    const d = layerOf.get(n.id) ?? 0;
    if (!cols.has(d)) cols.set(d, []);
    cols.get(d).push(n);
  }
  const updates = [];
  const planned = [];
  for (const [d, list] of cols.entries()) {
    list.sort((a, b) => a.y - b.y);
    list.forEach((n, idx) => {
      const nx = 120 + d * 280;
      const ny = 140 + idx * 175;
      planned.push([n, nx, ny]);
      updates.push(api(`/api/nodes/${n.id}`, { method: "PATCH", body: { x: nx, y: ny } }));
    });
  }
  try {
    await Promise.all(updates);
    for (const [n, nx, ny] of planned) {
      n.x = nx;
      n.y = ny;
    }
    await foundry3D?.syncGraph();
    fitActiveView();
    toast("Factory floor auto-aligned", "success");
  } catch (e) {
    toast(e.message, "error");
    await loadGraph();
  }
}

// ---- VIEW NAVIGATION ----

async function switchView(viewName) {
  state.activeView = viewName;
  document.querySelectorAll(".view").forEach((v) => v.classList.remove("active"));
  document.getElementById(`view-${viewName}`)?.classList.add("active");
  document.querySelectorAll(".nav-item").forEach((b) => {
    b.classList.toggle("active", b.dataset.view === viewName);
  });
  await refreshActiveModuleView();
}

async function refreshActiveModuleView() {
  try {
    if (state.activeView === "factory") {
      if (state.viewMode3D) foundry3D?.resize();
      else canvas2D?._resize();
      await renderInspector(callbacks);
    } else if (state.activeView === "orchestrator") {
      await renderOrchestratorView(callbacks);
    } else if (state.activeView === "sql") {
      await renderSqlView();
    } else if (state.activeView === "lineage") {
      await renderLineageView();
    } else if (state.activeView === "observability") {
      await renderObservabilityView(callbacks);
    } else if (state.activeView === "governance") {
      await renderGovernanceView(callbacks);
    } else if (state.activeView === "deployments") {
      await renderDeploymentsView(callbacks);
    } else if (state.activeView === "agents") {
      await renderAgentsView(callbacks);
    }
  } catch (e) {
    toast(`Failed to load ${state.activeView} view: ${e.message}`, "error");
  }
}

// ---- MODALS: NEW BLANK FACTORY & REFERENCE TEMPLATES ----

function openModal(html) {
  const bd = document.getElementById("modal-backdrop");
  const dlg = document.getElementById("modal-dialog");
  dlg.innerHTML = html;
  bd.classList.remove("hidden");
}

function closeModal() {
  document.getElementById("modal-backdrop")?.classList.add("hidden");
}

function openImportTickModal() {
  openModal(`
    <div style="display:flex;justify-content:space-between;align-items:center">
      <h3 class="panel-title">IMPORT tick DISCOVERY SNAPSHOT → 3D FACTORY</h3>
      <button class="btn btn-ghost btn-xs" id="tk-close">✕</button>
    </div>
    <div style="font-size:12px;color:var(--text-1)">
      Load any <code class="mono">snapshot.json</code> generated by <code class="mono">tick discover &lt;source&gt; -o ./out</code>.
      Pipe Gremlin automatically builds Bronze Extractor Drills, Silver SQL Smelters (with ERP semantic aliases &amp; dedup), Quality Scanners, Gold FK-joined Star Marts, Recursive BOMs, and Governance PII masking rules.
    </div>
    <div class="field-row">
      <div class="field">
        <label>Pick snapshot.json File</label>
        <input id="tk-file" type="file" accept=".json" class="input" />
      </div>
      <div class="field">
        <label>Max Source Tables</label>
        <input id="tk-max" type="number" min="1" max="30" value="12" class="input mono" />
      </div>
    </div>
    <label style="display:flex;align-items:center;gap:6px;font-size:12px;color:var(--text-0);cursor:pointer">
      <input id="tk-new-ws" type="checkbox" checked /> Create a dedicated workspace for this discovered database
    </label>
    <div class="field">
      <label>Or Paste snapshot.json Content</label>
      <textarea id="tk-json" class="code-editor" style="min-height:160px" placeholder='{"schema_version":"1.1","overview":{...},"tables":[...]}'></textarea>
    </div>
    <div style="display:flex;justify-content:flex-end;gap:8px">
      <button class="btn btn-ghost" id="tk-cancel">Cancel</button>
      <button class="btn btn-emerald" id="tk-submit">⬡ Scaffold &amp; Run 3D Factory</button>
    </div>
  `);
  document.getElementById("tk-close")?.addEventListener("click", closeModal);
  document.getElementById("tk-cancel")?.addEventListener("click", closeModal);
  document.getElementById("tk-file")?.addEventListener("change", async (e) => {
    const file = e.target.files?.[0];
    if (!file) return;
    document.getElementById("tk-json").value = await file.text();
  });
  document.getElementById("tk-submit")?.addEventListener("click", async () => {
    const raw = document.getElementById("tk-json").value.trim();
    if (!raw) return toast("Select or paste a tick snapshot.json first", "warn");
    try {
      const snapshot = JSON.parse(raw);
      const create_workspace = document.getElementById("tk-new-ws").checked;
      const max_tables = Number(document.getElementById("tk-max").value || 12);
      closeModal();
      toast("Scaffolding 3D factory from tick snapshot...", "info");
      const res = await api(`/api/workspaces/${state.workspaceId}/import-tick`, {
        method: "POST",
        body: { env: state.env, snapshot, create_workspace, max_tables, auto_run: true },
      });
      if (res.workspace?.id) {
        await loadWorkspaces(res.workspace.id);
      } else {
        await loadGraph();
      }
      fitActiveView();
      toast(
        `Built 3D factory from tick "${res.source_database}" (${res.nodes_created} machines, ${res.edges_created} belts, ${res.governance_policies_imported} PII/gov rules)!`,
        "success"
      );
    } catch (e) {
      toast(`tick import failed: ${e.message}`, "error");
    }
  });
}

function openNewBlankFactoryModal() {
  openModal(`
    <div style="display:flex;justify-content:space-between;align-items:center">
      <h3 class="panel-title">CREATE NEW 3D BUILDER FACTORY</h3>
      <button class="btn btn-ghost btn-xs" id="nb-close">✕</button>
    </div>
    <div style="font-size:12px;color:var(--text-1)">
      Start with a clean 3D industrial floor. Drop your own CSV/JSON/SQLite files, connect live REST APIs or Webhooks, stamp 3D SQL Smelters & Python Refineries, and wire conveyor belts.
    </div>
    <div class="field">
      <label>Factory Name</label>
      <input id="nb-name" class="input" placeholder="e.g. Stripe Billing Pipeline" value="My Data Foundry" />
    </div>
    <div class="field">
      <label>Description</label>
      <input id="nb-desc" class="input" placeholder="Production ETL & analytics pipeline" />
    </div>
    <div style="display:flex;justify-content:flex-end;gap:8px;margin-top:6px">
      <button class="btn btn-ghost" id="nb-cancel">Cancel</button>
      <button class="btn btn-primary" id="nb-create">⬡ Create Blank 3D Factory</button>
    </div>
  `);
  document.getElementById("nb-close")?.addEventListener("click", closeModal);
  document.getElementById("nb-cancel")?.addEventListener("click", closeModal);
  document.getElementById("nb-create")?.addEventListener("click", async () => {
    const name = document.getElementById("nb-name").value.trim() || "New Data Foundry";
    const description = document.getElementById("nb-desc").value.trim();
    try {
      const ws = await api("/api/workspaces", { method: "POST", body: { name, description } });
      closeModal();
      await loadWorkspaces(ws.id);
      toast(`Created blank 3D factory "${ws.name}" — drop a CSV/JSON/DB file or press 1–5 to build!`, "success");
    } catch (e) {
      toast(e.message, "error");
    }
  });
}

async function openBlueprintModal() {
  let res;
  try {
    res = await api("/api/blueprints");
  } catch (e) {
    toast(e.message, "error");
    return;
  }
  state.blueprints = res.blueprints || [];
  openModal(`
    <div style="display:flex;justify-content:space-between;align-items:center">
      <h3 class="panel-title">STARTER TEMPLATES & REFERENCE ARCHITECTURES</h3>
      <button class="btn btn-ghost btn-xs" id="bp-close">✕</button>
    </div>
    <div style="font-size:12px;color:var(--text-1)">
      Prefer building from scratch? Click <strong>+ New Factory</strong> in the top bar. Or load a starter architecture below as a reference:
    </div>
    <div style="display:flex;flex-direction:column;gap:8px">
      ${state.blueprints.map((b) => `
        <div class="card" style="padding:10px">
          <div style="display:flex;justify-content:space-between;align-items:center">
            <strong style="color:var(--cyan)">${esc(b.name)}</strong>
            <span class="mono" style="font-size:10px;color:var(--text-2)">${b.nodes_count} machines · ${b.edges_count} belts</span>
          </div>
          <div style="font-size:11px;color:var(--text-1)">${esc(b.description)}</div>
          <div style="display:flex;gap:8px;margin-top:4px">
            <button class="btn btn-primary btn-xs bp-load" data-id="${esc(b.id)}">Load into ${esc(state.env.toUpperCase())}</button>
            <button class="btn btn-cyan btn-xs bp-new-ws" data-id="${esc(b.id)}" data-name="${esc(b.name)}">Clone into New Workspace</button>
          </div>
        </div>
      `).join("")}
    </div>
  `);
  document.getElementById("bp-close")?.addEventListener("click", closeModal);
  document.querySelectorAll(".bp-load").forEach((b) => {
    b.addEventListener("click", async () => {
      closeModal();
      toast(`Loading template '${b.dataset.id}' & materializing...`, "info");
      try {
        await api(`/api/workspaces/${state.workspaceId}/blueprints/load`, {
          method: "POST",
          body: { env: state.env, blueprint_id: b.dataset.id, run: true },
        });
        toast("Template deployed & executed!", "success");
        await loadGraph();
        fitActiveView();
      } catch (e) { toast(e.message, "error"); }
    });
  });
  document.querySelectorAll(".bp-new-ws").forEach((b) => {
    b.addEventListener("click", async () => {
      closeModal();
      toast(`Creating workspace "${b.dataset.name}"...`, "info");
      try {
        const ws = await api("/api/workspaces", {
          method: "POST",
          body: { name: b.dataset.name, blueprint_id: b.dataset.id, run: true },
        });
        state.env = "dev";
        document.querySelectorAll(".env-btn").forEach((x) => x.classList.toggle("active", x.dataset.env === "dev"));
        await loadWorkspaces(ws.id);
        toast(`Switched to "${ws.name}"`, "success");
      } catch (e) { toast(e.message, "error"); }
    });
  });
}

// ---- COMMAND PALETTE (Ctrl+K) ----

function openCmdPalette() {
  const bd = document.getElementById("cmd-backdrop");
  const inp = document.getElementById("cmd-input");
  bd.classList.remove("hidden");
  inp.value = "";
  renderCmdResults("");
  setTimeout(() => inp.focus(), 20);
}

function closeCmdPalette() {
  document.getElementById("cmd-backdrop")?.classList.add("hidden");
}

function renderCmdResults(query) {
  const q = query.trim().toLowerCase();
  const items = [
    { label: "+ Create New Blank 3D Factory", badge: "BUILD", run: () => openNewBlankFactoryModal() },
    { label: "◫ Import tick Discovery snapshot.json → 3D Factory", badge: "TICK", run: () => openImportTickModal() },
    { label: "⤒ Upload Real CSV / JSON / SQLite File", badge: "INGEST", run: () => { pendingUploadNodeId = null; document.getElementById("real-file-input")?.click(); } },
    { label: "⛓ Toggle 3D Conveyor Wire Mode (C)", badge: "BUILD", run: () => foundry3D?.setWireMode(!foundry3D.wireMode) },
    { label: "▶ Execute Full Factory DAG", badge: "ACTION", run: () => callbacks.onRunFactory("all") },
    { label: "◈ Dispatch AI Swarm Sweep (PATCH-01, TURBO-02, AEGIS-03)", badge: "SWARM", run: () => callbacks.onSwarmSweep() },
    { label: "🧊 Switch to 3D Foundry View", badge: "VIEW", run: () => setRenderMode(true) },
    { label: "▦ Switch to 2D Schematic Map", badge: "VIEW", run: () => setRenderMode(false) },
    { label: "⏱ View: Orchestrator & Gantt Runs", badge: "VIEW", run: () => switchView("orchestrator") },
    { label: "⌘ View: SQL Analytical Workbench", badge: "VIEW", run: () => switchView("sql") },
    { label: "⑂ View: Column-Level Lineage & Blast Radius", badge: "VIEW", run: () => switchView("lineage") },
    { label: "∿ View: Observability & Telemetry", badge: "VIEW", run: () => switchView("observability") },
    { label: "❖ View: Governance, PII & Audit", badge: "VIEW", run: () => switchView("governance") },
    { label: "⇪ View: Deployments & Environments", badge: "VIEW", run: () => switchView("deployments") },
    { label: "◈ View: AI Agent Swarm Console", badge: "VIEW", run: () => switchView("agents") },
    ...state.nodes.map((n) => ({
      label: `Machine: ${n.name} (${n.node_type} · ${n.layer})`,
      badge: "NODE",
      run: async () => {
        await switchView("factory");
        await callbacks.onSelectNode(n.id);
      },
    })),
  ];

  const filtered = q ? items.filter((it) => it.label.toLowerCase().includes(q)) : items.slice(0, 14);
  if (q.length > 8) {
    filtered.unshift({
      label: `◈ Ask FORGE-04 to build: "${query}"`,
      badge: "FORGE",
      run: () => callbacks.onForgePrompt(query),
    });
  }

  const host = document.getElementById("cmd-results");
  host.innerHTML = filtered.map((it, idx) => `
    <div class="cmd-row" data-idx="${idx}">
      <span>${esc(it.label)}</span>
      <span class="badge badge-muted">${esc(it.badge)}</span>
    </div>
  `).join("");
  host.querySelectorAll(".cmd-row").forEach((r) => {
    r.addEventListener("click", () => {
      closeCmdPalette();
      filtered[Number(r.dataset.idx)].run();
    });
  });
}

// ---- WORKSPACES & LIVE SSE ----

async function loadWorkspaces(selectId = null) {
  const res = await api("/api/workspaces");
  state.workspaces = res.workspaces || [];
  const sel = document.getElementById("workspace-select");
  sel.innerHTML = state.workspaces.map((w) => `<option value="${esc(w.id)}">${esc(w.name)}</option>`).join("");
  state.workspaceId = selectId || state.workspaceId || state.workspaces[0]?.id;
  sel.value = state.workspaceId;
  resetContextState();
  await loadGraph();
  fitActiveView();
  if (state.activeView !== "factory") await refreshActiveModuleView();
}

function handleSSE(ev) {
  const d = ev.data || {};
  if (d.workspace_id && d.workspace_id !== state.workspaceId) return;
  if (d.env && d.env !== state.env) return;

  if (ev.type === "node_started") {
    state.runningNodes.add(d.node_id);
    const n = state.nodes.find((x) => x.id === d.node_id);
    if (n) n.status = "running";
    foundry3D?.syncGraph();
  } else if (ev.type === "node_completed" || ev.type === "node_failed") {
    state.runningNodes.delete(d.node_id);
    const n = state.nodes.find((x) => x.id === d.node_id);
    if (n) {
      n.status = d.status || "failed";
      if (d.rows_out !== undefined) n.last_row_count = d.rows_out;
      if (d.duration_ms !== undefined) n.last_duration_ms = d.duration_ms;
    }
    foundry3D?.syncGraph();
  } else if (ev.type === "edge_flow") {
    state.activeEdgePulses.set(d.edge_id, Date.now());
    const e = state.edges.find((x) => x.id === d.edge_id);
    if (e) {
      e.last_rows = d.rows;
      e.last_latency_ms = d.latency_ms;
      e.status = "flowing";
    }
  } else if (ev.type === "agent_event" && d.agent) {
    const idx = state.agents.findIndex((a) => a.agent_id === d.agent.agent_id);
    if (idx >= 0) state.agents[idx] = d.agent;
    else state.agents.push(d.agent);
    foundry3D?.syncGraph();
  } else if (ev.type === "run_completed" || ev.type === "graph_updated") {
    invalidateInspectorCaches();
    loadGraph({ preserveEditor: true });
  }
}

// ---- BOOTSTRAP ----

async function boot() {
  // Initialize both 3D Three.js Foundry (default) and 2D Schematic fallback
  if (window.THREE) {
    foundry3D = new Factory3D(
      document.getElementById("factory-3d-wrap"),
      document.getElementById("label-3d-layer"),
      callbacks
    );
  }
  canvas2D = new FactoryCanvas(document.getElementById("factory-canvas"), callbacks);
  setRenderMode(Boolean(foundry3D));

  // Navigation rail
  document.querySelectorAll(".nav-item").forEach((b) => {
    b.addEventListener("click", () => switchView(b.dataset.view));
  });
  document.getElementById("brand-home")?.addEventListener("click", () => switchView("factory"));
  document.getElementById("btn-alerts-jump")?.addEventListener("click", () => switchView("observability"));

  // Topbar controls
  document.getElementById("workspace-select")?.addEventListener("change", async (e) => {
    state.workspaceId = e.target.value;
    resetContextState();
    await loadGraph();
    fitActiveView();
    if (state.activeView !== "factory") await refreshActiveModuleView();
  });

  document.querySelectorAll(".env-btn").forEach((b) => {
    b.addEventListener("click", async () => {
      state.env = b.dataset.env;
      document.querySelectorAll(".env-btn").forEach((x) => x.classList.toggle("active", x === b));
      resetContextState();
      await loadGraph();
      fitActiveView();
      if (state.activeView !== "factory") await refreshActiveModuleView();
      toast(`Switched environment to ${state.env.toUpperCase()}`, "info");
    });
  });

  document.getElementById("role-select")?.addEventListener("change", async (e) => {
    state.role = e.target.value;
    setAuthContext(state.role);
    invalidateInspectorCaches();
    resetPanelCaches({ keepSqlText: true });
    toast(`Active RBAC role: ${state.role.toUpperCase()}`, "info");
    await refreshActiveModuleView();
  });

  document.getElementById("btn-new-blank")?.addEventListener("click", openNewBlankFactoryModal);
  document.getElementById("btn-run-factory")?.addEventListener("click", () => callbacks.onRunFactory("all"));
  document.getElementById("btn-swarm-sweep")?.addEventListener("click", () => callbacks.onSwarmSweep());
  document.getElementById("btn-blueprint-modal")?.addEventListener("click", openBlueprintModal);
  document.getElementById("btn-cmd-palette")?.addEventListener("click", openCmdPalette);

  // Real Data Ingestion Builder buttons
  const fileInp = document.getElementById("real-file-input");
  document.getElementById("btn-upload-file")?.addEventListener("click", () => {
    pendingUploadNodeId = null;
    fileInp?.click();
  });
  document.getElementById("btn-import-tick")?.addEventListener("click", openImportTickModal);
  fileInp?.addEventListener("change", async (e) => {
    const files = Array.from(e.target.files || []);
    e.target.value = "";
    if (!files.length) return;
    await handleRealFileUploads(files, 160, 200 + state.nodes.length * 40, pendingUploadNodeId);
    pendingUploadNodeId = null;
  });

  document.getElementById("btn-add-sqlite")?.addEventListener("click", () => {
    callbacks.onDropNewNode("ingestion", 160, 180 + state.nodes.length * 40, {
      name: `sqlite_src_${Math.floor(Math.random() * 900 + 100)}`,
      subtype: "sqlite",
      description: "External local SQLite database connector.",
      config: { db_path: "", source_table: "", load_mode: "replace" },
    });
  });
  document.getElementById("btn-add-http")?.addEventListener("click", () => {
    callbacks.onDropNewNode("ingestion", 160, 180 + state.nodes.length * 40, {
      name: `api_src_${Math.floor(Math.random() * 900 + 100)}`,
      subtype: "http",
      description: "Live HTTP / REST JSON or CSV API extractor.",
      config: { url: "", method: "GET", json_path: "", load_mode: "replace" },
    });
  });
  document.getElementById("btn-add-webhook")?.addEventListener("click", () => {
    callbacks.onDropNewNode("ingestion", 160, 180 + state.nodes.length * 40, {
      name: `hook_src_${Math.floor(Math.random() * 900 + 100)}`,
      subtype: "webhook",
      description: "Live HTTP POST webhook event receiver.",
      config: { load_mode: "append" },
    });
  });
  document.getElementById("btn-add-inline-csv")?.addEventListener("click", () => {
    callbacks.onDropNewNode("ingestion", 160, 180 + state.nodes.length * 40, {
      name: `csv_src_${Math.floor(Math.random() * 900 + 100)}`,
      subtype: "csv",
      description: "Custom inline CSV dataset.",
      code: "id,category,amount,region\n1,hardware,420.50,NA-EAST\n2,software,1290.00,EU-CENTRAL\n3,services,650.00,APAC-SG\n",
      config: { load_mode: "replace" },
    });
  });

  // Machine Foundry Palette: click enters 3D Factorio Ghost Blueprint Stamp Mode (or adds in 2D)
  document.querySelectorAll("[data-add-type]").forEach((card) => {
    card.addEventListener("dragstart", (e) => {
      e.dataTransfer.setData("text/pg-node-type", card.dataset.addType);
    });
    card.addEventListener("click", () => {
      const ntype = card.dataset.addType;
      if (state.viewMode3D && foundry3D) {
        const next = foundry3D.buildMode === ntype ? null : ntype;
        foundry3D.setBuildMode(next);
      } else {
        const center = canvas2D.screenToWorld(canvas2D.viewW / 2, canvas2D.viewH / 2);
        callbacks.onDropNewNode(ntype, Math.round(center.x / 14) * 14, Math.round(center.y / 14) * 14);
      }
    });
  });

  // Construction & Floor controls
  document.getElementById("btn-wire-mode")?.addEventListener("click", () => {
    if (!state.viewMode3D) return toast("In 2D Map mode, drag directly from output port ● to input port ○ to wire conduits.", "info");
    if (foundry3D) foundry3D.setWireMode(!foundry3D.wireMode);
  });
  document.getElementById("btn-mode-3d")?.addEventListener("click", () => setRenderMode(true));
  document.getElementById("btn-mode-2d")?.addEventListener("click", () => setRenderMode(false));
  document.getElementById("btn-fit-view")?.addEventListener("click", fitActiveView);
  document.getElementById("btn-auto-layout")?.addEventListener("click", autoLayoutNodes);
  document.getElementById("btn-zoom-in")?.addEventListener("click", () => {
    if (state.viewMode3D) foundry3D?.zoomBy(1.2);
    else canvas2D?.zoomBy(1.18);
  });
  document.getElementById("btn-zoom-out")?.addEventListener("click", () => {
    if (state.viewMode3D) foundry3D?.zoomBy(0.82);
    else canvas2D?.zoomBy(0.84);
  });
  document.querySelectorAll(".cam-preset").forEach((b) => {
    b.addEventListener("click", () => {
      document.querySelectorAll(".cam-preset").forEach((x) => x.classList.toggle("active", x === b));
      foundry3D?.setCameraPreset(b.dataset.cam);
    });
  });
  document.getElementById("btn-toggle-packets")?.addEventListener("click", (e) => {
    state.showPackets = !state.showPackets;
    e.currentTarget.classList.toggle("active", state.showPackets);
  });
  document.getElementById("btn-toggle-drones")?.addEventListener("click", (e) => {
    state.showDrones = !state.showDrones;
    e.currentTarget.classList.toggle("active", state.showDrones);
  });
  document.getElementById("btn-chaos-drift")?.addEventListener("click", () => callbacks.onChaosDrill("schema_drift"));
  document.getElementById("btn-chaos-dirty")?.addEventListener("click", () => callbacks.onChaosDrill("dirty_burst"));

  // Modals & Command Palette
  document.getElementById("modal-backdrop")?.addEventListener("click", (e) => {
    if (e.target.id === "modal-backdrop") closeModal();
  });
  document.getElementById("cmd-backdrop")?.addEventListener("click", (e) => {
    if (e.target.id === "cmd-backdrop") closeCmdPalette();
  });
  document.getElementById("cmd-input")?.addEventListener("input", (e) => renderCmdResults(e.target.value));

  // Global keyboard shortcuts (including Factorio 1–5 stamp & W wire hotkeys!)
  const STAMP_KEYS = { "1": "ingestion", "2": "sql", "3": "python", "4": "quality", "5": "sink" };
  window.addEventListener("keydown", (e) => {
    const typing = ["TEXTAREA", "INPUT", "SELECT"].includes(document.activeElement?.tagName);
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      openCmdPalette();
    } else if (e.key === "Escape") {
      closeModal();
      closeCmdPalette();
    } else if ((e.ctrlKey || e.metaKey) && e.key === "Enter" && !typing) {
      e.preventDefault();
      callbacks.onRunFactory("all");
    } else if (!typing && !e.ctrlKey && !e.metaKey && !e.altKey && state.activeView === "factory" && state.viewMode3D && foundry3D) {
      if (STAMP_KEYS[e.key]) {
        const nt = STAMP_KEYS[e.key];
        foundry3D.setBuildMode(foundry3D.buildMode === nt ? null : nt);
      } else if (e.key.toLowerCase() === "c") {
        foundry3D.setWireMode(!foundry3D.wireMode);
      }
    }
  });

  // Connect live SSE stream
  connectSSE(handleSSE, (connected) => {
    const pill = document.getElementById("sse-indicator");
    const lbl = document.getElementById("sse-label");
    if (pill) pill.classList.toggle("disconnected", !connected);
    if (lbl) lbl.textContent = connected ? "LIVE" : "RECONNECT";
  });

  await loadWorkspaces();
}

boot().catch((err) => {
  console.error("Boot failed:", err);
  toast(`Startup error: ${err.message}`, "error");
});
