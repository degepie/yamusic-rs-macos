// Живое пятно «Моей волны» на видеокарте: тот же счёт, что `Renderer::render` в src/vibe.rs
// (там и откуда взяты формулы), но шум и искра считаются в каждом пикселе, без сетки и таблицы.
// Состояние воркера (время, цвета, звук, вспышки) по-прежнему ведёт поток src/vibe.rs.

struct Wave {
    // время, прозрачность, число кругов, —
    head: vec4f,
    colors: array<vec4f, 6>,
    audio: vec4f,
    react: vec4f,
    // Сторона холста в пикселях текстуры и сдвиг видимой части: (сторона, x, y, -).
    view: vec4f,
};

@group(0) @binding(0) var<uniform> wave: Wave;

const SCALE: f32 = 0.35;
const PI_GL: f32 = 3.1415;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(p * 2.0 - 1.0, 0.0, 1.0);
}

fn mod289(x: f32) -> f32 {
    return x - 289.0 * floor(x / 289.0);
}

fn permute(x: f32) -> f32 {
    return mod289((x * 34.0 + 1.0) * x);
}

// `smoothstep` GLSL: края могут идти в обратном порядке.
fn sstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// Симплекс-шум Ashima.
fn snoise3(v: vec3f) -> f32 {
    let cx = 0.1666667;
    let cy = 0.3333333;
    let s = (v.x + v.y + v.z) * cy;
    var i = floor(v + s);
    let t = (i.x + i.y + i.z) * cx;
    let x0 = v - i + t;
    let g = vec3f(step(x0.y, x0.x), step(x0.z, x0.y), step(x0.x, x0.z));
    let l = 1.0 - g;
    let i1 = min(g, l.zxy);
    let i2 = max(g, l.zxy);
    var corners = array<vec3f, 4>(x0, x0 - i1 + cx, x0 - i2 + 2.0 * cx, x0 - 1.0 + 3.0 * cx);
    i = vec3f(mod289(i.x), mod289(i.y), mod289(i.z));
    let oz = vec4f(0.0, i1.z, i2.z, 1.0);
    let oy = vec4f(0.0, i1.y, i2.y, 1.0);
    let ox = vec4f(0.0, i1.x, i2.x, 1.0);
    let n = 0.14285715;
    let ns = vec3f(2.0 * n, 0.5 * n - 1.0, n);
    var sum = 0.0;
    for (var k = 0; k < 4; k++) {
        let p = permute(permute(permute(i.z + oz[k]) + i.y + oy[k]) + i.x + ox[k]);
        let j = p - 49.0 * floor(p * ns.z * ns.z);
        let xf = floor(j * ns.z);
        let yf = floor(j - 7.0 * xf);
        let x = xf * ns.x + ns.y;
        let y = yf * ns.x + ns.y;
        let h = 1.0 - abs(x) - abs(y);
        let sh = select(-1.0, 0.0, h > 0.0);
        var grad = vec3f(x + (floor(x) * 2.0 + 1.0) * sh, y + (floor(y) * 2.0 + 1.0) * sh, h);
        grad *= 1.7928429 - 0.85373473 * dot(grad, grad);
        let c = corners[k];
        var m = max(0.6 - dot(c, c), 0.0);
        m = m * m;
        sum += m * m * dot(grad, c);
    }
    return 42.0 * sum;
}

fn tri(x: f32) -> f32 {
    return abs(fract(x) - 0.5);
}

fn tri_noise(start: vec3f, time: f32) -> f32 {
    var p = start;
    var bp = start;
    var z = 0.4;
    var rz = 0.1;
    let shift = time * 0.1 * 0.1;
    for (var n = 0; n < 5; n++) {
        let q = bp * 0.01;
        let dg = vec3f(tri(q.z + tri(q.y * 20.0)), tri(q.z + tri(q.x)), tri(q.y + tri(q.x)));
        p += dg + shift;
        bp *= 4.0;
        z *= 0.9;
        p *= 1.6;
        rz += tri(p.z + tri(0.6 * p.x + 0.1 * tri(p.y))) / z;
    }
    return sstep(0.0, 8.0, rz + sin(rz + sin(z) * 2.8) * 2.2);
}

