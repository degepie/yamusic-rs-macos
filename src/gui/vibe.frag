#version 330 core

// В yamusic-rs (ветка plus) встроен в программу: src/gui/vibe_gpu.rs, mod glsl приводит его к GLSL 450
// для naga, юниформы — поля блока Wave с теми же именами. Запасной путь на процессоре — paint_disc в src/vibe.rs.

// Пятно волны: три перекрытых облака, комковатый край и редкие искры.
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

const float BASE[3] = float[](0.48, 0.44, 0.42);
const float SEED[3] = float[](0.4, 1.15, 2.05);
const vec2 REST[3] = vec2[](vec2(0.05, -0.07), vec2(0.09, 0.04), vec2(-0.08, 0.09));

float smooth01(float t) {
    t = clamp(t, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

float lump(vec2 p, float time, float seed) {
    return sin(p.x * 3.1 + p.y * 2.3 + time * 0.21 + seed)
        + 0.55 * sin(p.x * 5.7 - p.y * 4.1 - time * 0.13 + seed * 2.0)
        + 0.28 * sin(p.x * 9.2 + p.y * 7.4 + time * 0.08 + seed * 0.7);
}

float spike12(float u) {
    float u2 = u * u;
    float u4 = u2 * u2;
    float u8 = u4 * u4;
    return u8 * u4;
}

float spike16(float u) {
    float u2 = u * u;
    float u4 = u2 * u2;
    float u8 = u4 * u4;
    return u8 * u8;
}

float spark(float angle, float time, float seed) {
    float a = angle * 2.3 + time * 0.15 + seed;
    return 0.55 * spike12(max(sin(a), 0.0)) + 0.35 * spike16(max(sin(a * 1.7 + 1.3), 0.0));
}

void disc(
    vec2 p,
    float time,
    float base,
    float seed,
    vec2 rest,
    float audio,
    float like,
    vec3 c0,
    vec3 c1,
    inout vec3 rgb,
    inout float alpha
) {
    float drift = time * 0.05 + seed;
    vec2 center = rest + vec2(0.02 * cos(drift), 0.015 * sin(drift));
    vec2 d = p - center;
    float dist = length(d);
    float n = lump(d * 2.4, time, seed);
    float radius = base * (1.0 + 0.04 * audio + 0.02 * like) * (1.0 + 0.16 * n);
    float soft = 0.20 + base * 0.26;
    float body = smooth01((radius - dist) / soft);
    float reach = radius + 0.06 + 0.18 * audio + 0.08 * like;
    float band = 0.26 + 0.06 * audio;
    float halo = (1.0 - body) * smooth01((reach - dist) / band) * (0.20 + 0.32 * audio + 0.18 * like);
    float ray = spark(atan(d.y, d.x), time, seed) * smooth01((radius + 0.36 - dist) / 0.09) * (0.22 + 0.28 * audio);
    float cover = clamp(body + halo + ray * (1.0 - body), 0.0, 1.0);
    if (cover <= 0.0) {
        return;
    }
    float mix_t = smooth01(d.y * 1.15 + 0.2);
    float sheen = body * (1.0 - body) * (0.18 + 0.35 * audio);
    float flash = like * body * 0.4;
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
        disc(p, uTime, BASE[i], SEED[i], REST[i], uAudio[i], uReact[i], uColor[i], uColor[i + 3], rgb, alpha);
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
