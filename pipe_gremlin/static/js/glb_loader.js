// Zero-dependency Binary glTF 2.0 (.glb) Loader for Three.js 0.180+
// Loads both Blender-exported .glb assets and Pipe Gremlin compiled .glb industrial models.

const modelCache = new Map();

const COMP_TYPE_ARRAY = {
  5120: Int8Array,
  5121: Uint8Array,
  5122: Int16Array,
  5123: Uint16Array,
  5125: Uint32Array,
  5126: Float32Array,
};

const TYPE_NUM_COMPS = {
  SCALAR: 1,
  VEC2: 2,
  VEC3: 3,
  VEC4: 4,
  MAT4: 16,
};

function readAccessor(gltf, binBuffer, accIdx) {
  const acc = gltf.accessors[accIdx];
  const bv = gltf.bufferViews[acc.bufferView];
  const TypedArr = COMP_TYPE_ARRAY[acc.componentType];
  const numComps = TYPE_NUM_COMPS[acc.type];
  const byteOffset = (bv.byteOffset || 0) + (acc.byteOffset || 0);
  const count = acc.count * numComps;

  if (bv.byteStride && bv.byteStride !== TypedArr.BYTES_PER_ELEMENT * numComps) {
    // Handle interleaved vertex buffers (common in Blender exports)
    const out = new TypedArr(count);
    const dv = new DataView(binBuffer, bv.byteOffset || 0, bv.byteLength);
    const base = acc.byteOffset || 0;
    const elemSize = TypedArr.BYTES_PER_ELEMENT;
    for (let i = 0; i < acc.count; i++) {
      const rowOff = base + i * bv.byteStride;
      for (let c = 0; c < numComps; c++) {
        const off = rowOff + c * elemSize;
        if (acc.componentType === 5126) out[i * numComps + c] = dv.getFloat32(off, true);
        else if (acc.componentType === 5120) out[i * numComps + c] = dv.getInt8(off);
        else if (acc.componentType === 5121) out[i * numComps + c] = dv.getUint8(off);
        else if (acc.componentType === 5122) out[i * numComps + c] = dv.getInt16(off, true);
        else if (acc.componentType === 5123) out[i * numComps + c] = dv.getUint16(off, true);
        else if (acc.componentType === 5125) out[i * numComps + c] = dv.getUint32(off, true);
      }
    }
    return { array: out, itemSize: numComps };
  }

  const slice = binBuffer.slice(byteOffset, byteOffset + count * TypedArr.BYTES_PER_ELEMENT);
  return { array: new TypedArr(slice), itemSize: numComps };
}

function buildMaterial(THREE, matDef) {
  if (!matDef) {
    return new THREE.MeshStandardMaterial({ color: 0x3b485c, metalness: 0.7, roughness: 0.4 });
  }
  const pbr = matDef.pbrMetallicRoughness || {};
  const bc = pbr.baseColorFactor || [0.8, 0.8, 0.8, 1.0];
  const em = matDef.emissiveFactor || [0, 0, 0];
  const hasEmissive = em[0] > 0.01 || em[1] > 0.01 || em[2] > 0.01;

  const mat = new THREE.MeshStandardMaterial({
    name: matDef.name || "",
    color: new THREE.Color(bc[0], bc[1], bc[2]),
    metalness: pbr.metallicFactor !== undefined ? pbr.metallicFactor : 0.7,
    roughness: pbr.roughnessFactor !== undefined ? pbr.roughnessFactor : 0.4,
    emissive: new THREE.Color(em[0], em[1], em[2]),
    emissiveIntensity: hasEmissive ? 1.85 : 0.0,
    transparent: bc[3] < 0.99,
    opacity: bc[3],
  });
  return mat;
}

export async function loadGLBModel(url) {
  const THREE = window.THREE;
  if (!THREE) throw new Error("THREE global not loaded.");
  if (!modelCache.has(url)) {
    const promise = _fetchAndParseGLB(THREE, url).catch((err) => {
      modelCache.delete(url);
      throw err;
    });
    modelCache.set(url, promise);
  }
  const proto = await modelCache.get(url);
  return cloneWithUniqueMaterials(proto);
}

