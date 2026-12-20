// 3D Factorio-Inspired Industrial Data Foundry Engine (Three.js 0.180 + UnrealBloom + GLB Assets)

import { loadGLBModel } from "./glb_loader.js";
import { esc, fmtMs, fmtNum, state } from "./state.js";

const WORLD_SCALE = 0.022;
const ORIGIN_X = 760;
const ORIGIN_Y = 320;
const GRID_UNIT = 2.0;

const MODEL_URLS = {
  ingestion: "/static/assets/models/extractor_drill.glb",
  sql:       "/static/assets/models/sql_smelter.glb",
  python:    "/static/assets/models/python_refinery.glb",
  quality:   "/static/assets/models/quality_scanner.glb",
  sink:      "/static/assets/models/export_silo.glb",
  agent:     "/static/assets/models/agent_drone.glb",
  pylon:     "/static/assets/models/conveyor_pylon.glb",
};

const TYPE_COLOR = {
  ingestion: 0xf59e0b,
  sql:       0x22d3ee,
  python:    0xa78bfa,
  quality:   0x10b981,
  sink:      0xfb923c,
  agent:     0xc084fc,
};

const STATUS_HEX = {
  success: 0x10b981,
  running: 0xf59e0b,
  failed:  0xef4444,
  blocked: 0xef4444,
  warn:    0xf59e0b,
  idle:    0x64748b,
};

function nodeTo3D(nx, ny) {
  return {
    x: (nx - ORIGIN_X) * WORLD_SCALE,
    z: (ny - ORIGIN_Y) * WORLD_SCALE,
  };
}

function worldToNode2D(wx, wz) {
  return {
    x: Math.round((wx / WORLD_SCALE + ORIGIN_X) / 14) * 14,
    y: Math.round((wz / WORLD_SCALE + ORIGIN_Y) / 14) * 14,
  };
}

function snapFloor(v) {
  return Math.round(v / GRID_UNIT) * GRID_UNIT;
}

export class Factory3D {
  constructor(containerEl, labelLayerEl, callbacks) {
    this.container = containerEl;
    this.labelLayer = labelLayerEl;
    this.cb = callbacks;
    this.THREE = window.THREE;

    // Camera spherical orbit state (Isometric Factorio default)
    this.target = new this.THREE.Vector3(0, 0, 0);
    this.yaw = Math.PI * 0.25;      // 45° classic isometric angle
    this.pitch = 0.72;              // ~41° elevation
    this.distance = 26;
    this.cameraPreset = "iso";

    // Build / wire interaction modes
    this.buildMode = null;          // null | 'ingestion' | 'sql' | 'python' | 'quality' | 'sink'
    this.wireMode = false;
    this.wireSourceId = null;

    // Scene registries
    this.nodeEntries = new Map();   // nodeId -> { group, model, rotor, cores, ring, statusMat, labelEl, stampAnim }
    this.edgeEntries = new Map();   // edgeId -> { group, curve, beltMesh, packets, status }
    this.droneEntries = new Map();  // agentId -> { group, rotor, core, beam, pos, labelEl }
    this.ghostGroup = null;
    this.wirePreviewLine = null;

    // Input state
    this.raycaster = new this.THREE.Raycaster();
    this.mouseNDC = new this.THREE.Vector2();
    this.floorPlane = new this.THREE.Plane(new this.THREE.Vector3(0, 1, 0), 0);
    this.dragState = null;          // { kind: 'pan'|'orbit'|'node', ... }
    this.keysDown = new Set();
    this.modelsReady = false;
    this._syncing = false;
    this._syncQueued = false;
    this._buildModeSeq = 0;
    this._t = 0;
    this._lastFrame = performance.now();
    this._raf = null;

    // Shared immutable geometries/materials reused across conveyor belts & sockets to prevent GPU leaks
    this._sharedPylonGeo = new this.THREE.BoxGeometry(0.18, 0.54, 0.44);
    this._sharedPylonMat = new this.THREE.MeshStandardMaterial({ color: 0x161f2d, metalness: 0.8, roughness: 0.5 });
    this._sharedCrateGeo = new this.THREE.BoxGeometry(0.28, 0.18, 0.28);
    this._sharedRingGeo = new this.THREE.RingGeometry(1.36, 1.54, 32);
    this._sharedSockGeo = new this.THREE.SphereGeometry(0.18, 12, 12);
    this._sharedBeamGeo = new this.THREE.ConeGeometry(0.95, 2.8, 16, 1, true);
    this._sharedGeoSet = new Set([
      this._sharedPylonGeo, this._sharedCrateGeo, this._sharedRingGeo, this._sharedSockGeo, this._sharedBeamGeo,
    ]);
    this._sharedMatSet = new Set([this._sharedPylonMat]);

    this._initScene();
    this._bindEvents();
    this._preloadModels().then(() => {
      this.modelsReady = true;
      this.syncGraph();
      this.fitToView();
    });
    this._startLoop();
  }

