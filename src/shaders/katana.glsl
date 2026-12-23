// A katana under a red moon, with falling petals.
float hash(float n) { return fract(sin(n * 127.1) * 43758.5453); }
float noise(vec2 p) {
    vec2 i = floor(p), f = fract(p); f = f * f * (3.0 - 2.0 * f);
    float a = i.x + i.y * 57.0;
    return mix(mix(hash(a), hash(a + 1.0), f.x), mix(hash(a + 57.0), hash(a + 58.0), f.x), f.y);
}
float fill(float d, float px) { return clamp(0.5 - d / px, 0.0, 1.0); }

void mainImage(out vec4 o, in vec2 f) {
    float px = 1.5 / iResolution.y;
    vec2 p = (f - 0.5 * iResolution.xy) / iResolution.y;
    vec3 col = mix(vec3(0.05, 0.012, 0.02), vec3(0.012, 0.01, 0.018), smoothstep(-0.4, 0.5, p.y));

    // Moon and drifting mist.
    vec2 m = p - vec2(0.24, 0.07);
    float r = length(m);
    float marks = noise(m * 9.0 + 4.0) * 0.6 + noise(m * 21.0) * 0.4;
    col += vec3(0.5, 0.05, 0.06) * exp(-max(r - 0.29, 0.0) * 7.0) * 0.55;
    col = mix(col, vec3(0.82, 0.12, 0.1) * (0.62 + 0.5 * marks), fill(r - 0.29, px));
    float mist = noise(vec2(p.x * 2.2 - iTime * 0.05, p.y * 5.0)) * noise(vec2(p.x * 4.0 + iTime * 0.03, p.y * 9.0 + 3.0));
    col = mix(col, vec3(0.2, 0.05, 0.07), mist * smoothstep(0.12, -0.42, p.y) * 0.95);

    // Blade space: x runs from pommel to tip, gently curved.
    float a = 0.5;
    vec2 k = mat2(cos(a), -sin(a), sin(a), cos(a)) * (p - vec2(-0.02, -0.02));
    k.y -= 0.075 * k.x * k.x - 0.012;
    float tip = 0.62, guard = -0.28;
    float edge = -0.0145 * (1.0 - smoothstep(tip - 0.075, tip, k.x));
    float blade = max(max(k.y - 0.0125, edge - k.y), max(guard - k.x, k.x - tip));
    // Steel: dark flat, wavy temper line, bright edge, and a glint that travels.
    float temper = -0.0045 + 0.0022 * sin(k.x * 58.0) + 0.0014 * sin(k.x * 131.0);
    vec3 steel = mix(vec3(0.78, 0.8, 0.86), vec3(0.27, 0.27, 0.33), smoothstep(temper - 0.0015, temper + 0.0015, k.y));
    steel = mix(steel, vec3(0.55, 0.54, 0.6), smoothstep(0.0045, 0.006, k.y));
    steel *= 0.72 + 0.28 * noise(vec2(k.x * 9.0, 2.0));
    float glint = mod(iTime * 0.22, 1.9) - 0.5;
    steel += vec3(1.0, 0.85, 0.8) * exp(-abs(k.x + k.y * 1.5 - glint) * 38.0);
    col = mix(col, steel, fill(blade, px));
    col += vec3(1.0, 0.25, 0.22) * exp(-abs(blade) * 95.0) * 0.12 * step(guard, k.x);

    // Guard, wrapped grip and cap.
    float grip = max(abs(k.y) - 0.0165, max(k.x - guard, -0.6 - k.x));
    vec2 w = vec2(k.x * 34.0, k.y * 30.0);
    float wrap = min(abs(fract(w.x + w.y) - 0.5), abs(fract(w.x - w.y) - 0.5));
    vec3 cloth = mix(vec3(0.42, 0.045, 0.06), vec3(0.07, 0.05, 0.055), smoothstep(0.12, 0.17, wrap));
    col = mix(col, cloth * (1.15 - 1500.0 * k.y * k.y), fill(grip, px));
    vec3 brass = vec3(0.78, 0.55, 0.26) * (0.55 + 18.0 * abs(k.y + 0.01));
    col = mix(col, brass, fill(max(abs(k.x - guard) - 0.0065, abs(k.y) - 0.047), px));
    col = mix(col, brass, fill(max(abs(k.x + 0.6) - 0.01, abs(k.y) - 0.0185), px));

    // Petals, nearer ones larger.
    for (int i = 0; i < 26; i++) {
        float n = float(i);
        float near = 0.45 + hash(n) * 0.9;
        vec2 at = vec2(fract(hash(n + 9.0) + iTime * 0.022 * near + 0.015 * sin(iTime * 0.9 + n)), fract(hash(n + 31.0) - iTime * 0.038 * near));
        vec2 d = p - (at - 0.5) * vec2(iResolution.x / iResolution.y + 0.1, 1.1);
        float s = iTime * (0.5 + hash(n + 3.0)) + n * 2.0;
        d = mat2(cos(s), -sin(s), sin(s), cos(s)) * d;
        d.y /= 0.35 + 0.45 * abs(sin(s * 0.7 + n));
        float petal = length(d - vec2(0.0, d.x * d.x * 22.0)) - 0.0105 * near;
        col = mix(col, mix(vec3(0.62, 0.14, 0.2), vec3(0.98, 0.6, 0.64), hash(n + 5.0)), fill(petal, px * 1.6) * 0.92);
    }
    col *= 1.0 - 0.32 * dot(p, p);
    o = vec4(col, 1.0);
}
