// 60fps HTML5 Canvas2D Living Factorio-Inspired Industrial Data Floor

import { state } from "./state.js";

const NODE_W = 208;
const NODE_H = 88;
const PORT_R = 6;
const GRID_STEP = 28;

const TYPE_STYLE = {
  ingestion: { accent: "#f59e0b", glyph: "⬇", label: "SOURCE" },
  mart:      { accent: "#68ddba", glyph: "▦", label: "MART" },
  sql:       { accent: "#22d3ee", glyph: "⚙", label: "TRANSFORM" },
  python:    { accent: "#a78bfa", glyph: "λ", label: "PYTHON" },
  quality:   { accent: "#10b981", glyph: "✓", label: "QUALITY GATE" },
  sink:      { accent: "#fb923c", glyph: "⇪", label: "EXPORT" },
  agent:     { accent: "#c084fc", glyph: "◈", label: "AI NODE" },
};

const STATUS_COLOR = {
  success: "#10b981",
  running: "#f59e0b",
  failed:  "#ef4444",
  blocked: "#ef4444",
  warn:    "#f59e0b",
  idle:    "#64748b",
};

export class FactoryCanvas {
  constructor(canvasEl, callbacks) {
    this.canvas = canvasEl;
    this.ctx = canvasEl.getContext("2d");
    this.cb = callbacks;

    this.cam = { x: 40, y: 40, zoom: 0.92 };
    this.hoverNodeId = null;
    this.hoverEdgeId = null;
    this.hoverPort = null; // { nodeId, side: 'in' | 'out' }
    this.draggingNode = null; // { nodeId, offsetX, offsetY, moved }
    this.panning = null; // { startX, startY, camX, camY }
    this.wiring = null; // { sourceId, x, y }
    this.droneAnim = new Map(); // agentId -> { x, y, angle }

    this._raf = null;
    this._t = 0;

    this._bindEvents();
    this._resize();
    this._startLoop();
  }

  destroy() {
    if (this._raf) cancelAnimationFrame(this._raf);
  }

  _resize() {
    const wrap = this.canvas.parentElement;
    if (!wrap) return;
    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(300, wrap.clientWidth);
    const h = Math.max(300, wrap.clientHeight);
    this.canvas.width = Math.round(w * dpr);
    this.canvas.height = Math.round(h * dpr);
    this.ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    this.viewW = w;
    this.viewH = h;
  }

  screenToWorld(sx, sy) {
    return {
      x: (sx - this.cam.x) / this.cam.zoom,
      y: (sy - this.cam.y) / this.cam.zoom,
    };
  }

  worldToScreen(wx, wy) {
    return {
      x: wx * this.cam.zoom + this.cam.x,
      y: wy * this.cam.zoom + this.cam.y,
    };
  }

  zoomBy(factor, cx = this.viewW / 2, cy = this.viewH / 2) {
    const before = this.screenToWorld(cx, cy);
    this.cam.zoom = Math.max(0.32, Math.min(2.1, this.cam.zoom * factor));
    this.cam.x = cx - before.x * this.cam.zoom;
    this.cam.y = cy - before.y * this.cam.zoom;
    this._updateZoomHud();
  }

  fitToView() {
    this._resize();
    const nodes = state.nodes;
    if (!nodes.length) {
      this.cam = { x: 40, y: 40, zoom: 1 };
      this._updateZoomHud();
      return;
    }
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (const n of nodes) {
      minX = Math.min(minX, n.x);
      minY = Math.min(minY, n.y);
      maxX = Math.max(maxX, n.x + NODE_W);
      maxY = Math.max(maxY, n.y + NODE_H);
    }
    const pad = 70;
    const bw = Math.max(300, maxX - minX + pad * 2);
    const bh = Math.max(200, maxY - minY + pad * 2);
    const z = Math.max(0.42, Math.min(1.15, Math.min(this.viewW / bw, this.viewH / bh)));
    this.cam.zoom = z;
    this.cam.x = (this.viewW - (maxX - minX) * z) / 2 - minX * z;
    this.cam.y = (this.viewH - (maxY - minY) * z) / 2 - minY * z;
    this._updateZoomHud();
  }

  _updateZoomHud() {
    const el = document.getElementById("hud-zoom-pct");
    if (el) el.textContent = `${Math.round(this.cam.zoom * 100)}%`;
  }