  _initScene() {
    const THREE = this.THREE;
    const w = Math.max(320, this.container.clientWidth);
    const h = Math.max(320, this.container.clientHeight);

    this.scene = new THREE.Scene();
    this.scene.background = new THREE.Color(0x070a0f);
    this.scene.fog = new THREE.FogExp2(0x070a0f, 0.013);

    this.camera = new THREE.PerspectiveCamera(42, w / h, 0.5, 220);
    this._applyCamera();

    this.renderer = new THREE.WebGLRenderer({ antialias: true, powerPreference: "high-performance" });
    this.renderer.setSize(w, h);
    this.renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    this.renderer.shadowMap.enabled = true;
    this.renderer.shadowMap.type = THREE.PCFSoftShadowMap;
    this.renderer.toneMapping = THREE.ACESFilmicToneMapping;
    this.renderer.toneMappingExposure = 1.15;

    this.container.insertBefore(this.renderer.domElement, this.container.firstChild);
    this.renderer.domElement.style.display = "block";
    this.renderer.domElement.style.width = "100%";
    this.renderer.domElement.style.height = "100%";

    // Post-processing with UnrealBloomPass for frontier-AI emissive glow
    try {
      this.composer = new THREE.EffectComposer(this.renderer);
      this.composer.addPass(new THREE.RenderPass(this.scene, this.camera));
      this.bloomPass = new THREE.UnrealBloomPass(new THREE.Vector2(w, h), 0.38, 0.45, 0.76);
      this.composer.addPass(this.bloomPass);
      this.composer.addPass(new THREE.OutputPass());
    } catch {
      this.composer = null;
    }

    // Industrial 3-point foundry lighting
    const hemi = new THREE.HemisphereLight(0x8bb4e8, 0x1a1410, 0.75);
    this.scene.add(hemi);

    const key = new THREE.DirectionalLight(0xdbeafe, 2.2);
    key.position.set(22, 34, 18);
    key.castShadow = true;
    key.shadow.mapSize.set(2048, 2048);
    key.shadow.camera.left = -36;
    key.shadow.camera.right = 36;
    key.shadow.camera.top = 36;
    key.shadow.camera.bottom = -36;
    key.shadow.camera.near = 2;
    key.shadow.camera.far = 110;
    key.shadow.bias = -0.0005;
    this.scene.add(key);

    // Warm Factorio furnace bounce light
    const warmRim = new THREE.DirectionalLight(0xf59e0b, 0.9);
    warmRim.position.set(-24, 12, -18);
    this.scene.add(warmRim);

    // Cool cyan telemetry rim light
    const cyanRim = new THREE.DirectionalLight(0x22d3ee, 0.65);
    cyanRim.position.set(16, 10, -24);
    this.scene.add(cyanRim);

    // Procedural brushed industrial factory floorplate
    this._buildFactoryFloor();

    // Scene containers
    this.machinesGroup = new THREE.Group();
    this.conveyorsGroup = new THREE.Group();
    this.dronesGroup = new THREE.Group();
    this.fxGroup = new THREE.Group();
    this.scene.add(this.machinesGroup, this.conveyorsGroup, this.dronesGroup, this.fxGroup);
  }

  _buildFactoryFloor() {
    const THREE = this.THREE;
    // Generate crisp industrial tile texture on an offscreen canvas
    const c = document.createElement("canvas");
    c.width = 256;
    c.height = 256;
    const g = c.getContext("2d");
    g.fillStyle = "#0b1017";
    g.fillRect(0, 0, 256, 256);

    // Subtle steel plate bevel & rivets
    g.strokeStyle = "#16202e";
    g.lineWidth = 4;
    g.strokeRect(2, 2, 252, 252);

    g.strokeStyle = "rgba(34, 211, 238, 0.08)";
    g.lineWidth = 1;
    g.beginPath();
    g.moveTo(128, 0); g.lineTo(128, 256);
    g.moveTo(0, 128); g.lineTo(256, 128);
    g.stroke();

    // Corner bolt studs
    g.fillStyle = "#1e2a3c";
    for (const [rx, ry] of [[14, 14], [242, 14], [14, 242], [242, 242]]) {
      g.beginPath();
      g.arc(rx, ry, 3, 0, Math.PI * 2);
      g.fill();
    }

    const tex = new THREE.CanvasTexture(c);
    tex.wrapS = THREE.RepeatWrapping;
    tex.wrapT = THREE.RepeatWrapping;
    tex.repeat.set(70, 70);
    tex.anisotropy = 8;

    const floorGeo = new THREE.PlaneGeometry(180, 180);
    const floorMat = new THREE.MeshStandardMaterial({
      map: tex,
      roughness: 0.72,
      metalness: 0.35,
    });
    this.floorMesh = new THREE.Mesh(floorGeo, floorMat);
    this.floorMesh.rotation.x = -Math.PI / 2;
    this.floorMesh.receiveShadow = true;
    this.scene.add(this.floorMesh);

    // Fine coordinate grid overlay
    const grid = new THREE.GridHelper(160, 80, 0x26374f, 0x131c29);
    grid.position.y = 0.015;
    this.scene.add(grid);
  }

  async _preloadModels() {
    await Promise.all(
      Object.values(MODEL_URLS).map((u) => loadGLBModel(u).catch((e) => console.error("GLB load error:", u, e)))
    );
  }

  _disposeGroup(group, { disposeGeometries = false } = {}) {
    if (!group) return;
    group.traverse((obj) => {
      if (!obj.isMesh) return;
      if (disposeGeometries && obj.geometry && !this._sharedGeoSet.has(obj.geometry)) {
        obj.geometry.dispose();
      }
      if (obj.material) {
        const mats = Array.isArray(obj.material) ? obj.material : [obj.material];
        for (const m of mats) {
          if (m && !this._sharedMatSet.has(m)) m.dispose();
        }
      }
    });
  }

  // ---- BUILD / WIRE / CAMERA PUBLIC API ----

