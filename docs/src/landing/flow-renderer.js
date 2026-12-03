import * as THREE from 'three';
import {diagramLayout} from './runtime-flow';

// The WebGL surfaces and packets use the same ports and coordinate system as
// the accessible vector diagram. Screen-space labels stay legible at both sizes.
function makePlate(w, h, depth) {
  const shape = new THREE.Shape();
  const left = -w / 2, right = w / 2, bottom = -h / 2, top = h / 2, r = 7;
  shape.moveTo(left + r, bottom);
  shape.lineTo(right - r, bottom);
  shape.quadraticCurveTo(right, bottom, right, bottom + r);
  shape.lineTo(right, top - r);
  shape.quadraticCurveTo(right, top, right - r, top);
  shape.lineTo(left + r, top);
  shape.quadraticCurveTo(left, top, left, top - r);
  shape.lineTo(left, bottom + r);
  shape.quadraticCurveTo(left, bottom, left + r, bottom);
  const geometry = new THREE.ExtrudeGeometry(shape, {depth, bevelEnabled: false, curveSegments: 5});
  const points = geometry.attributes.position;
  for (let i = 0; i < points.count; i++) {
    const drop = depth - points.getZ(i);
    points.setXYZ(i, points.getX(i) + drop * .5, points.getY(i) - drop * .8, points.getZ(i));
  }
  geometry.computeVertexNormals();
  return geometry;
}

export function createRenderer(host, initial) {
  const renderer = new THREE.WebGLRenderer({alpha: true, antialias: true, powerPreference: 'low-power'});
  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
  const canvas = renderer.domElement;
  canvas.setAttribute('aria-hidden', 'true');
  host.prepend(canvas);
  const scene = new THREE.Scene();
  const camera = new THREE.OrthographicCamera(0, 700, 362, 0, .1, 120);
  camera.position.z = 85;
  scene.add(new THREE.HemisphereLight(0xe6f6e9, 0x273a32, 1.65));
  const keyLight = new THREE.DirectionalLight(0xfcf2d8, 2.1);
  keyLight.position.set(-2, 4, 5);
  scene.add(keyLight);
  const dot = new THREE.Mesh(new THREE.SphereGeometry(4.3, 16, 12),
    new THREE.MeshBasicMaterial({color: 0xe5ffae}));
  const halo = new THREE.Mesh(new THREE.RingGeometry(5.9, 7.1, 26),
    new THREE.MeshBasicMaterial({color: 0xa2e3a0, transparent: true, opacity: .75}));
  dot.add(halo);
  scene.add(dot);

  const plates = new Map();
  const curves = new Map();
  const reduce = window.matchMedia('(prefers-reduced-motion: reduce)');
  let step = initial, layoutMode, start = performance.now(), frame = 0;
  let visible = true, lost = false;
  function clearPlates() {
    for (const mesh of plates.values()) {
      scene.remove(mesh);
      mesh.geometry.dispose();
      mesh.material.dispose();
    }
    plates.clear();
    curves.clear();
  }
  function rebuild(compact) {
    clearPlates();
    const layout = diagramLayout(compact);
    camera.right = layout.width;
    camera.top = layout.height;
    camera.updateProjectionMatrix();
    for (const [name, node] of Object.entries(layout.nodes)) {
      const mesh = new THREE.Mesh(makePlate(node.w, node.h, name === 'engine' ? 15 : 10),
        new THREE.MeshStandardMaterial({metalness: .22, roughness: .64}));
      mesh.position.set(node.x, layout.height - node.y, 0);
      plates.set(name, mesh);
      scene.add(mesh);
    }
    for (const [name, wire] of Object.entries(layout.wires)) {
      const points = wire.points.map(([x, y]) => new THREE.Vector3(x, layout.height - y, 16));
      const curve = new THREE.CurvePath();
      for (let i = 1; i < points.length; i++) curve.add(new THREE.LineCurve3(points[i - 1], points[i]));
      curves.set(name, curve);
    }
  }
  function requestDraw() {
    if (!frame && visible && !lost && !document.hidden) frame = requestAnimationFrame(draw);
  }
  function draw(now) {
    frame = 0;
    for (const [name, mesh] of plates) {
      mesh.material.color.setHex(name === 'engine' ? 0x335b47 : step.wires[name] ? 0x243f37 : 0x1d2e2b);
    }
    const elapsed = Math.max(0, now - start) / 530;
    const hop = step.hops[Math.floor(elapsed)];
    dot.visible = !!hop && !reduce.matches;
    if (dot.visible) {
      const [port, direction] = hop;
      const progress = elapsed % 1;
      curves.get(port).getPoint(direction === 'out' ? progress : 1 - progress, dot.position);
    }
    renderer.render(scene, camera);
    host.dataset.rendered = 'true';
    if (dot.visible) requestDraw();
  }
  function resize() {
    const {width, height} = host.getBoundingClientRect();
    if (!width || !height) return;
    const compact = width <= 520;
    if (layoutMode !== compact) {layoutMode = compact; rebuild(compact);}
    renderer.setSize(width, height, false);
    requestDraw();
  }
  function onLoss() {
    lost = true;
    cancelAnimationFrame(frame);
    frame = 0;
    delete host.dataset.rendered;
  }
  function onRestore() {lost = false; requestDraw();}
  const observer = new ResizeObserver(resize);
  observer.observe(host);
  const intersection = new IntersectionObserver(([entry]) => {visible = entry.isIntersecting; requestDraw();});
  intersection.observe(host);
  canvas.addEventListener('webglcontextlost', onLoss);
  canvas.addEventListener('webglcontextrestored', onRestore);
  document.addEventListener('visibilitychange', requestDraw);
  reduce.addEventListener('change', requestDraw);
  resize();
  return {
    update(next) {step = next; start = performance.now(); requestDraw();},
    dispose() {
      cancelAnimationFrame(frame);
      observer.disconnect();
      intersection.disconnect();
      document.removeEventListener('visibilitychange', requestDraw);
      reduce.removeEventListener('change', requestDraw);
      canvas.removeEventListener('webglcontextlost', onLoss);
      canvas.removeEventListener('webglcontextrestored', onRestore);
      clearPlates();
      for (const mesh of [dot, halo]) {mesh.geometry.dispose(); mesh.material.dispose();}
      renderer.dispose();
      canvas.remove();
      delete host.dataset.rendered;
    },
  };
}