  _bindEvents() {
    window.addEventListener("resize", () => this._resize());

    this.canvas.addEventListener("mousedown", (e) => {
      if (e.button !== 0) return;
      const rect = this.canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      const w = this.screenToWorld(sx, sy);

      // 1. Check output port for wiring
      const port = this._hitPort(w.x, w.y);
      if (port && port.side === "out") {
        this.wiring = { sourceId: port.nodeId, x: w.x, y: w.y };
        return;
      }

      // 2. Check drone click
      if (state.showDrones) {
        const drone = this._hitDrone(w.x, w.y);
        if (drone) {
          this.cb.onSelectAgent?.(drone.agent_id);
          return;
        }
      }

      // 3. Check node click/drag
      const node = this._hitNode(w.x, w.y);
      if (node) {
        this.draggingNode = {
          nodeId: node.id,
          offsetX: w.x - node.x,
          offsetY: w.y - node.y,
          moved: false,
        };
        this.cb.onSelectNode?.(node.id);
        return;
      }

      // 4. Check edge click (Wire Tap!)
      const edge = this._hitEdge(w.x, w.y);
      if (edge) {
        this.cb.onSelectEdge?.(edge.id);
        return;
      }

      // 5. Background pan + clear selection if plain click
      this.panning = { startX: sx, startY: sy, camX: this.cam.x, camY: this.cam.y, moved: false };
    });

    window.addEventListener("mousemove", (e) => {
      if (state.activeView !== "factory" || state.viewMode3D) return;
      const rect = this.canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      const w = this.screenToWorld(sx, sy);

      if (this.wiring) {
        this.wiring.x = w.x;
        this.wiring.y = w.y;
        this.hoverPort = this._hitPort(w.x, w.y);
        return;
      }

      if (this.draggingNode) {
        const node = state.nodes.find((n) => n.id === this.draggingNode.nodeId);
        if (node) {
          const nx = Math.round((w.x - this.draggingNode.offsetX) / 14) * 14;
          const ny = Math.round((w.y - this.draggingNode.offsetY) / 14) * 14;
          if (nx !== node.x || ny !== node.y) {
            node.x = nx;
            node.y = ny;
            this.draggingNode.moved = true;
          }
        }
        return;
      }

      if (this.panning) {
        const dx = sx - this.panning.startX;
        const dy = sy - this.panning.startY;
        if (Math.hypot(dx, dy) > 3) this.panning.moved = true;
        this.cam.x = this.panning.camX + dx;
        this.cam.y = this.panning.camY + dy;
        return;
      }

      if (sx >= 0 && sy >= 0 && sx <= this.viewW && sy <= this.viewH) {
        this.hoverPort = this._hitPort(w.x, w.y);
        const hn = this._hitNode(w.x, w.y);
        this.hoverNodeId = hn ? hn.id : null;
        const he = !hn ? this._hitEdge(w.x, w.y) : null;
        this.hoverEdgeId = he ? he.id : null;
        this.canvas.style.cursor = this.hoverPort
          ? "crosshair"
          : hn || he
          ? "pointer"
          : "grab";
      }
    });

    window.addEventListener("mouseup", () => {
      if (state.activeView !== "factory" || state.viewMode3D) return;
      if (this.wiring) {
        const targetPort = this._hitPort(this.wiring.x, this.wiring.y);
        const targetNode = targetPort ? { id: targetPort.nodeId } : this._hitNode(this.wiring.x, this.wiring.y);
        if (targetNode && targetNode.id !== this.wiring.sourceId) {
          this.cb.onConnectNodes?.(this.wiring.sourceId, targetNode.id);
        }
        this.wiring = null;
      }
      if (this.draggingNode) {
        const d = this.draggingNode;
        this.draggingNode = null;
        if (d.moved) {
          const node = state.nodes.find((n) => n.id === d.nodeId);
          if (node) this.cb.onMoveNode?.(node.id, node.x, node.y);
        }
      }
      if (this.panning) {
        const moved = this.panning.moved;
        this.panning = null;
        if (!moved) {
          this.cb.onClearSelection?.();
        }
      }
    });

    this.canvas.addEventListener("wheel", (e) => {
      e.preventDefault();
      const rect = this.canvas.getBoundingClientRect();
      const factor = e.deltaY < 0 ? 1.1 : 0.91;
      this.zoomBy(factor, e.clientX - rect.left, e.clientY - rect.top);
    }, { passive: false });

    // Support drag-and-drop from Machine Foundry Palette
    this.canvas.addEventListener("dragover", (e) => {
      e.preventDefault();
      this.canvas.parentElement?.classList.add("file-drop-hot");
    });
    this.canvas.addEventListener("dragleave", () => {
      this.canvas.parentElement?.classList.remove("file-drop-hot");
    });
    this.canvas.addEventListener("drop", (e) => {
      e.preventDefault();
      this.canvas.parentElement?.classList.remove("file-drop-hot");
      const rect = this.canvas.getBoundingClientRect();
      const w = this.screenToWorld(e.clientX - rect.left, e.clientY - rect.top);
      const gx = Math.round((w.x - NODE_W / 2) / 14) * 14;
      const gy = Math.round((w.y - NODE_H / 2) / 14) * 14;
      if (e.dataTransfer?.files?.length) {
        this.cb.onDropRealFiles?.(Array.from(e.dataTransfer.files), gx, gy);
        return;
      }
      const ntype = e.dataTransfer?.getData("text/pg-node-type");
      if (!ntype) return;
      this.cb.onDropNewNode?.(ntype, gx, gy);
    });
  }