  async setBuildMode(nodeType) {
    const seq = ++this._buildModeSeq;
    this.buildMode = nodeType || null;
    if (this.buildMode) {
      this.setWireMode(false);
    }
    if (this.ghostGroup) {
      this.fxGroup.remove(this.ghostGroup);
      this._disposeGroup(this.ghostGroup, { disposeGeometries: false });
      this.ghostGroup = null;
    }
    if (this.buildMode) {
      const url = MODEL_URLS[this.buildMode === "database" ? "ingestion" : this.buildMode] || MODEL_URLS.sql;
      try {
        const g = await loadGLBModel(url);
        if (seq !== this._buildModeSeq || !this.buildMode) {
          this._disposeGroup(g, { disposeGeometries: false });
          return;
        }
        const col = TYPE_COLOR[this.buildMode] || 0x22d3ee;
        g.traverse((o) => {
          if (o.isMesh) {
            o.castShadow = false;
            if (o.material) o.material.dispose();
            o.material = new this.THREE.MeshStandardMaterial({
              color: col,
              emissive: col,
              emissiveIntensity: 0.65,
              transparent: true,
              opacity: 0.48,
              wireframe: false,
            });
          }
        });
        const ringMat = new this.THREE.MeshBasicMaterial({ color: col, side: this.THREE.DoubleSide, transparent: true, opacity: 0.8 });
        const ring = new this.THREE.Mesh(this._sharedRingGeo, ringMat);
        ring.rotation.x = -Math.PI / 2;
        ring.position.y = 0.04;
        g.add(ring);

        this.ghostGroup = g;
        this.ghostGroup.visible = false;
        this.fxGroup.add(this.ghostGroup);
      } catch (e) {
        console.error(e);
      }
    }
    this.renderer.domElement.style.cursor = this.buildMode ? "crosshair" : this.wireMode ? "cell" : "grab";
    this.cb.onModeChanged?.({ buildMode: this.buildMode, wireMode: this.wireMode });
  }

  setWireMode(enabled) {
    this.wireMode = !!enabled;
    this.wireSourceId = null;
    this._clearWirePreview();
    if (this.wireMode && this.buildMode) {
      this.setBuildMode(null);
    }
    this.renderer.domElement.style.cursor = this.wireMode ? "cell" : this.buildMode ? "crosshair" : "grab";
    this.cb.onModeChanged?.({ buildMode: this.buildMode, wireMode: this.wireMode });
  }

  setCameraPreset(preset) {
    this.cameraPreset = preset;
    if (preset === "iso") {
      this.yaw = Math.PI * 0.25;
      this.pitch = 0.72;
    } else if (preset === "top") {
      this.yaw = 0;
      this.pitch = 1.48;
    } else if (preset === "hero") {
      this.yaw = 0.58;
      this.pitch = 0.44;
    }
    this._applyCamera();
  }

  zoomBy(factor) {
    this.distance = Math.max(7, Math.min(72, this.distance / factor));
    this._applyCamera();
    this._updateZoomHud();
  }

  fitToView() {
    this.resize();
    if (!state.nodes.length) {
      this.target.set(0, 0, 0);
      this.distance = 22;
      this._applyCamera();
      this._updateZoomHud();
      return;
    }
    let minX = Infinity, maxX = -Infinity, minZ = Infinity, maxZ = -Infinity;
    for (const n of state.nodes) {
      const p = nodeTo3D(n.x, n.y);
      minX = Math.min(minX, p.x);
      maxX = Math.max(maxX, p.x);
      minZ = Math.min(minZ, p.z);
      maxZ = Math.max(maxZ, p.z);
    }
    this.target.set((minX + maxX) * 0.5, 0, (minZ + maxZ) * 0.5);
    // Fit the assets at their projected depths, including the near end of a long chain.
    const tan = Math.tan(this.camera.fov * Math.PI / 360);
    let distance = 16;
    for (const node of state.nodes) {
      const p = nodeTo3D(node.x, node.y);
      const dx = p.x - this.target.x, dz = p.z - this.target.z;
      const across = dx * Math.cos(this.yaw) - dz * Math.sin(this.yaw);
      const forward = dx * Math.sin(this.yaw) + dz * Math.cos(this.yaw);
      const depth = forward * Math.cos(this.pitch);
      distance = Math.max(distance, depth + (Math.abs(across) + 2.4) / (tan * this.camera.aspect),
        depth + (Math.abs(forward * Math.sin(this.pitch)) + 3.5) / tan);
    }
    this.distance = Math.min(72, distance);
    this._applyCamera();
    this._updateZoomHud();
  }

  resize() {
    const w = Math.max(300, this.container.clientWidth);
    const h = Math.max(300, this.container.clientHeight);
    this.camera.aspect = w / h;
    this.camera.updateProjectionMatrix();
    this.renderer.setSize(w, h);
    if (this.composer) this.composer.setSize(w, h);
    if (this.bloomPass) this.bloomPass.setSize(w, h);
  }

  _applyCamera() {
    const horiz = this.distance * Math.cos(this.pitch);
    const y = this.distance * Math.sin(this.pitch);
    this.camera.position.set(
      this.target.x + horiz * Math.sin(this.yaw),
      this.target.y + y,
      this.target.z + horiz * Math.cos(this.yaw)
    );
    this.camera.lookAt(this.target);
  }

  _updateZoomHud() {
    const el = document.getElementById("hud-zoom-pct");
    if (el) el.textContent = `${Math.round((26 / this.distance) * 100)}%`;
  }

  // ---- SYNC LIVE GRAPH STATE TO 3D SCENE (SERIALIZED TO PREVENT DUPLICATES) ----

  async syncGraph() {
    if (!this.modelsReady) return;
    if (this._syncing) {
      this._syncQueued = true;
      return;
    }
    this._syncing = true;
    try {
      do {
        this._syncQueued = false;
        await this._syncNodes();
        this._syncEdges();
        await this._syncDrones();
      } while (this._syncQueued);
    } finally {
      this._syncing = false;
    }
  }