async function _fetchAndParseGLB(THREE, url) {

  const res = await fetch(url);
  if (!res.ok) throw new Error(`Failed to fetch GLB ${url}: HTTP ${res.status}`);
  const arrayBuf = await res.arrayBuffer();
  const dv = new DataView(arrayBuf);

  const magic = dv.getUint32(0, true);
  if (magic !== 0x46546c67) {
    throw new Error(`Invalid GLB header in ${url}`);
  }

  let offset = 12;
  let gltf = null;
  let binBuffer = null;

  while (offset < arrayBuf.byteLength) {
    const chunkLen = dv.getUint32(offset, true);
    const chunkType = dv.getUint32(offset + 4, true);
    const chunkStart = offset + 8;
    if (chunkType === 0x4e4f534a) {
      const jsonText = new TextDecoder("utf-8").decode(new Uint8Array(arrayBuf, chunkStart, chunkLen));
      gltf = JSON.parse(jsonText);
    } else if (chunkType === 0x004e4942) {
      binBuffer = arrayBuf.slice(chunkStart, chunkStart + chunkLen);
    }
    offset = chunkStart + chunkLen;
  }

  if (!gltf || !binBuffer) {
    throw new Error(`Incomplete GLB chunks in ${url}`);
  }

  const materials = (gltf.materials || []).map((m) => buildMaterial(THREE, m));

  function buildNode(nodeIdx) {
    const nd = gltf.nodes[nodeIdx];
    const group = new THREE.Group();
    group.name = nd.name || `node_${nodeIdx}`;

    if (nd.matrix) {
      const m4 = new THREE.Matrix4().fromArray(nd.matrix);
      m4.decompose(group.position, group.quaternion, group.scale);
    } else {
      if (nd.translation) group.position.fromArray(nd.translation);
      if (nd.rotation) group.quaternion.fromArray(nd.rotation);
      if (nd.scale) group.scale.fromArray(nd.scale);
    }

    if (nd.mesh !== undefined) {
      const meshDef = gltf.meshes[nd.mesh];
      for (const prim of meshDef.primitives || []) {
        const geom = new THREE.BufferGeometry();
        if (prim.attributes.POSITION !== undefined) {
          const pos = readAccessor(gltf, binBuffer, prim.attributes.POSITION);
          geom.setAttribute("position", new THREE.BufferAttribute(pos.array, pos.itemSize));
        }
        if (prim.indices !== undefined) {
          const idx = readAccessor(gltf, binBuffer, prim.indices);
          geom.setIndex(new THREE.BufferAttribute(idx.array, 1));
        }
        if (prim.attributes.NORMAL !== undefined) {
          const nrm = readAccessor(gltf, binBuffer, prim.attributes.NORMAL);
          geom.setAttribute("normal", new THREE.BufferAttribute(nrm.array, nrm.itemSize));
        } else {
          geom.computeVertexNormals();
        }
        const mat = prim.material !== undefined ? materials[prim.material] : buildMaterial(THREE, null);
        const mesh = new THREE.Mesh(geom, mat);
        mesh.name = meshDef.name || "";
        mesh.castShadow = true;
        mesh.receiveShadow = true;
        group.add(mesh);
      }
    }

    for (const childIdx of nd.children || []) {
      group.add(buildNode(childIdx));
    }
    return group;
  }

  const root = new THREE.Group();
  const sceneIdx = gltf.scene ?? 0;
  const sceneDef = gltf.scenes?.[sceneIdx];
  for (const rIdx of sceneDef?.nodes || []) {
    root.add(buildNode(rIdx));
  }

  return root;
}

function cloneWithUniqueMaterials(proto) {
  const cloned = proto.clone(true);
  cloned.traverse((obj) => {
    if (obj.isMesh && obj.material) {
      obj.material = obj.material.clone();
    }
  });
  return cloned;
}