  _hitNode(wx, wy) {
    for (let i = state.nodes.length - 1; i >= 0; i--) {
      const n = state.nodes[i];
      if (wx >= n.x && wx <= n.x + NODE_W && wy >= n.y && wy <= n.y + NODE_H) {
        return n;
      }
    }
    return null;
  }

  _hitPort(wx, wy) {
    for (const n of state.nodes) {
      const outX = n.x + NODE_W;
      const outY = n.y + NODE_H / 2;
      if (Math.hypot(wx - outX, wy - outY) <= PORT_R + 7) {
        return { nodeId: n.id, side: "out" };
      }
      const inX = n.x;
      const inY = n.y + NODE_H / 2;
      if (Math.hypot(wx - inX, wy - inY) <= PORT_R + 7) {
        return { nodeId: n.id, side: "in" };
      }
    }
    return null;
  }

  _hitDrone(wx, wy) {
    for (const ag of state.agents) {
      const pos = this.droneAnim.get(ag.agent_id) || { x: ag.x, y: ag.y };
      if (Math.hypot(wx - pos.x, wy - pos.y) <= 22) {
        return ag;
      }
    }
    return null;
  }

  _edgeBezier(e) {
    const src = state.nodes.find((n) => n.id === e.source_id);
    const tgt = state.nodes.find((n) => n.id === e.target_id);
    if (!src || !tgt) return null;
    const x1 = src.x + NODE_W;
    const y1 = src.y + NODE_H / 2;
    const x2 = tgt.x;
    const y2 = tgt.y + NODE_H / 2;
    const span = Math.max(60, Math.abs(x2 - x1) * 0.45);
    return { x1, y1, cx1: x1 + span, cy1: y1, cx2: x2 - span, cy2: y2, x2, y2, src, tgt };
  }

  _bezierPoint(b, t) {
    const mt = 1 - t;
    const x = mt * mt * mt * b.x1 + 3 * mt * mt * t * b.cx1 + 3 * mt * t * t * b.cx2 + t * t * t * b.x2;
    const y = mt * mt * mt * b.y1 + 3 * mt * mt * t * b.cy1 + 3 * mt * t * t * b.cy2 + t * t * t * b.y2;
    return { x, y };
  }

  _hitEdge(wx, wy) {
    for (const e of state.edges) {
      const b = this._edgeBezier(e);
      if (!b) continue;
      for (let i = 1; i <= 18; i++) {
        const pt = this._bezierPoint(b, i / 19);
        if (Math.hypot(wx - pt.x, wy - pt.y) < 10) return e;
      }
    }
    return null;
  }

  _startLoop() {
    const step = (ts) => {
      this._t = ts * 0.001;
      if (state.activeView === "factory" && !state.viewMode3D) {
        this._render();
      }
      this._raf = requestAnimationFrame(step);
    };
    this._raf = requestAnimationFrame(step);
  }