  async _syncNodes() {
    const THREE = this.THREE;
    const activeIds = new Set(state.nodes.map((n) => n.id));

    // Remove deleted nodes & dispose cloned materials
    for (const [nid, entry] of this.nodeEntries.entries()) {
      if (!activeIds.has(nid)) {
        this.machinesGroup.remove(entry.group);
        this._disposeGroup(entry.group, { disposeGeometries: false });
        entry.labelEl?.remove();
        this.nodeEntries.delete(nid);
      }
    }

    for (const n of state.nodes) {
      const pos3 = nodeTo3D(n.x, n.y);
      let entry = this.nodeEntries.get(n.id);

      if (!entry || entry.nodeType !== n.node_type) {
        if (entry) {
          this.machinesGroup.remove(entry.group);
          this._disposeGroup(entry.group, { disposeGeometries: false });
          entry.labelEl?.remove();
          this.nodeEntries.delete(n.id);
        }
        const url = MODEL_URLS[n.node_type] || MODEL_URLS.sql;
        const model = await loadGLBModel(url);
        // Re-check node still exists after async await
        if (!state.nodes.some((x) => x.id === n.id)) {
          this._disposeGroup(model, { disposeGeometries: false });
          continue;
        }

        const group = new THREE.Group();
        group.userData = { kind: "node", nodeId: n.id };

        let rotor = null;
        const cores = [];
        model.traverse((obj) => {
          obj.userData = { kind: "node", nodeId: n.id };
          if (obj.name === "part_rotor" && !rotor) rotor = obj;
          if (obj.isMesh && (obj.name === "part_core" || obj.parent?.name === "part_core")) {
            obj.userData.baseEmissive = obj.material?.emissive ? obj.material.emissive.getHex() : 0x22d3ee;
            cores.push(obj);
          }
        });
        group.add(model);

        // Status beacon ring on factory floor under machine
        const ringMat = new THREE.MeshBasicMaterial({
          color: STATUS_HEX[n.status] || 0x22d3ee,
          side: THREE.DoubleSide,
          transparent: true,
          opacity: 0.55,
        });
        const ring = new THREE.Mesh(this._sharedRingGeo, ringMat);
        ring.rotation.x = -Math.PI / 2;
        ring.position.y = 0.03;
        ring.userData = { kind: "node", nodeId: n.id };
        group.add(ring);

        // 3D Input (-X) & Output (+X) Conveyor Manifold Sockets
        const inSock = new THREE.Mesh(
          this._sharedSockGeo,
          new THREE.MeshStandardMaterial({ color: 0x38bdf8, emissive: 0x22d3ee, emissiveIntensity: 0.7 })
        );
        inSock.position.set(-1.32, 0.56, 0);
        inSock.userData = { kind: "port", side: "in", nodeId: n.id };

        const outSock = new THREE.Mesh(
          this._sharedSockGeo,
          new THREE.MeshStandardMaterial({ color: 0xf59e0b, emissive: 0xf59e0b, emissiveIntensity: 1.2 })
        );
        outSock.position.set(1.32, 0.56, 0);
        outSock.userData = { kind: "port", side: "out", nodeId: n.id };
        group.add(inSock, outSock);

        // Projected crisp HUD label
        const labelEl = document.createElement("div");
        labelEl.className = "label3d";
        this.labelLayer.appendChild(labelEl);

        group.position.set(pos3.x, 0, pos3.z);
        this.machinesGroup.add(group);

        entry = {
          nodeType: n.node_type,
          group,
          model,
          rotor,
          cores,
          ring,
          ringMat,
          labelEl,
          stampAnim: 1.0,
        };
        this.nodeEntries.set(n.id, entry);
      } else {
        if (!(this.dragState?.kind === "node" && this.dragState.nodeId === n.id)) {
          entry.group.position.set(pos3.x, 0, pos3.z);
        }
      }

      // Update crisp label contents & status visuals
      const isSelected = state.selectedNodeId === n.id;
      const isWireSrc = this.wireSourceId === n.id;
      const isRunning = n.status === "running" || state.runningNodes.has(n.id);
      const stCol = STATUS_HEX[isRunning ? "running" : n.status] || 0x64748b;

      entry.ringMat.color.setHex(isWireSrc ? 0xf59e0b : isSelected ? 0x22d3ee : stCol);
      entry.ringMat.opacity = isSelected || isWireSrc ? 0.95 : isRunning ? 0.85 : 0.42;

      entry.labelEl.className = `label3d ${isSelected ? "selected" : ""} ${n.status === "failed" ? "fault" : ""}`;
      entry.labelEl.innerHTML = `
        <span class="l3-dot" style="background:#${stCol.toString(16).padStart(6, "0")}"></span>
        <span class="l3-name">${esc(n.name)}</span>
        <span class="l3-stat">${fmtNum(n.last_row_count)}r · ${n.last_duration_ms ? fmtMs(n.last_duration_ms) : "idle"}</span>
      `;
    }
  }

