// Пятно «Моей волны»: фрагментный шейдер в диалекте WebGL, встроен в программу
// (src/gui/vibe_gpu.rs, mod glsl приводит его к GLSL 450 для naga). Запасной — vibe.wgsl.
// Шум simplex — по webgl-noise Ashima Arts / Ian McEwan (MIT); tri/triNoise — по мотивам nimitz.

#ifdef GL_ES
precision highp float;
#endif

// Самостоятельный фрагментный шейдер пятна: те же uniform и тот же кадр,
// что у шаблона с тремя кольцами и альфой (vec4-фон, max по альфе).

uniform vec2 vScreenSize;
uniform float vTime;
uniform float vScale;

uniform vec4 vColorBackground;
uniform vec3 vColor[6];
uniform vec3 vRotation[3];
uniform float vAudio[3];
uniform float vReact[3];
uniform vec2 vInteractionPoint;
uniform float vInteraction;

float perm(float x) {
    return mod((x * 34.0 + 1.0) * x, 289.0);
}

float lobe(vec3 cell, vec3 delta) {
    float n_ = 0.142857142857;
    vec3 ns = n_ * vec3(2.0, 0.5, 1.0) - vec3(0.0, 1.0, 0.0);
    float hashed = perm(perm(perm(cell.z) + cell.y) + cell.x);
    float j = hashed - 49.0 * floor(hashed * ns.z * ns.z);
    float x_ = floor(j * ns.z);
    float y_ = floor(j - 7.0 * x_);
    float x = x_ * ns.x + ns.y;
    float y = y_ * ns.x + ns.y;
    float h = 1.0 - abs(x) - abs(y);
    float sh = -step(h, 0.0);
    vec3 grad = vec3(x + (floor(x) * 2.0 + 1.0) * sh, y + (floor(y) * 2.0 + 1.0) * sh, h);
    grad *= 1.79284291400159 - 0.85373472095314 * dot(grad, grad);
    float w = max(0.6 - dot(delta, delta), 0.0);
    w *= w;
    return w * w * dot(grad, delta);
}

float simplex(vec3 p) {
    const float F = 0.3333333;
    const float G = 0.1666667;
    vec3 cell = floor(p + dot(p, vec3(F)));
    vec3 d0 = p - cell + dot(cell, vec3(G));

    float gx = step(d0.y, d0.x);
    float gy = step(d0.z, d0.y);
    float gz = step(d0.x, d0.z);
    vec3 rank = vec3(gx, gy, gz);
    vec3 other = vec3(1.0 - gz, 1.0 - gx, 1.0 - gy);
    vec3 i1 = min(rank, other);
    vec3 i2 = max(rank, other);

    cell = mod(cell, 289.0);
    float sum = lobe(cell, d0);
    sum += lobe(cell + i1, d0 - i1 + G);
    sum += lobe(cell + i2, d0 - i2 + 2.0 * G);
    sum += lobe(cell + vec3(1.0), d0 - 1.0 + 3.0 * G);
    return 42.0 * sum;
}

float fold(float x) {
    return abs(fract(x) - 0.5);
}

float rays(vec3 p, float spd) {
    float z = 0.4;
    float acc = 0.1;
    vec3 lattice = p;
    for (int octave = 0; octave < 5; octave++) {
        vec3 q = lattice * 0.01;
        vec3 drift = vec3(
            fold(q.z + fold(q.y * 20.0)),
            fold(q.z + fold(q.x)),
            fold(q.y + fold(q.x))
        );
        p += drift + vTime * 0.1 * spd;
        lattice *= 4.0;
        z *= 0.9;
        p *= 1.6;
        acc += fold(p.z + fold(0.6 * p.x + 0.1 * fold(p.y))) / z;
    }
    return smoothstep(0.0, 8.0, acc + sin(acc + sin(z) * 2.8) * 2.2);
}

vec2 turn(vec2 p, float ang) {
    float s = sin(ang);
    float c = cos(ang);
    return vec2(p.x * c - p.y * s, p.x * s + p.y * c);
}

float fringe(vec2 p) {
    const float K = 3.1415;
    float ang = atan(p.y, p.x);
    vec2 spun = turn(p, K);
    float ang2 = atan(spun.y, spun.x);
    float seam = (ang2 / K + 1.0) / 2.0 * K;
    float a = rays(vec3(ang / K / 2.0, 0.0, 0.0), 0.1);
    float b = rays(vec3(ang2 / K / 2.0, 0.0, ang2 / K / 2.0), 0.1);
    float v = mix(a, b, smoothstep(0.9, 1.0, sin(seam)));
    v = v * 0.2 + pow(v, 10.0);
    return smoothstep(0.0, v, 0.3) * v;
}

vec4 ring(vec2 uv, float field, float radius, float width, float base, float like, float audio, float offset, vec2 spin, vec3 c0, vec3 c1) {
    float len = length(uv);
    float body = mix(radius, radius + 0.3, field);
    float reach = body + width * 0.5 + base * (1.0 + max(like, audio * 0.6) * 50.0 * base);
    vec2 q = uv * (1.0 - like * 0.5) + spin;
    float qlen = length(q);
    float n = simplex(vec3(q * 1.2 + offset, vTime * 0.5 + offset)) * 0.5 + 0.5;
    float r0 = mix(0.0, 1.0, n);
    float mask = smoothstep(r0 + 0.1 + (sin(vTime + offset) + 1.0), r0, qlen);
    float gap = distance(q, r0 / qlen * q);
    float glow = (0.15 * (1.0 + 1.5 * (-sin(vTime * 2.0 + offset * 0.5) * 0.5)) + 0.3 * max(like, audio)) / (1.0 + gap + gap * 10.0);
    vec3 col = clamp(mix(c0, c1, q.y * 2.0) + glow, 0.0, 1.0);
    float cover = mix(0.0, mask, smoothstep(reach, 0.5, len));
    col += 0.6 * like * (1.0 - smoothstep(0.2, reach * 0.8, len));
    return vec4(col, cover);
}

vec4 over(vec4 dst, vec4 src) {
    dst.rgb = mix(dst.rgb, src.rgb, src.a);
    dst.a = max(src.a, dst.a);
    return dst;
}

void main() {
    vec2 uv = gl_FragCoord.xy / vScreenSize * 2.0 - 1.0;
    vec2 fit = vScreenSize / min(vScreenSize.x, vScreenSize.y) / vScale;
    uv *= fit;

    float field = simplex(vec3(uv * 1.2, vTime * 0.5));
    float spark = fringe(uv * 2.0);
    vec4 img = vColorBackground;

    img = over(img, ring(uv, field, 0.95 - 0.15 * 0.0, 0.8 - 0.2 * 0.0, (1.0 - 0.3 * 0.0) * spark, vReact[0], vAudio[0], 1.57 * 0.0, turn(vRotation[0].xy, vTime * vRotation[0].z), vColor[0], vColor[3]));
    img = over(img, ring(uv, field, 0.95 - 0.15 * 1.0, 0.8 - 0.2 * 1.0, (1.0 - 0.3 * 1.0) * spark, vReact[1], vAudio[1], 1.57 * 1.0, turn(vRotation[1].xy, vTime * vRotation[1].z), vColor[1], vColor[4]));
    img = over(img, ring(uv, field, 0.95 - 0.15 * 2.0, 0.8 - 0.2 * 2.0, (1.0 - 0.3 * 2.0) * spark, vReact[2], vAudio[2], 1.57 * 2.0, turn(vRotation[2].xy, vTime * vRotation[2].z), vColor[2], vColor[5]));

    gl_FragColor = img;
}