  _render() {
    const ctx = this.ctx;
    const W = this.viewW || 800;
    const H = this.viewH || 600;

    // Background fill
    ctx.fillStyle = "#080b10";
    ctx.fillRect(0, 0, W, H);

    ctx.save();
    ctx.translate(this.cam.x, this.cam.y);
    ctx.scale(this.cam.zoom, this.cam.zoom);

    this._drawBlueprintGrid(ctx, W, H);
    this._drawEdges(ctx);
    if (this.wiring) this._drawLiveWire(ctx);
    this._drawNodes(ctx);
    if (state.showDrones) this._drawDrones(ctx);

    ctx.restore();

    this._drawMinimap(ctx, W, H);
  }

  _drawBlueprintGrid(ctx, W, H) {
    const topLeft = this.screenToWorld(0, 0);
    const botRight = this.screenToWorld(W, H);
    const startX = Math.floor(topLeft.x / GRID_STEP) * GRID_STEP;
    const startY = Math.floor(topLeft.y / GRID_STEP) * GRID_STEP;

    ctx.lineWidth = 1 / this.cam.zoom;
    for (let x = startX; x <= botRight.x; x += GRID_STEP) {
      const major = Math.round(x / GRID_STEP) % 5 === 0;
      ctx.strokeStyle = major ? "rgba(42, 58, 82, 0.42)" : "rgba(25, 35, 50, 0.32)";
      ctx.beginPath();
      ctx.moveTo(x, topLeft.y);
      ctx.lineTo(x, botRight.y);
      ctx.stroke();
    }
    for (let y = startY; y <= botRight.y; y += GRID_STEP) {
      const major = Math.round(y / GRID_STEP) % 5 === 0;
      ctx.strokeStyle = major ? "rgba(42, 58, 82, 0.42)" : "rgba(25, 35, 50, 0.32)";
      ctx.beginPath();
      ctx.moveTo(topLeft.x, y);
      ctx.lineTo(botRight.x, y);
      ctx.stroke();
    }

    // Subtle foundry sector zone markers
    const zones = [
      { x: 60, w: 270, label: "SECTOR 01 // BRONZE EXTRACTORS", color: "rgba(245, 158, 11, 0.06)" },
      { x: 350, w: 810, label: "SECTOR 02 // SILVER SMELTERS, REFINERIES & GATES", color: "rgba(34, 211, 238, 0.045)" },
      { x: 1180, w: 780, label: "SECTOR 03 // GOLD MARTS & EXPORT SILOS", color: "rgba(16, 185, 129, 0.05)" },
    ];
    ctx.font = "700 10px 'JetBrains Mono', monospace";
    for (const z of zones) {
      ctx.fillStyle = z.color;
      ctx.fillRect(z.x, 58, z.w, 570);
      ctx.strokeStyle = "rgba(51, 70, 99, 0.25)";
      ctx.strokeRect(z.x, 58, z.w, 570);
      ctx.fillStyle = "rgba(104, 122, 148, 0.55)";
      ctx.fillText(z.label, z.x + 12, 76);
    }
  }