  _syncEdges() {
    const THREE = this.THREE;
    // Properly dispose old conveyor geometries & materials to prevent GPU leaks
    for (const [, entry] of this.edgeEntries.entries()) {
      this.conveyorsGroup.remove(entry.group);
      this._disposeGroup(entry.group, { disposeGeometries: true });
    }
    this.edgeEntries.clear();

    for (const e of state.edges) {
      const src = state.nodes.find((n) => n.id === e.source_id);
      const tgt = state.nodes.find((n) => n.id === e.target_id);
      if (!src || !tgt) continue;

      const s3 = nodeTo3D(src.x, src.y);
      const t3 = nodeTo3D(tgt.x, tgt.y);

      const p0 = new THREE.Vector3(s3.x + 1.32, 0.56, s3.z);
      const p3 = new THREE.Vector3(t3.x - 1.32, 0.56, t3.z);
      const span = Math.max(1.8, Math.abs(p3.x - p0.x) * 0.42);
      const p1 = new THREE.Vector3(p0.x + span, 0.56, p0.z);
      const p2 = new THREE.Vector3(p3.x - span, 0.56, p3.z);
      const curve = new THREE.CubicBezierCurve3(p0, p1, p2, p3);

      const group = new THREE.Group();
      const isSelected = state.selectedEdgeId === e.id;
      const isErr = e.status === "error" || src.status === "failed" || tgt.status === "blocked";

      const bedGeo = new THREE.TubeGeometry(curve, 32, 0.22, 6, false);
      const bedMat = new THREE.MeshStandardMaterial({
        color: isSelected ? 0x164e63 : 0x1b2433,
        metalness: 0.78,
        roughness: 0.45,
      });
      const bedMesh = new THREE.Mesh(bedGeo, bedMat);
      bedMesh.scale.set(1, 0.35, 1);
      bedMesh.position.y = 0.36;
      bedMesh.receiveShadow = true;
      bedMesh.castShadow = true;
      bedMesh.userData = { kind: "edge", edgeId: e.id };
      group.add(bedMesh);

      const railGeo = new THREE.TubeGeometry(curve, 32, 0.055, 6, false);
      const baseRailCol = isErr ? 0xef4444 : isSelected ? 0x67e8f9 : e.last_rows > 0 ? 0x22d3ee : 0x3b4d68;
      const baseRailIntensity = isSelected ? 2.2 : e.last_rows > 0 ? 1.2 : 0.25;
      const railMat = new THREE.MeshStandardMaterial({
        color: baseRailCol,
        emissive: baseRailCol,
        emissiveIntensity: baseRailIntensity,
      });
      const railMesh = new THREE.Mesh(railGeo, railMat);
      railMesh.userData = { kind: "edge", edgeId: e.id };
      group.add(railMesh);

      for (const frac of [0.25, 0.5, 0.75]) {
        const pt = curve.getPoint(frac);
        const tan = curve.getTangent(frac);
        const pylon = new THREE.Mesh(this._sharedPylonGeo, this._sharedPylonMat);
        pylon.position.set(pt.x, 0.27, pt.z);
        pylon.rotation.y = Math.atan2(tan.x, tan.z);
        pylon.castShadow = true;
        group.add(pylon);
      }

      const pktCount = isErr ? 0 : Math.max(2, Math.min(8, Math.ceil(Math.log10((e.last_rows || 10) + 10) * 2.0)));
      const packets = [];
      for (let i = 0; i < pktCount; i++) {
        const crateMat = new THREE.MeshStandardMaterial({
          color: 0x67e8f9,
          emissive: 0x22d3ee,
          emissiveIntensity: 1.6,
          metalness: 0.3,
          roughness: 0.25,
        });
        const crate = new THREE.Mesh(this._sharedCrateGeo, crateMat);
        crate.castShadow = true;
        crate.userData = { kind: "edge", edgeId: e.id };
        group.add(crate);
        packets.push({ mesh: crate, phase: i / pktCount });
      }

      this.conveyorsGroup.add(group);
      this.edgeEntries.set(e.id, {
        group, curve, railMat, packets, rows: e.last_rows || 0, isErr, isSelected, baseRailCol, baseRailIntensity,
      });
    }
  }

  async _syncDrones() {
    const THREE = this.THREE;
    const active = new Set(state.agents.map((a) => a.agent_id));
    for (const [aid, entry] of this.droneEntries.entries()) {
      if (!active.has(aid)) {
        this.dronesGroup.remove(entry.group);
        this._disposeGroup(entry.group, { disposeGeometries: false });
        entry.labelEl?.remove();
        this.droneEntries.delete(aid);
      }
    }

    for (let idx = 0; idx < state.agents.length; idx++) {
      const ag = state.agents[idx];
      let entry = this.droneEntries.get(ag.agent_id);
      if (!entry) {
        const model = await loadGLBModel(MODEL_URLS.agent);
        if (!state.agents.some((a) => a.agent_id === ag.agent_id)) {
          this._disposeGroup(model, { disposeGeometries: false });
          continue;
        }
        const group = new THREE.Group();
        group.userData = { kind: "agent", agentId: ag.agent_id };
        let rotor = null;
        let core = null;
        model.traverse((obj) => {
          obj.userData = { kind: "agent", agentId: ag.agent_id };
          if (obj.name === "part_rotor" && !rotor) rotor = obj;
          if (obj.isMesh && (obj.name === "part_core" || obj.parent?.name === "part_core")) core = obj;
        });
        group.add(model);

        const col = ag.agent_id === "GREMLIN-05" ? 0xfb923c : 0xa78bfa;
        const beamMat = new THREE.MeshBasicMaterial({
          color: col,
          transparent: true,
          opacity: 0.14,
          side: THREE.DoubleSide,
          depthWrite: false,
        });
        const beam = new THREE.Mesh(this._sharedBeamGeo, beamMat);
        beam.position.y = -1.5;
        group.add(beam);

        const labelEl = document.createElement("div");
        labelEl.className = "label3d label3d-drone";
        this.labelLayer.appendChild(labelEl);

        const p0 = nodeTo3D(ag.x || 350 + idx * 220, ag.y || 140);
        group.position.set(p0.x, 3.6, p0.z);
        this.dronesGroup.add(group);

        entry = { group, rotor, core, beam, beamMat, labelEl, idx };
        this.droneEntries.set(ag.agent_id, entry);
      }

      const colHex = ag.agent_id === "GREMLIN-05" ? "#fb923c" : ag.autopilot ? "#10b981" : "#a78bfa";
      entry.labelEl.innerHTML = `<span style="color:${colHex}">◈ ${esc(ag.name)}</span>${ag.autopilot ? " <b>AUTO</b>" : ""}`;
    }
  }

  // ---- INTERACTION & RAYCASTING ----

  _setMouseNDC(e) {
    const rect = this.renderer.domElement.getBoundingClientRect();
    if (!rect.width || !rect.height) return false;
    this.mouseNDC.x = ((e.clientX - rect.left) / rect.width) * 2 - 1;
    this.mouseNDC.y = -((e.clientY - rect.top) / rect.height) * 2 + 1;
    return true;
  }

  _floorPoint(e) {
    if (!this._setMouseNDC(e)) return null;
    this.raycaster.setFromCamera(this.mouseNDC, this.camera);
    const out = new this.THREE.Vector3();
    return this.raycaster.ray.intersectPlane(this.floorPlane, out) ? out : null;
  }

  _pickObject(e) {
    if (!this._setMouseNDC(e)) return null;
    this.raycaster.setFromCamera(this.mouseNDC, this.camera);
    const hits = this.raycaster.intersectObjects(
      [this.machinesGroup, this.conveyorsGroup, ...(state.showDrones ? [this.dronesGroup] : [])],
      true
    );
    for (const h of hits) {
      let o = h.object;
      while (o && !o.userData?.kind) o = o.parent;
      if (o?.userData?.kind) return { ...o.userData, point: h.point };
    }
    return null;
  }