// Искра в направлении `angle`.
fn spark(angle: f32, time: f32) -> f32 {
    let idx = (angle / PI_GL) / 2.0;
    let s = sin(PI_GL);
    let c = cos(PI_GL);
    let x = cos(angle);
    let y = sin(angle);
    let pa1 = atan2(x * s + y * c, x * c - y * s);
    let idx1 = (pa1 / PI_GL) / 2.0;
    let idx21 = (pa1 / PI_GL + 1.0) / 2.0 * PI_GL;
    var v = tri_noise(vec3f(idx, 0.0, 0.0), time);
    let seam = sstep(0.9, 1.0, sin(idx21));
    if seam > 0.0 {
        v += (tri_noise(vec3f(idx1, 0.0, idx1), time) - v) * seam;
    }
    let v2 = v * v;
    let v8 = v2 * v2 * v2 * v2;
    v = v * 0.2 + v8 * v2;
    return sstep(0.0, max(v, 1e-5), 0.3) * v;
}

@fragment
fn fs(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let time = wave.head.x;
    let opacity = wave.head.y;
    let circles = i32(wave.head.z);
    // Координата сцены: x слева направо, y снизу вверх.
    let ux = ((pos.x + wave.view.y) / wave.view.x * 2.0 - 1.0) / SCALE;
    let uy = -((pos.y + wave.view.z) / wave.view.x * 2.0 - 1.0) / SCALE;
    let len = length(vec2f(ux, uy));
    let sp = spark(atan2(uy, ux), time);
    var rotation = array<vec3f, 3>(vec3f(-0.3, 0.3, 0.2), vec3f(-0.3, -0.3, -0.2), vec3f(-0.3, -0.3, 0.2));

    // Край круга без общего шума: шум добавит не больше 0,3.
    var edge = array<f32, 3>(0.0, 0.0, 0.0);
    var reach = 0.0;
    for (var i = 0; i < circles; i++) {
        let fi = f32(i);
        let react_k = max(wave.react[i], wave.audio[i] * 0.6) * 50.0;
        let base = (1.0 - 0.3 * fi) * sp;
        edge[i] = (0.95 - 0.15 * fi) + (0.8 - 0.2 * fi) * 0.5 + base * (1.0 + react_k * base);
        reach = max(reach, edge[i]);
    }
    if len >= reach + 0.3 {
        return vec4f(0.0);
    }
    let n0 = snoise3(vec3f(ux * 1.2, uy * 1.2, time * 0.5));

    var rgb = vec3f(0.0);
    var alpha = 0.0;
    for (var i = 0; i < circles; i++) {
        let fi = f32(i);
        let outer = edge[i] + 0.3 * n0;
        if len >= outer {
            continue;
        }
        let like = wave.react[i];
        let offset = 1.57 * fi;
        let r = rotation[i];
        let rs = sin(time * r.z);
        let rc = cos(time * r.z);
        let scale = 1.0 - like * 0.5;
        let lx = ux * scale + (r.x * rc - r.y * rs);
        let ly = uy * scale + (r.x * rs + r.y * rc);
        let llen = length(vec2f(lx, ly));
        let r0 = snoise3(vec3f(lx * 1.2 + offset, ly * 1.2 + offset, time * 0.5 + offset)) * 0.5 + 0.5;
        let v0 = sstep(r0 + 0.1 + (sin(time + offset) + 1.0), r0, llen);
        let a = v0 * sstep(outer, 0.5, len);
        if a <= 0.0 {
            continue;
        }
        let strength = max(like, wave.audio[i]);
        let strength_base = 0.15 * (1.0 + 1.5 * (-sin(time * 2.0 + offset * 0.5) * 0.5)) + 0.3 * strength;
        let d0 = abs(llen - r0);
        let glow = strength_base / (1.0 + d0 + d0 * 10.0);
        let flash = 0.6 * like * (1.0 - sstep(0.2, outer * 0.8, len));
        let c1 = wave.colors[i].rgb;
        let dc = wave.colors[i + 3].rgb - c1;
        let col = clamp(c1 + dc * (ly * 2.0) + glow, vec3f(0.0), vec3f(1.0)) + flash;
        rgb += (col - rgb) * a;
        alpha = max(alpha, a);
    }
    let a = min(alpha, 1.0) * opacity;
    // Почти прозрачное процессор тоже не рисует (MIN_ALPHA).
    if a * 255.0 + 0.5 < 3.0 {
        return vec4f(0.0);
    }
    // Текстура без умноженной альфы: Skia берёт её как Unpremul.
    return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), a);
}