  _drawEdges(ctx) {
    const now = Date.now();
    for (const e of state.edges) {
      const b = this._edgeBezier(e);
      if (!b) continue;
      const isSelected = state.selectedEdgeId === e.id;
      const isHover = this.hoverEdgeId === e.id;
      const pulseAt = state.activeEdgePulses.get(e.id) || 0;
      const pulsing = now - pulseAt < 2600;
      const isErr = e.status === "error" || b.src.status === "failed" || b.tgt.status === "blocked";

      const baseColor = isErr
        ? "#ef4444"
        : pulsing
        ? "#f59e0b"
        : isSelected || isHover
        ? "#67e8f9"
        : e.last_rows > 0
        ? "#22d3ee"
        : "#334663";

      // Outer industrial pipe casing
      ctx.save();
      ctx.beginPath();
      ctx.moveTo(b.x1, b.y1);
      ctx.bezierCurveTo(b.cx1, b.cy1, b.cx2, b.cy2, b.x2, b.y2);
      ctx.strokeStyle = isSelected ? "rgba(34, 211, 238, 0.35)" : "rgba(15, 23, 35, 0.9)";
      ctx.lineWidth = isSelected ? 10 : 7;
      ctx.stroke();

      // Inner conduit line
      ctx.beginPath();
      ctx.moveTo(b.x1, b.y1);
      ctx.bezierCurveTo(b.cx1, b.cy1, b.cx2, b.cy2, b.x2, b.y2);
      ctx.strokeStyle = baseColor;
      ctx.lineWidth = isSelected || pulsing ? 2.6 : 1.8;
      if (isErr) ctx.setLineDash([6, 4]);
      ctx.stroke();
      ctx.setLineDash([]);

      // Moving conveyor data packets!
      if (state.showPackets && !isErr && (e.last_rows > 0 || pulsing)) {
        const count = Math.max(2, Math.min(6, Math.ceil(Math.log10((e.last_rows || 10) + 10) * 1.5)));
        const speed = pulsing ? 0.55 : 0.18 + Math.min(0.22, (e.last_rows || 0) / 1200);
        for (let i = 0; i < count; i++) {
          const t = (this._t * speed + i / count) % 1;
          const pt = this._bezierPoint(b, t);
          ctx.beginPath();
          ctx.arc(pt.x, pt.y, pulsing ? 4.2 : 3.0, 0, Math.PI * 2);
          ctx.fillStyle = pulsing ? "#fbbf24" : "#67e8f9";
          ctx.shadowColor = pulsing ? "#f59e0b" : "#22d3ee";
          ctx.shadowBlur = pulsing ? 12 : 6;
          ctx.fill();
        }
        ctx.shadowBlur = 0;
      }

      // Conduit row badge at midpoint
      const mid = this._bezierPoint(b, 0.5);
      if (e.last_rows > 0 || e.label || isHover || isSelected) {
        const txt = e.last_rows > 0 ? `${e.last_rows} r` : e.label || "wire";
        ctx.font = "600 9px 'JetBrains Mono', monospace";
        const tw = ctx.measureText(txt).width + 10;
        ctx.fillStyle = isSelected ? "#162738" : "rgba(11, 16, 24, 0.92)";
        ctx.strokeStyle = isSelected ? "#22d3ee" : "#233044";
        ctx.lineWidth = 1;
        this._roundRect(ctx, mid.x - tw / 2, mid.y - 8, tw, 16, 3);
        ctx.fill();
        ctx.stroke();
        ctx.fillStyle = isErr ? "#fca5a5" : "#a4b3c7";
        ctx.textAlign = "center";
        ctx.textBaseline = "middle";
        ctx.fillText(txt, mid.x, mid.y + 0.5);
      }

      ctx.restore();
    }
  }

  _drawLiveWire(ctx) {
    const src = state.nodes.find((n) => n.id === this.wiring.sourceId);
    if (!src) return;
    const x1 = src.x + NODE_W;
    const y1 = src.y + NODE_H / 2;
    const x2 = this.wiring.x;
    const y2 = this.wiring.y;
    const span = Math.max(50, Math.abs(x2 - x1) * 0.45);
    ctx.save();
    ctx.beginPath();
    ctx.moveTo(x1, y1);
    ctx.bezierCurveTo(x1 + span, y1, x2 - span, y2, x2, y2);
    ctx.strokeStyle = "#f59e0b";
    ctx.lineWidth = 2.4;
    ctx.setLineDash([6, 4]);
    ctx.stroke();
    ctx.restore();
  }