  _updateWirePreview(targetVec) {
    const THREE = this.THREE;
    const src = state.nodes.find((n) => n.id === this.wireSourceId);
    if (!src || !targetVec) return;
    const s3 = nodeTo3D(src.x, src.y);
    const p0 = new THREE.Vector3(s3.x + 1.32, 0.56, s3.z);
    const p3 = new THREE.Vector3(targetVec.x, 0.56, targetVec.z);
    const span = Math.max(1.5, Math.abs(p3.x - p0.x) * 0.42);
    const curve = new THREE.CubicBezierCurve3(
      p0,
      new THREE.Vector3(p0.x + span, 0.56, p0.z),
      new THREE.Vector3(p3.x - span, 0.56, p3.z),
      p3
    );
    this._clearWirePreview();
    const geom = new THREE.TubeGeometry(curve, 24, 0.08, 6, false);
    const mat = new THREE.MeshBasicMaterial({ color: 0xf59e0b, transparent: true, opacity: 0.85 });
    this.wirePreviewLine = new THREE.Mesh(geom, mat);
    this.fxGroup.add(this.wirePreviewLine);
  }

  _clearWirePreview() {
    if (this.wirePreviewLine) {
      this.fxGroup.remove(this.wirePreviewLine);
      this.wirePreviewLine.geometry.dispose();
      this.wirePreviewLine.material.dispose();
      this.wirePreviewLine = null;
    }
  }

  _bindEvents() {
    const dom = this.renderer.domElement;
    window.addEventListener("resize", () => this.resize());

    dom.addEventListener("contextmenu", (e) => e.preventDefault());

    dom.addEventListener("mousedown", (e) => {
      if (e.button === 2 || e.button === 1) {
        // Right-click exits build/wire mode if plain click, or orbits camera on drag
        this.dragState = { kind: "orbit", sx: e.clientX, sy: e.clientY, yaw: this.yaw, pitch: this.pitch, moved: false };
        return;
      }

      // 1. Build Ghost Stamp Mode
      if (this.buildMode) {
        const fp = this._floorPoint(e);
        if (fp) {
          const sx = snapFloor(fp.x);
          const sz = snapFloor(fp.z);
          const p2 = worldToNode2D(sx, sz);
          const ntype = this.buildMode;
          if (!e.shiftKey) this.setBuildMode(null); // Hold Shift to stamp multiple Factorio-style!
          this.cb.onDropNewNode?.(ntype, p2.x, p2.y);
        }
        return;
      }

      const hit = this._pickObject(e);

      // 2. Wire Mode, active wireSourceId, or clicking Output Port socket
      if (this.wireMode || this.wireSourceId || (hit?.kind === "port" && hit.side === "out")) {
        if (hit && (hit.kind === "node" || hit.kind === "port")) {
          if (!this.wireSourceId) {
            this.wireSourceId = hit.nodeId;
            this.syncGraph();
            this.cb.onWireStatus?.(`Wiring from ${state.nodes.find((n) => n.id === hit.nodeId)?.name || "node"} — select the destination`);
          } else if (hit.nodeId !== this.wireSourceId) {
            const srcId = this.wireSourceId;
            this.wireSourceId = null;
            this._clearWirePreview();
            if (!e.shiftKey) this.setWireMode(false);
            else this.cb.onModeChanged?.({ buildMode: this.buildMode, wireMode: this.wireMode });
            this.cb.onConnectNodes?.(srcId, hit.nodeId);
          }
          return;
        }
      }

      // 3. Drone click
      if (hit?.kind === "agent") {
        this.cb.onSelectAgent?.(hit.agentId);
        return;
      }

      // 4. Node select & 3D floor drag
      if (hit && (hit.kind === "node" || hit.kind === "port")) {
        const entry = this.nodeEntries.get(hit.nodeId);
        if (!entry) return;
        const fp = this._floorPoint(e);
        this.dragState = {
          kind: "node",
          nodeId: hit.nodeId,
          sx: e.clientX,
          sy: e.clientY,
          offsetX: fp ? entry.group.position.x - fp.x : 0,
          offsetZ: fp ? entry.group.position.z - fp.z : 0,
          moved: false,
        };
        this.cb.onSelectNode?.(hit.nodeId);
        return;
      }

      // 5. Conveyor belt click -> Wire Tap!
      if (hit?.kind === "edge") {
        this.cb.onSelectEdge?.(hit.edgeId);
        return;
      }

      // 6. Empty floor pan
      const fp = this._floorPoint(e);
      this.dragState = { kind: "pan", sx: e.clientX, sy: e.clientY, startTarget: this.target.clone(), startFloor: fp, moved: false };
    });

    window.addEventListener("mousemove", (e) => {
      if (state.activeView !== "factory" || !state.viewMode3D) return;
      if (this.buildMode && this.ghostGroup) {
        const fp = this._floorPoint(e);
        if (fp) {
          this.ghostGroup.visible = true;
          this.ghostGroup.position.set(snapFloor(fp.x), 0, snapFloor(fp.z));
        }
        return;
      }

      if (this.wireSourceId) {
        const fp = this._floorPoint(e);
        if (fp) this._updateWirePreview(fp);
      }

      if (!this.dragState) return;
      const dx = e.clientX - this.dragState.sx;
      const dy = e.clientY - this.dragState.sy;
      if (Math.hypot(dx, dy) > 4) this.dragState.moved = true;

      if (this.dragState.kind === "orbit") {
        this.yaw = this.dragState.yaw - dx * 0.007;
        this.pitch = Math.max(0.24, Math.min(1.5, this.dragState.pitch + dy * 0.006));
        this._applyCamera();
      } else if (this.dragState.kind === "pan") {
        const panScale = this.distance * 0.0014;
        const right = new this.THREE.Vector3(Math.cos(this.yaw), 0, -Math.sin(this.yaw));
        const fwd = new this.THREE.Vector3(-Math.sin(this.yaw), 0, -Math.cos(this.yaw));
        this.target.copy(this.dragState.startTarget)
          .addScaledVector(right, -dx * panScale)
          .addScaledVector(fwd, dy * panScale);
        this._applyCamera();
      } else if (this.dragState.kind === "node") {
        const fp = this._floorPoint(e);
        const entry = this.nodeEntries.get(this.dragState.nodeId);
        if (fp && entry) {
          const nx = snapFloor(fp.x + this.dragState.offsetX);
          const nz = snapFloor(fp.z + this.dragState.offsetZ);
          if (Math.abs(nx - entry.group.position.x) > 0.01 || Math.abs(nz - entry.group.position.z) > 0.01) {
            entry.group.position.set(nx, 0, nz);
            const node = state.nodes.find((n) => n.id === this.dragState.nodeId);
            if (node) {
              const p2 = worldToNode2D(nx, nz);
              node.x = p2.x;
              node.y = p2.y;
            }
            this.dragState.moved = true;
            this._syncEdges();
          }
        }
      }
    });

    window.addEventListener("mouseup", () => {
      if (!this.dragState) return;
      const d = this.dragState;
      this.dragState = null;

      if (d.kind === "orbit" && !d.moved) {
        // Plain right-click cancels active build or wire mode
        if (this.buildMode) this.setBuildMode(null);
        if (this.wireMode || this.wireSourceId) this.setWireMode(false);
      } else if (d.kind === "pan" && !d.moved) {
        this.cb.onClearSelection?.();
      } else if (d.kind === "node" && d.moved) {
        const node = state.nodes.find((n) => n.id === d.nodeId);
        if (node) this.cb.onMoveNode?.(node.id, node.x, node.y);
      }
    });

    dom.addEventListener("wheel", (e) => {
      e.preventDefault();
      this.zoomBy(e.deltaY < 0 ? 1.12 : 0.89);
    }, { passive: false });

    // Drag & drop machine palette cards OR real CSV/JSON/SQLite files straight onto the 3D floor!
    const dropHost = this.container.parentElement || this.container;
    dom.addEventListener("dragover", (e) => {
      e.preventDefault();
      dropHost.classList.add("file-drop-hot");
    });
    dom.addEventListener("dragleave", () => {
      dropHost.classList.remove("file-drop-hot");
    });
    dom.addEventListener("drop", (e) => {
      e.preventDefault();
      dropHost.classList.remove("file-drop-hot");
      const fp = this._floorPoint(e) || new this.THREE.Vector3(0, 0, 0);
      const p2 = worldToNode2D(snapFloor(fp.x), snapFloor(fp.z));

      if (e.dataTransfer?.files?.length) {
        this.cb.onDropRealFiles?.(Array.from(e.dataTransfer.files), p2.x, p2.y);
        return;
      }
      const ntype = e.dataTransfer?.getData("text/pg-node-type");
      if (ntype) {
        this.cb.onDropNewNode?.(ntype, p2.x, p2.y);
      }
    });

    // WASD / Q / E smooth camera navigation when not typing
    window.addEventListener("keydown", (e) => {
      if (["INPUT", "TEXTAREA", "SELECT"].includes(document.activeElement?.tagName)) return;
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      if (state.activeView !== "factory" || !state.viewMode3D) return;
      this.keysDown.add(e.key.toLowerCase());
      if (e.key === "Escape") {
        if (this.buildMode) this.setBuildMode(null);
        if (this.wireMode || this.wireSourceId) this.setWireMode(false);
      }
    });
    window.addEventListener("keyup", (e) => this.keysDown.delete(e.key.toLowerCase()));
    window.addEventListener("blur", () => this.keysDown.clear());
  }

