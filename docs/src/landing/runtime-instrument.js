// Product-style cutaway of the weather Quickstart. Local X follows the chassis;
// the two detachable assemblies are the model provider and the server tool.
import * as T from 'three';
import {RoundedBoxGeometry} from 'three/addons/geometries/RoundedBoxGeometry.js';
import {RoomEnvironment} from 'three/addons/environments/RoomEnvironment.js';

import {period, phases} from './instrument-story.js';

const tau = Math.PI * 2;
const smooth = (x, a, b) => {
    const n = T.MathUtils.clamp((x - a) / (b - a), 0, 1);
    return n * n * (3 - 2 * n);
};
const travel = (x, a, b, c, d) => smooth(x, a, b) - smooth(x, c, d);

function texture(width, height, paint) {
    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    paint(canvas.getContext('2d'), width, height);
    const map = new T.CanvasTexture(canvas);
    map.colorSpace = T.SRGBColorSpace;
    map.anisotropy = 4;
    return map;
}

export function createInstrument(canvas) {
    const renderer = new T.WebGLRenderer({
        canvas,
        antialias: true,
        alpha: true,
        powerPreference: 'low-power',
    });
    renderer.setClearColor(0x101c19, 0);
    renderer.toneMapping = T.ACESFilmicToneMapping;
    renderer.toneMappingExposure = 1.04;
    const scene = new T.Scene();
    const camera = new T.OrthographicCamera(-4, 4, 2.5, -2.5, 0.1, 80);
    const studio = new RoomEnvironment();
    const pmrem = new T.PMREMGenerator(renderer);
    const environment = pmrem.fromScene(studio, 0.035);
    scene.environment = environment.texture;
    scene.environmentIntensity = 0.94;
    studio.dispose();
    pmrem.dispose();

    const chassis = new T.Group();
    scene.add(chassis);
    const geometries = new Map(),
        materials = new Set(),
        textures = new Set();
    function cached(key, create) {
        if (!geometries.has(key)) geometries.set(key, create());
        return geometries.get(key);
    }
    function surface(color, metalness, roughness, extra = {}) {
        const m = new T.MeshStandardMaterial({color, metalness, roughness, ...extra});
        materials.add(m);
        return m;
    }
    const graphite = surface(0x273532, 0.82, 0.28);
    const steel = surface(0x94a6a1, 0.92, 0.31);
    const edge = surface(0xc3d2ca, 0.9, 0.24);
    const brass = surface(0xb48c4f, 0.86, 0.27);
    const ceramic = surface(0x1d292b, 0.45, 0.34);
    const black = surface(0x0b1315, 0.44, 0.41);
    const green = surface(0x075951, 0.66, 0.22);
    const jade = surface(0x29bf93, 0.51, 0.2, {emissive: 0x00694e, emissiveIntensity: 0.65});
    const light = surface(0xcdffb5, 0.18, 0.2, {emissive: 0x87ffc0, emissiveIntensity: 1.6});
    const glass = new T.MeshPhysicalMaterial({
        color: 0x8cebd2,
        metalness: 0.1,
        roughness: 0.12,
        opacity: 0.26,
        transparent: true,
        depthWrite: false,
        clearcoat: 1,
        side: T.DoubleSide,
    });
    materials.add(glass);
    function group(parent) {
        const g = new T.Group();
        parent.add(g);
        return g;
    }
    function mesh(parent, geometry, material, x, y, z) {
        const m = new T.Mesh(geometry, material);
        m.position.set(x, y, z);
        parent.add(m);
        return m;
    }
    function box(parent, w, h, d, mat, x = 0, y = 0, z = 0, bevel = 0.035) {
        const key = ['box', w, h, d, bevel].join('/');
        const geo = cached(
            key,
            () => new RoundedBoxGeometry(w, h, d, 2, Math.min(w / 3, h / 3, d / 3, bevel)),
        );
        return mesh(parent, geo, mat, x, y, z);
    }
    function tube(parent, radius, height, mat, x, y, z, axis = 'y', sides = 48) {
        const geo = cached(
            'tube/' + [radius, height, sides].join('/'),
            () => new T.CylinderGeometry(radius, radius, height, sides),
        );
        const m = mesh(parent, geo, mat, x, y, z);
        if (axis === 'x') m.rotation.z = Math.PI / 2;
        if (axis === 'z') m.rotation.x = Math.PI / 2;
        return m;
    }
    function ring(parent, radius, gauge, mat, x, y, z, axis = 'y') {
        const geo = cached(
            'ring/' + radius + '/' + gauge,
            () => new T.TorusGeometry(radius, gauge, 8, 64),
        );
        const m = mesh(parent, geo, mat, x, y, z);
        if (axis === 'y') m.rotation.x = -Math.PI / 2;
        if (axis === 'x') m.rotation.y = Math.PI / 2;
        return m;
    }
    function screen(parent, title, sub, w, h, x, y, z, face = 'top', dark = false) {
        const map = texture(768, 192, (ctx, cw, ch) => {
            ctx.fillStyle = dark ? '#142722' : '#d8e1ce';
            ctx.fillRect(0, 0, cw, ch);
            ctx.fillStyle = dark ? '#daf4bf' : '#152b23';
            ctx.textBaseline = 'middle';
            ctx.font = 'bold 83px monospace';
            ctx.fillText(title, 28, 69, 712);
            ctx.font = '36px monospace';
            ctx.fillText(sub, 31, 149, 705);
        });
        textures.add(map);
        const mat = new T.MeshBasicMaterial({map, toneMapped: false});
        materials.add(mat);
        const label = mesh(
            parent,
            cached('label/' + w + '/' + h, () => new T.PlaneGeometry(w, h)),
            mat,
            x,
            y,
            z,
        );
        if (face === 'top') label.rotation.x = -Math.PI / 2;
        return label;
    }

    // Store and engine share a rigid carrier. The open front reveals the run loop.
    box(chassis, 3.95, 0.22, 1.78, graphite, 0, -0.38, 0, 0.12);
    box(chassis, 3.82, 0.095, 1.69, steel, 0, -0.237, 0, 0.06);
    box(chassis, 3.65, 0.11, 1.54, black, 0, -0.14, 0, 0.06);
    const board = group(chassis);
    box(board, 3.45, 0.07, 1.39, green, 0, -0.045, 0);
    for (const z of [-0.77, 0.77]) {
        tube(chassis, 0.049, 3.59, brass, 0, 0.02, z, 'x');
        tube(chassis, 0.033, 3.72, steel, 0, 0.19, z, 'x');
        for (const x of [-1.72, -0.64, 0.64, 1.72]) {
            box(chassis, 0.17, 0.29, 0.13, graphite, x, 0.03, z);
            tube(chassis, 0.055, 0.025, edge, x, 0.185, z, 'y', 6);
        }
    }
    // Gold traces and memory packages, visible when the cover lifts.
    for (let i = 0; i < 6; i++) {
        const x = -1.45 + i * 0.57;
        box(board, 0.34, 0.093, 0.19, ceramic, x, 0.035, 0.48, 0.014);
        for (let j = 0; j < 5; j++)
            box(board, 0.021, 0.035, 0.29, brass, x - 0.125 + j * 0.06, 0.014, 0.48, 0.004);
        box(board, 0.3, 0.012, 0.018, brass, x, 0.003, -0.46 + i * 0.065, 0.002);
    }
    const copper = surface(0xba9f6b, 0.72, 0.4);
    const tracePositions = [];
    for (let side of [-1, 1])
        for (let row = 0; row < 8; row++) {
            const lane = 0.045 * row,
                lead = 0.47 + lane;
            const points = [
                [0.19 + lane, 0.13],
                [lead, 0.13],
                [lead + 0.25, -0.12],
                [1.13 + lane, -0.12],
                [1.3 + lane, -0.29],
            ];
            for (let n = 1; n < points.length; n++) {
                const a = points[n - 1],
                    b = points[n];
                tracePositions.push(
                    side * a[0],
                    -0.004,
                    a[1] - lane * 0.5,
                    side * b[0],
                    -0.004,
                    b[1] - lane * 0.5,
                );
            }
            tube(board, 0.024, 0.011, copper, side * (1.3 + lane), 0.002, -0.29 - lane * 0.5, 'y', 12);
        }
    const traces = new T.BufferGeometry();
    geometries.set('traces', traces);
    traces.setAttribute('position', new T.Float32BufferAttribute(tracePositions, 3));
    const traceInk = new T.LineBasicMaterial({color: 0xcca869});
    materials.add(traceInk);
    board.add(new T.LineSegments(traces, traceInk));
    for (const x of [-1.08, -0.72, 0.83, 1.17]) {
        box(board, 0.21, 0.1, 0.24, black, x, 0.045, -0.37, 0.014);
        for (let j = 0; j < 4; j++)
            box(board, 0.019, 0.042, 0.3, steel, x - 0.072 + j * 0.048, 0.03, -0.37, 0.003);
        box(board, 0.13, 0.08, 0.06, brass, x - 0.1, 0.037, -0.57, 0.008);
        box(board, 0.13, 0.08, 0.06, ceramic, x + 0.08, 0.037, -0.57, 0.008);
    }
    const front = group(chassis);
    front.position.set(0, -0.23, 0.76);
    box(front, 2.94, 0.48, 0.085, graphite, 0, 0.27, 0.09, 0.06);
    box(front, 2.63, 0.28, 0.035, black, 0, 0.27, 0.15, 0.026);
    screen(front, 'RunLoop', 'stonetread-engine', 0.81, 0.2, -0.64, 0.27, 0.172, 'front', true);
    for (let i = 0; i < 11; i++)
        box(front, 0.045, 0.13, 0.013, i < 5 ? jade : steel, 0.27 + i * 0.061, 0.27, 0.173, 0.004);
    for (const x of [-1.35, 1.35]) tube(front, 0.051, 0.022, brass, x, 0.28, 0.15, 'z', 6);
    screen(chassis, 'MemoryStore', 'thread-1', 0.96, 0.17, 0.88, -0.37, 0.899, 'front', true);

    const rotor = group(chassis);
    tube(chassis, 0.53, 0.12, graphite, 0, 0.04, 0);
    tube(chassis, 0.46, 0.09, brass, 0, 0.14, 0);
    ring(chassis, 0.455, 0.022, edge, 0, 0.2, 0);
    tube(rotor, 0.35, 0.11, green, 0, 0.22, 0);
    const jewel = surface(0x4acfa9, 0.65, 0.2, {
        flatShading: true,
        emissive: 0x08604a,
        emissiveIntensity: 0.55,
    });
    const core = mesh(
        rotor,
        cached('gem', () => new T.IcosahedronGeometry(0.25, 0)),
        jewel,
        0,
        0.35,
        0,
    );
    for (let i = 0; i < 12; i++) {
        const a = (i * tau) / 12;
        const vane = box(
            rotor,
            0.075,
            0.095,
            0.145,
            i % 3 === 0 ? brass : steel,
            0.39 * Math.sin(a),
            0.24,
            0.39 * Math.cos(a),
            0.015,
        );
        vane.rotation.y = a + 0.32;
    }

    // The lid travels on the four guide pins, exposing the Engine beneath it.
    const lid = group(chassis);
    box(lid, 2.32, 0.135, 1.57, steel, 0, 0, 0, 0.095);
    box(lid, 2.22, 0.17, 1.5, graphite, 0, 0.115, 0, 0.1);
    screen(lid, 'StoneTread', 'RUNTIME / ENGINE', 1.16, 0.42, -0.24, 0.205, 0.17);
    for (let i = 0; i < 8; i++)
        box(lid, 0.042, 0.018, 0.86, black, 0.47 + i * 0.062, 0.204, -0.02, 0.012);
    for (const x of [-1, 1])
        for (const z of [-0.59, 0.59]) {
            tube(lid, 0.056, 0.027, brass, x, 0.203, z, 'y', 6);
            tube(lid, 0.028, 0.015, black, x, 0.223, z, 'y', 6);
            tube(chassis, 0.027, 0.34, steel, x, 0.13, z);
        }
    box(lid, 0.63, 0.025, 0.035, light, -0.03, -0.068, 0.72, 0.005);

    // Pluggable provider: a glazed, finned processing module at the rear left.
    const provider = group(chassis);
    box(provider, 1.27, 0.17, 1.0, graphite, 0, -0.15, 0, 0.06);
    for (let i = 0; i < 4; i++) {
        box(provider, 1.17, 0.055, 0.93, i === 3 ? brass : steel, 0, -0.035 + i * 0.098, 0, 0.045);
        box(provider, 0.98, 0.065, 0.77, ceramic, 0, 0.015 + i * 0.098, 0);
    }
    box(provider, 1.06, 0.125, 0.82, green, 0, 0.345, 0, 0.065);
    box(provider, 0.98, 0.105, 0.74, glass, 0, 0.435, 0, 0.055);
    screen(provider, 'Provider', 'ScriptedProvider', 0.82, 0.29, 0, 0.494, 0.035, 'top', true);
    for (const x of [-0.43, -0.2, 0.03, 0.26, 0.47]) tube(provider, 0.031, 0.25, brass, x, -0.34, 0.26);
    for (const z of [-0.28, 0.28]) tube(provider, 0.045, 0.35, steel, -0.46, -0.37, z);

    // An actual tool call travels out and its result comes back through this socket.
    const socket = group(chassis);
    socket.position.set(1.51, 0.21, 0);
    tube(socket, 0.5, 0.34, graphite, 0, 0, 0, 'x');
    tube(socket, 0.48, 0.08, edge, 0.2, 0, 0, 'x');
    tube(socket, 0.395, 0.085, black, 0.249, 0, 0, 'x');
    ring(socket, 0.33, 0.026, brass, 0.297, 0, 0, 'x');
    const tool = group(chassis);
    tube(tool, 0.275, 0.78, steel, -0.45, 0, 0, 'x');
    for (const x of [-0.68, -0.55, -0.42]) ring(tool, 0.28, 0.018, brass, x, 0, 0, 'x');
    tube(tool, 0.44, 0.67, green, 0, 0, 0, 'x');
    for (const x of [-0.325, 0.3]) tube(tool, 0.49, 0.088, graphite, x, 0, 0, 'x');
    const collar = group(tool);
    tube(collar, 0.43, 0.17, brass, 0.42, 0, 0, 'x', 12);
    tube(collar, 0.37, 0.09, ceramic, 0.55, 0, 0, 'x');
    const lens = group(collar);
    tube(lens, 0.285, 0.11, jade, 0.62, 0, 0, 'x');
    ring(lens, 0.26, 0.016, brass, 0.681, 0, 0, 'x');
    tube(lens, 0.13, 0.21, steel, 0.48, 0, 0, 'x');
    ring(collar, 0.33, 0.026, edge, 0.609, 0, 0, 'x');
    for (let i = 0; i < 12; i++) {
        const a = (i * tau) / 12;
        const rib = box(
            tool,
            0.45,
            0.038,
            0.045,
            steel,
            0.005,
            0.435 * Math.cos(a),
            0.435 * Math.sin(a),
            0.009,
        );
        rib.rotation.x = a;
    }
    const toolTag = box(tool, 0.58, 0.035, 0.33, ceramic, 0.0, 0.445, 0.01, 0.025);
    screen(toolTag, 'weather', 'Tool', 0.51, 0.23, 0, 0.019, 0, 'top', true);

    const message = group(chassis);
    box(message, 0.91, 0.062, 0.59, edge, 0, 0, 0, 0.04);
    box(message, 0.88, 0.075, 0.57, green, 0, 0.043, 0, 0.035);
    screen(message, 'Message', 'user', 0.68, 0.28, 0, 0.084, 0, 'top', true);

    const reply = group(chassis);
    box(reply, 1.42, 0.07, 0.72, brass, 0, 0, 0, 0.055);
    box(reply, 1.37, 0.055, 0.68, ceramic, 0, 0.044, 0, 0.045);
    screen(reply, 'AG-UI', 'TEXT_MESSAGE_CONTENT', 1.18, 0.36, 0, 0.074, 0, 'top', true);

    const tracks = group(chassis);
    const signalMaterial = new T.MeshBasicMaterial({color: 0xc8ffd1});
    materials.add(signalMaterial);
    const signal = mesh(
        tracks,
        cached('packet', () => new T.SphereGeometry(0.089, 16, 12)),
        signalMaterial,
        0,
        0,
        0,
    );
    const trailGeometry = new T.BufferGeometry();
    const trailArray = new Float32Array(27 * 3);
    trailGeometry.setAttribute('position', new T.BufferAttribute(trailArray, 3));
    const trailMaterial = new T.LineBasicMaterial({color: 0x82eab3, transparent: true, opacity: 0.8});
    materials.add(trailMaterial);
    const trail = new T.Line(trailGeometry, trailMaterial);
    trail.frustumCulled = false;
    tracks.add(trail);
    const start = new T.Vector3(),
        end = new T.Vector3(),
        bow = new T.Vector3(),
        sample = new T.Vector3();
    const enginePoint = new T.Vector3(0, 0.5, 0);
    function signalPath(from, to, amount, height) {
        start.copy(from);
        end.copy(to);
        bow.copy(from).lerp(to, 0.5);
        bow.y += height;
        function point(n, out) {
            return out
                .copy(start)
                .multiplyScalar((1 - n) ** 2)
                .addScaledVector(bow, 2 * n * (1 - n))
                .addScaledVector(end, n * n);
        }
        point(amount, signal.position);
        for (let i = 0; i < 27; i++)
            point(Math.max(0, amount - (26 - i) * 0.011), sample).toArray(trailArray, i * 3);
        trailGeometry.attributes.position.needsUpdate = true;
    }

    const shadowMap = texture(256, 256, (c, w, h) => {
        const grad = c.createRadialGradient(w / 2, h / 2, 0, w / 2, h / 2, w / 2);
        grad.addColorStop(0, 'rgba(1,8,6,.86)');
        grad.addColorStop(0.45, 'rgba(1,8,6,.5)');
        grad.addColorStop(1, 'rgba(1,8,6,0)');
        c.fillStyle = grad;
        c.fillRect(0, 0, w, h);
    });
    textures.add(shadowMap);
    const shadowMat = new T.MeshBasicMaterial({
        map: shadowMap,
        transparent: true,
        depthWrite: false,
        toneMapped: false,
    });
    materials.add(shadowMat);
    const shadow = mesh(
        scene,
        cached('shadow', () => new T.PlaneGeometry(8.4, 4.4)),
        shadowMat,
        0,
        -0.82,
        0,
    );
    shadow.rotation.x = -Math.PI / 2;
    scene.add(new T.HemisphereLight(0xe7f9ec, 0x394d43, 0.9));
    const key = new T.DirectionalLight(0xfff1cf, 3.4);
    key.position.set(-3, 7, 5);
    scene.add(key);
    const rim = new T.DirectionalLight(0x9ee5ec, 3.0);
    rim.position.set(4, 3, -6);
    scene.add(rim);
    const fill = new T.DirectionalLight(0xf1ffe5, 1.1);
    fill.position.set(3, 2, 5);
    scene.add(fill);
    let width = 1,
        height = 1;
    function resize(w, h, dpr = 1) {
        width = w;
        height = h;
        const aspect = w / h,
            vertical = Math.max(4.3, 7.85 / aspect);
        camera.left = (-vertical * aspect) / 2;
        camera.right = -camera.left;
        camera.top = vertical / 2;
        camera.bottom = -camera.top;
        camera.updateProjectionMatrix();
        renderer.setPixelRatio(dpr);
        renderer.setSize(w, h, false);
    }
    const tip = new T.Vector3();
    function render(seconds, turn = 0, tilt = 0) {
        const t = (((seconds % period) + period) % period) / period;
        const opening = travel(t, 0, 0.24, 0.76, 0.995);
        const model = travel(t, 0.105, 0.325, 0.67, 0.875);
        const extension = travel(t, 0.28, 0.51, 0.62, 0.85);
        const incoming = travel(t, 0, 0.12, 0.14, 0.23);
        const outgoing = travel(t, 0.765, 0.865, 0.935, 1);
        lid.position.set(-0.48 * opening, 0.55 + 1.32 * opening, -0.48 * opening);
        lid.rotation.set(-0.16 * opening, 0.12 * opening, 0.1 * opening);
        front.rotation.x = 1.49 * opening;
        front.position.z = 0.76 + 0.15 * opening;
        provider.position.set(-1.37 - 0.68 * model, 0.31 + 0.7 * model, -0.06 - 0.44 * model);
        provider.rotation.y = -0.26 * model;
        tool.position.set(2.18 + 1.02 * extension, 0.22 + 0.18 * extension, 0.025 + 0.2 * extension);
        tool.rotation.x = 0.33 * extension;
        collar.position.x = 0.34 * extension;
        lens.position.x = 0.25 * extension;
        collar.rotation.x = tau * smooth(t, 0.3, 0.68);
        rotor.rotation.y = tau * (t * 2 + smooth(t, 0.18, 0.7));
        core.rotation.z = 0.35 * Math.sin(t * tau);
        light.emissiveIntensity = 0.95 + opening * (1 + 0.65 * Math.sin(t * tau * 5));
        message.position.set(-3.4 + 2.45 * smooth(t, 0, 0.18), 0.54 + 0.24 * incoming, 0.42);
        const msgSize = travel(t, 0, 0.035, 0.14, 0.225);
        message.scale.setScalar(Math.max(0.001, msgSize));
        reply.position.set(0.15 + 1.26 * outgoing, 0.18 + 0.6 * outgoing, 0.3 + 1.15 * outgoing);
        reply.rotation.y = -0.24 * outgoing;
        reply.scale.setScalar(Math.max(0.001, outgoing));
        if (t < 0.19) signalPath(message.position, enginePoint, smooth(t, 0.035, 0.185), 0.36);
        else if (t < 0.3) signalPath(enginePoint, provider.position, smooth(t, 0.19, 0.3), 0.52);
        else if (t < 0.39) signalPath(provider.position, enginePoint, smooth(t, 0.3, 0.39), 0.62);
        else if (t < 0.51) signalPath(enginePoint, tool.position, smooth(t, 0.39, 0.51), 0.54);
        else if (t < 0.62) signalPath(tool.position, enginePoint, smooth(t, 0.51, 0.62), 0.56);
        else if (t < 0.72) signalPath(enginePoint, provider.position, smooth(t, 0.62, 0.72), 0.57);
        else if (t < 0.82) signalPath(provider.position, enginePoint, smooth(t, 0.72, 0.82), 0.5);
        else signalPath(enginePoint, reply.position, smooth(t, 0.82, 0.93), 0.42);
        tracks.visible = t > 0.025 && t < 0.94;
        const angle = 0.46 + 0.41 * Math.sin(t * tau - 0.55) + turn;
        const elevation = 0.49 + 0.16 * Math.sin(t * tau + 0.3) + tilt;
        camera.position.set(
            Math.sin(angle) * 9 * Math.cos(elevation),
            9 * Math.sin(elevation),
            Math.cos(angle) * 9 * Math.cos(elevation),
        );
        camera.lookAt(0.21, 0.55, 0);
        chassis.rotation.z = 0.035 * Math.sin(t * tau);
        chassis.position.y = 0.085 * Math.sin(t * tau - 0.4);
        renderer.render(scene, camera);
        const phase = phases.findLastIndex((p) => t >= p.at);
        const focus = [lid, provider, tool, provider, reply][phase];
        tip.set(0, phase === 2 ? 0.44 : 0.18, 0);
        focus.localToWorld(tip);
        tip.project(camera);
        return {phase, x: ((tip.x + 1) * width) / 2, y: ((1 - tip.y) * height) / 2};
    }
    return {
        resize,
        render,
        dispose() {
            trailGeometry.dispose();
            geometries.forEach((g) => g.dispose());
            materials.forEach((m) => m.dispose());
            textures.forEach((m) => m.dispose());
            environment.dispose();
            renderer.dispose();
        },
    };
}