  _drawNodes(ctx) {
    for (const n of state.nodes) {
      const style = TYPE_STYLE[n.subtype === "mart" ? "mart" : n.node_type] || TYPE_STYLE.sql;
      const isSelected = state.selectedNodeId === n.id;
      const isHover = this.hoverNodeId === n.id;
      const isRunning = n.status === "running" || state.runningNodes.has(n.id);
      const stCol = STATUS_COLOR[isRunning ? "running" : (n.status || "idle")] || "#64748b";

      ctx.save();

      // Drop shadow / active aura
      ctx.shadowColor = isRunning
        ? "rgba(245, 158, 11, 0.45)"
        : isSelected
        ? "rgba(34, 211, 238, 0.35)"
        : "rgba(0, 0, 0, 0.55)";
      ctx.shadowBlur = isRunning || isSelected ? 18 : 10;

      // Chassis body
      ctx.fillStyle = isSelected ? "#141d2b" : "#101620";
      ctx.strokeStyle = isSelected ? "#22d3ee" : isHover ? "#3b5274" : "#243247";
      ctx.lineWidth = isSelected ? 1.8 : 1.2;
      this._roundRect(ctx, n.x, n.y, NODE_W, NODE_H, 6);
      ctx.fill();
      ctx.shadowBlur = 0;
      ctx.stroke();

      // Left power rail stripe
      ctx.fillStyle = style.accent;
      this._roundRect(ctx, n.x, n.y, 4, NODE_H, 2);
      ctx.fill();

      // Header metallic strip
      ctx.fillStyle = "rgba(255, 255, 255, 0.03)";
      ctx.fillRect(n.x + 4, n.y + 1, NODE_W - 5, 24);
      ctx.strokeStyle = "rgba(35, 48, 68, 0.8)";
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(n.x + 4, n.y + 25);
      ctx.lineTo(n.x + NODE_W - 1, n.y + 25);
      ctx.stroke();

      // Glyph + Type label
      ctx.font = "700 10px 'JetBrains Mono', monospace";
      ctx.textAlign = "left";
      ctx.textBaseline = "middle";
      ctx.fillStyle = style.accent;
      ctx.fillText(`${style.glyph} ${style.label}`, n.x + 12, n.y + 13);

      // Layer pill
      const layerTxt = (n.layer || "silver").toUpperCase();
      ctx.font = "700 8px 'JetBrains Mono', monospace";
      const lw = ctx.measureText(layerTxt).width + 8;
      ctx.fillStyle = "rgba(104, 122, 148, 0.16)";
      this._roundRect(ctx, n.x + NODE_W - lw - 22, n.y + 6, lw, 13, 2);
      ctx.fill();
      ctx.fillStyle = n.layer === "gold" ? "#fbbf24" : n.layer === "bronze" ? "#fb923c" : "#94a3b8";
      ctx.textAlign = "center";
      ctx.fillText(layerTxt, n.x + NODE_W - lw / 2 - 22, n.y + 13);

      // Status LED
      const ledX = n.x + NODE_W - 12;
      const ledY = n.y + 13;
      const pulse = isRunning ? 0.5 + 0.5 * Math.sin(this._t * 9) : 1;
      ctx.beginPath();
      ctx.arc(ledX, ledY, 4, 0, Math.PI * 2);
      ctx.fillStyle = stCol;
      ctx.globalAlpha = pulse;
      ctx.shadowColor = stCol;
      ctx.shadowBlur = 8;
      ctx.fill();
      ctx.globalAlpha = 1;
      ctx.shadowBlur = 0;

      // Machine Name
      ctx.textAlign = "left";
      ctx.font = "700 12px 'JetBrains Mono', monospace";
      ctx.fillStyle = "#e8eef7";
      const displayName = n.name.length > 23 ? n.name.slice(0, 22) + "…" : n.name;
      ctx.fillText(displayName, n.x + 12, n.y + 42);

      // Telemetry footer readout
      ctx.font = "500 10px 'JetBrains Mono', monospace";
      ctx.fillStyle = "#8aa0bc";
      const rowsTxt = `${(n.last_row_count || 0).toLocaleString()} rows`;
      const durTxt = n.last_duration_ms ? `${Math.round(n.last_duration_ms)}ms` : "idle";
      ctx.fillText(rowsTxt, n.x + 12, n.y + 62);
      ctx.textAlign = "right";
      ctx.fillStyle = n.status === "failed" ? "#fca5a5" : "#687a94";
      ctx.fillText(durTxt, n.x + NODE_W - 10, n.y + 62);

      // Bottom utilization / progress gauge bar
      ctx.fillStyle = "#0a0e14";
      ctx.fillRect(n.x + 12, n.y + 74, NODE_W - 22, 4);
      const fillFrac = isRunning
        ? ((this._t * 0.8) % 1)
        : n.status === "failed"
        ? 1
        : n.last_row_count > 0
        ? Math.min(1, Math.log10(n.last_row_count + 1) / 3.5)
        : 0;
      ctx.fillStyle = isRunning ? "#f59e0b" : stCol;
      ctx.fillRect(n.x + 12, n.y + 74, (NODE_W - 22) * fillFrac, 4);

      // Input & Output Ports
      this._drawPort(ctx, n.x, n.y + NODE_H / 2, "in", n.id);
      this._drawPort(ctx, n.x + NODE_W, n.y + NODE_H / 2, "out", n.id);

      // Selection HUD corner brackets
      if (isSelected) {
        ctx.strokeStyle = "#22d3ee";
        ctx.lineWidth = 2;
        const m = 5, l = 10;
        const corners = [
          [n.x - m, n.y - m, 1, 1],
          [n.x + NODE_W + m, n.y - m, -1, 1],
          [n.x - m, n.y + NODE_H + m, 1, -1],
          [n.x + NODE_W + m, n.y + NODE_H + m, -1, -1],
        ];
        for (const [cx, cy, dx, dy] of corners) {
          ctx.beginPath();
          ctx.moveTo(cx + dx * l, cy);
          ctx.lineTo(cx, cy);
          ctx.lineTo(cx, cy + dy * l);
          ctx.stroke();
        }
      }

      ctx.restore();
    }
  }