  // ---- 60FPS ANIMATION LOOP ----

  _startLoop() {
    const tick = (now) => {
      const dt = Math.min(0.05, (now - this._lastFrame) * 0.001);
      this._lastFrame = now;
      this._t += dt;

      if (state.activeView === "factory" && state.viewMode3D) {
        this._updateCameraKeys(dt);
        this._animateMachines(dt);
        this._animateConveyors(dt);
        this._animateDrones(dt);
        this._projectLabels();

        if (this.composer) this.composer.render();
        else this.renderer.render(this.scene, this.camera);
      }
      this._raf = requestAnimationFrame(tick);
    };
    this._raf = requestAnimationFrame(tick);
  }

  _updateCameraKeys(dt) {
    if (!this.keysDown.size) return;
    const speed = this.distance * 0.55 * dt;
    const right = new this.THREE.Vector3(Math.cos(this.yaw), 0, -Math.sin(this.yaw));
    const fwd = new this.THREE.Vector3(-Math.sin(this.yaw), 0, -Math.cos(this.yaw));
    let dirty = false;
    if (this.keysDown.has("w") || this.keysDown.has("arrowup")) { this.target.addScaledVector(fwd, speed); dirty = true; }
    if (this.keysDown.has("s") || this.keysDown.has("arrowdown")) { this.target.addScaledVector(fwd, -speed); dirty = true; }
    if (this.keysDown.has("d") || this.keysDown.has("arrowright")) { this.target.addScaledVector(right, speed); dirty = true; }
    if (this.keysDown.has("a") || this.keysDown.has("arrowleft")) { this.target.addScaledVector(right, -speed); dirty = true; }
    if (this.keysDown.has("q")) { this.yaw += 1.2 * dt; dirty = true; }
    if (this.keysDown.has("e")) { this.yaw -= 1.2 * dt; dirty = true; }
    if (dirty) this._applyCamera();
  }

