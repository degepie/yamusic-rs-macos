#version 330 core

// В yamusic-rs (ветка plus) встроен в программу: src/gui/vibe_gpu.rs, mod glsl приводит его к GLSL 450
// для naga и подставляет юниформы из блока Wave. Запасной — vibe.wgsl.

// Пятно волны: три мягких диска, край из синусов угла, короткие лучи.
// Кадр считает видеокарта. Числа совпадают с запасным путём в vibe.rs.

uniform vec2 uRes;
uniform float uTime;
uniform float uOpacity;
uniform int uCircles;
uniform vec4 uCrop;
uniform vec3 uColor[6];
uniform float uAudio[3];
uniform float uReact[3];

out vec4 fragColor;

const float BASE[3] = float[](0.44, 0.32, 0.23);
const float SEED[3] = float[](0.4, 1.15, 2.05);

float smooth01(float t) {
    t = clamp(t, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

float rim(float angle, float time, float seed) {
    float a = angle + seed;
    return 0.11 * sin(a * 2.0 + time * 0.47)
        + 0.07 * sin(a * 5.0 - time * 0.29 + seed)
        + 0.035 * sin(a * 9.0 + time * 0.18);
}

float lobe(float angle, float n, float time, float speed, float phase) {
    float u = max(cos(angle * n + time * speed + phase), 0.0);
    return u * u * u * u;
}

float streaks(float angle, float time, float seed) {
    return 0.62 * lobe(angle, 3.0, time, 0.27, seed)
        + 0.38 * lobe(angle, 7.0, time, -0.16, seed * 1.8)
        + 0.22 * lobe(angle, 11.0, time, 0.09, 0.6);
}

void disc(
    vec2 p,
    float time,
    float base,
    float seed,
    float audio,
    float like,
    vec3 c0,
    vec3 c1,
    inout vec3 rgb,
    inout float alpha
) {
    float orbit = 0.04 + seed * 0.018;
    float spin = time * (0.2 + seed * 0.05) + seed * 4.0;
    float os = sin(spin);
    float oc = cos(spin);
    float dx = p.x - orbit * oc;
    float dy = p.y - orbit * os * 0.75;
    float dist = length(vec2(dx, dy));
    float angle = atan(dy, dx);
    float radius = base * (1.0 + 0.26 * audio + 0.14 * like) * (1.0 + rim(angle, time, seed));
    float soft = 0.11 + base * 0.12;
    float body = smooth01((radius - dist) / soft);
    float tail = streaks(angle, time, seed) * smooth01((radius * 1.55 - dist) / (soft * 2.4));
    float cover = clamp(body + tail * (1.0 - body) * 0.8, 0.0, 1.0);
    if (cover <= 0.0) {
        return;
    }
    float mix_t = smooth01((dy / base + 0.35) * 0.7);
    float sheen = body * (1.0 - body) * (0.25 + audio);
    float flash = like * body * 0.55;
    vec3 tint = clamp(mix(c0, c1, mix_t) + sheen, 0.0, 1.0);
    tint += (1.0 - tint) * flash;
    rgb = rgb * (1.0 - cover) + tint * cover;
    alpha += cover * (1.0 - alpha);
}

void main() {
    float col = gl_FragCoord.x - 0.5;
    float row = uRes.y - gl_FragCoord.y - 0.5;
    vec2 p = gl_FragCoord.xy / uRes * 2.0 - 1.0;
    if (col < uCrop.x || row < uCrop.y || col >= uCrop.z || row >= uCrop.w || dot(p, p) > 1.7) {
        fragColor = vec4(0.0);
        return;
    }

    vec3 rgb = vec3(0.0);
    float alpha = 0.0;
    for (int i = 0; i < 3; i++) {
        if (i >= uCircles) {
            break;
        }
        disc(p, uTime, BASE[i], SEED[i], uAudio[i], uReact[i], uColor[i], uColor[i + 3], rgb, alpha);
    }

    float a = min(alpha, 1.0) * uOpacity;
    float alpha8 = floor(a * 255.0 + 0.5);
    if (alpha8 < 3.0) {
        fragColor = vec4(0.0);
        return;
    }
    vec3 bytes = floor(clamp(rgb, 0.0, 1.0) * a * 255.0 + 0.5);
    fragColor = vec4(bytes, alpha8) / 255.0;
}