  _drawPort(ctx, px, py, side, nodeId) {
    const hot = this.hoverPort && this.hoverPort.nodeId === nodeId && this.hoverPort.side === side;
    ctx.beginPath();
    ctx.arc(px, py, hot ? PORT_R + 2 : PORT_R, 0, Math.PI * 2);
    ctx.fillStyle = hot ? "#f59e0b" : side === "out" ? "#22d3ee" : "#182230";
    ctx.strokeStyle = hot ? "#fef08a" : "#67e8f9";
    ctx.lineWidth = 1.6;
    ctx.fill();
    ctx.stroke();
  }

  _drawDrones(ctx) {
    for (let idx = 0; idx < state.agents.length; idx++) {
      const ag = state.agents[idx];
      // Smooth glide toward target node or patrol point with organic hover orbit
      const targetNode = ag.target_node_id ? state.nodes.find((n) => n.id === ag.target_node_id) : null;
      const baseX = targetNode ? targetNode.x + NODE_W * 0.5 : (ag.x || 300 + idx * 240);
      const baseY = targetNode ? targetNode.y - 30 : (ag.y || 95);
      const orbitX = Math.cos(this._t * (0.7 + idx * 0.13) + idx * 1.4) * 24;
      const orbitY = Math.sin(this._t * (0.9 + idx * 0.11) + idx * 2.1) * 10;
      const tx = baseX + orbitX;
      const ty = baseY + orbitY;

      let cur = this.droneAnim.get(ag.agent_id);
      if (!cur) cur = { x: tx, y: ty };
      cur.x += (tx - cur.x) * 0.06;
      cur.y += (ty - cur.y) * 0.06;
      this.droneAnim.set(ag.agent_id, cur);

      ctx.save();
      const col = ag.agent_id === "GREMLIN-05" ? "#fb923c" : ag.autopilot ? "#10b981" : "#a78bfa";

      // Radar pulse ring
      const ringR = 14 + ((this._t * 14 + idx * 5) % 14);
      ctx.beginPath();
      ctx.arc(cur.x, cur.y, ringR, 0, Math.PI * 2);
      ctx.strokeStyle = col;
      ctx.globalAlpha = Math.max(0, 0.35 - (ringR - 14) / 40);
      ctx.lineWidth = 1.2;
      ctx.stroke();
      ctx.globalAlpha = 1;

      // Hexagonal drone chassis
      ctx.beginPath();
      for (let s = 0; s < 6; s++) {
        const a = (Math.PI / 3) * s + this._t * 0.4;
        const rx = cur.x + Math.cos(a) * 11;
        const ry = cur.y + Math.sin(a) * 11;
        if (s === 0) ctx.moveTo(rx, ry);
        else ctx.lineTo(rx, ry);
      }
      ctx.closePath();
      ctx.fillStyle = "#141022";
      ctx.strokeStyle = col;
      ctx.lineWidth = 1.8;
      ctx.shadowColor = col;
      ctx.shadowBlur = 10;
      ctx.fill();
      ctx.stroke();
      ctx.shadowBlur = 0;

      // Core eye
      ctx.beginPath();
      ctx.arc(cur.x, cur.y, 3, 0, Math.PI * 2);
      ctx.fillStyle = col;
      ctx.fill();

      // Callout label
      ctx.font = "700 9px 'JetBrains Mono', monospace";
      const label = ag.autopilot ? `${ag.name} [AUTO]` : ag.name;
      const lw = ctx.measureText(label).width + 8;
      ctx.fillStyle = "rgba(13, 18, 26, 0.9)";
      ctx.strokeStyle = col;
      ctx.lineWidth = 0.9;
      this._roundRect(ctx, cur.x - lw / 2, cur.y + 14, lw, 14, 3);
      ctx.fill();
      ctx.stroke();
      ctx.fillStyle = "#e8eef7";
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(label, cur.x, cur.y + 21);

      ctx.restore();
    }
  }