  _animateMachines(dt) {
    for (const n of state.nodes) {
      const entry = this.nodeEntries.get(n.id);
      if (!entry) continue;
      const isRunning = n.status === "running" || state.runningNodes.has(n.id);
      const isFault = n.status === "failed" || n.status === "blocked";

      // Placement stamp-down spring bounce
      if (entry.stampAnim > 0.001) {
        entry.stampAnim = Math.max(0, entry.stampAnim - dt * 4.0);
        entry.model.position.y = Math.sin(entry.stampAnim * Math.PI) * 0.55;
      }

      // Spin mechanical rotors/gears proportional to activity
      if (entry.rotor) {
        const rpm = isRunning ? 5.5 : isFault ? 0.0 : n.last_row_count > 0 ? 1.35 : 0.25;
        entry.rotor.rotation.y += rpm * dt;
      }

      // Pulse emissive plasma cores
      const pulse = isRunning
        ? 1.8 + Math.sin(this._t * 10) * 0.9
        : isFault
        ? 1.5 + Math.sin(this._t * 14) * 1.1
        : 1.45 + Math.sin(this._t * 2.2) * 0.25;
      for (const c of entry.cores) {
        if (c.material) {
          c.material.emissiveIntensity = pulse;
          if (isFault) {
            c.material.emissive.setHex(0xef4444);
          } else if (c.userData?.baseEmissive !== undefined) {
            c.material.emissive.setHex(c.userData.baseEmissive);
          }
        }
      }
    }
  }

  _animateConveyors(dt) {
    const now = Date.now();
    this.conveyorsGroup.visible = true;
    for (const [edgeId, entry] of this.edgeEntries.entries()) {
      const pulseAt = state.activeEdgePulses.get(edgeId) || 0;
      const pulsing = now - pulseAt < 2600;
      const speed = pulsing ? 0.58 : 0.16 + Math.min(0.24, entry.rows / 1000);

      if (entry.railMat && !entry.isErr) {
        entry.railMat.emissive.setHex(pulsing ? 0xf59e0b : entry.baseRailCol);
        entry.railMat.emissiveIntensity = pulsing ? 2.4 : entry.baseRailIntensity;
      }

      for (const p of entry.packets) {
        p.mesh.visible = state.showPackets;
        if (!state.showPackets) continue;
        p.phase = (p.phase + dt * speed) % 1;
        const pos = entry.curve.getPoint(p.phase);
        const tan = entry.curve.getTangent(p.phase);
        p.mesh.position.set(pos.x, pos.y + 0.14, pos.z);
        p.mesh.rotation.y = Math.atan2(tan.x, tan.z);
        p.mesh.material.emissive.setHex(pulsing ? 0xf59e0b : 0x22d3ee);
        p.mesh.material.color.setHex(pulsing ? 0xfbbf24 : 0x67e8f9);
      }
    }
  }

  _animateDrones(dt) {
    this.dronesGroup.visible = state.showDrones;
    for (const ag of state.agents) {
      const entry = this.droneEntries.get(ag.agent_id);
      if (!entry) continue;
      entry.labelEl.style.display = state.showDrones ? "" : "none";
      if (!state.showDrones) continue;

      const idx = entry.idx;
      const targetNode = ag.target_node_id ? state.nodes.find((n) => n.id === ag.target_node_id) : null;
      const base = targetNode ? nodeTo3D(targetNode.x, targetNode.y) : nodeTo3D(ag.x || 400 + idx * 240, ag.y || 140);
      const tx = base.x + Math.cos(this._t * (0.65 + idx * 0.11) + idx * 1.5) * 1.4;
      const tz = base.z + Math.sin(this._t * (0.75 + idx * 0.09) + idx * 1.8) * 1.2;
      const ty = 3.55 + Math.sin(this._t * 2.1 + idx) * 0.22;

      const prevX = entry.group.position.x;
      const prevZ = entry.group.position.z;
      entry.group.position.x += (tx - prevX) * Math.min(1, dt * 3.0);
      entry.group.position.z += (tz - prevZ) * Math.min(1, dt * 3.0);
      entry.group.position.y += (ty - entry.group.position.y) * Math.min(1, dt * 4.0);

      // Bank slightly into velocity
      entry.group.rotation.z = -(entry.group.position.x - prevX) * 1.8;
      entry.group.rotation.x = (entry.group.position.z - prevZ) * 1.8;

      if (entry.rotor) entry.rotor.rotation.y += 14.0 * dt;
      if (entry.beam) {
        entry.beam.visible = Boolean(targetNode) || ag.status === "analyzing" || ag.status === "patching";
        entry.beamMat.opacity = 0.12 + 0.08 * Math.sin(this._t * 6 + idx);
      }
    }
  }

  _projectLabels() {
    const w = this.container.clientWidth;
    const h = this.container.clientHeight;
    const v = new this.THREE.Vector3();

    for (const [nid, entry] of this.nodeEntries.entries()) {
      v.set(entry.group.position.x, 2.75, entry.group.position.z);
      v.project(this.camera);
      if (v.z > 1) {
        entry.labelEl.style.display = "none";
      } else {
        entry.labelEl.style.display = "";
        const sx = (v.x * 0.5 + 0.5) * w;
        const sy = (-v.y * 0.5 + 0.5) * h;
        entry.labelEl.style.transform = `translate(-50%, -100%) translate(${sx.toFixed(1)}px, ${sy.toFixed(1)}px)`;
      }
    }

    if (state.showDrones) {
      for (const [, entry] of this.droneEntries.entries()) {
        v.set(entry.group.position.x, entry.group.position.y + 0.65, entry.group.position.z);
        v.project(this.camera);
        if (v.z > 1) {
          entry.labelEl.style.display = "none";
        } else {
          entry.labelEl.style.display = "";
          const sx = (v.x * 0.5 + 0.5) * w;
          const sy = (-v.y * 0.5 + 0.5) * h;
          entry.labelEl.style.transform = `translate(-50%, -100%) translate(${sx.toFixed(1)}px, ${sy.toFixed(1)}px)`;
        }
      }
    }
  }
}
