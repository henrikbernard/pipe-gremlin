// What shiny things reflect: a clear sky, a pale horizon and the ground.
import * as THREE from "three";

export function skyLight(renderer: THREE.WebGLRenderer): THREE.Texture {
  const dome = new THREE.Mesh(
    new THREE.SphereGeometry(10, 32, 24),
    new THREE.ShaderMaterial({
      side: THREE.BackSide,
      vertexShader: "varying vec3 way; void main() { way = position; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0); }",
      fragmentShader: `
        varying vec3 way;
        void main() {
          float y = normalize(way).y;
          vec3 above = mix(vec3(1.25, 1.12, 0.92), vec3(0.42, 0.62, 0.95), smoothstep(0.0, 0.55, y));
          vec3 below = mix(vec3(0.42, 0.36, 0.22), vec3(0.2, 0.17, 0.1), smoothstep(0.0, 0.5, -y));
          gl_FragColor = vec4(mix(below, above, smoothstep(-0.02, 0.05, y)), 1.0);
        }`,
    }),
  );
  const scene = new THREE.Scene();
  scene.add(dome);
  const maker = new THREE.PMREMGenerator(renderer);
  const { texture } = maker.fromScene(scene, 0.03);
  maker.dispose();
  dome.geometry.dispose();
  dome.material.dispose();
  return texture;
}