  _drawMinimap(ctx, W, H) {
    const nodes = state.nodes;
    if (!nodes.length) return;
    const mw = 166, mh = 96;
    const mx = 12, my = H - mh - 12;

    ctx.save();
    ctx.fillStyle = "rgba(10, 14, 21, 0.88)";
    ctx.strokeStyle = "#233044";
    ctx.lineWidth = 1;
    this._roundRect(ctx, mx, my, mw, mh, 5);
    ctx.fill();
    ctx.stroke();

    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (const n of nodes) {
      minX = Math.min(minX, n.x);
      minY = Math.min(minY, n.y);
      maxX = Math.max(maxX, n.x + NODE_W);
      maxY = Math.max(maxY, n.y + NODE_H);
    }
    const pad = 60;
    const bw = Math.max(300, maxX - minX + pad * 2);
    const bh = Math.max(200, maxY - minY + pad * 2);
    const sc = Math.min((mw - 12) / bw, (mh - 12) / bh);
    const ox = mx + 6 - (minX - pad) * sc;
    const oy = my + 6 - (minY - pad) * sc;

    for (const e of state.edges) {
      const s = nodes.find((n) => n.id === e.source_id);
      const t = nodes.find((n) => n.id === e.target_id);
      if (!s || !t) continue;
      ctx.strokeStyle = "rgba(34, 211, 238, 0.35)";
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(ox + (s.x + NODE_W) * sc, oy + (s.y + NODE_H / 2) * sc);
      ctx.lineTo(ox + t.x * sc, oy + (t.y + NODE_H / 2) * sc);
      ctx.stroke();
    }

    for (const n of nodes) {
      const st = TYPE_STYLE[n.subtype === "mart" ? "mart" : n.node_type] || TYPE_STYLE.sql;
      ctx.fillStyle = n.status === "failed" ? "#ef4444" : st.accent;
      ctx.fillRect(ox + n.x * sc, oy + n.y * sc, Math.max(4, NODE_W * sc), Math.max(3, NODE_H * sc));
    }

    // Current viewport box clamped cleanly inside minimap border
    const tl = this.screenToWorld(0, 0);
    const br = this.screenToWorld(W, H);
    const vx1 = Math.max(mx + 2, Math.min(mx + mw - 2, ox + tl.x * sc));
    const vy1 = Math.max(my + 2, Math.min(my + mh - 2, oy + tl.y * sc));
    const vx2 = Math.max(vx1, Math.min(mx + mw - 2, ox + br.x * sc));
    const vy2 = Math.max(vy1, Math.min(my + mh - 2, oy + br.y * sc));
    ctx.strokeStyle = "rgba(245, 158, 11, 0.7)";
    ctx.lineWidth = 1;
    ctx.strokeRect(vx1, vy1, Math.max(2, vx2 - vx1), Math.max(2, vy2 - vy1));
    ctx.restore();
  }

  _roundRect(ctx, x, y, w, h, r) {
    ctx.beginPath();
    ctx.moveTo(x + r, y);
    ctx.lineTo(x + w - r, y);
    ctx.quadraticCurveTo(x + w, y, x + w, y + r);
    ctx.lineTo(x + w, y + h - r);
    ctx.quadraticCurveTo(x + w, y + h, x + w - r, y + h);
    ctx.lineTo(x + r, y + h);
    ctx.quadraticCurveTo(x, y + h, x, y + h - r);
    ctx.lineTo(x, y + r);
    ctx.quadraticCurveTo(x, y, x + r, y);
    ctx.closePath();
  }
}
