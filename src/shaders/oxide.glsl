float hash(vec2 p) {
    vec3 q = fract(vec3(p.x, p.y, p.x) * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}
float noise(vec2 p) {
    vec2 i = floor(p), f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), f.x),
               mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), f.x), f.y);
}
float fbm(vec2 p) {
    float v = 0.0, a = 0.5;
    for (int i = 0; i < 5; i++) {
        v += a * noise(p);
        p = vec2(p.x * 1.6 - p.y * 1.2, p.x * 1.2 + p.y * 1.6) + 11.3;
        a *= 0.5;
    }
    return v;
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = fragCoord / iResolution.y * 2.2;
    float t = iTime * 0.025;
    vec2 q = vec2(fbm(p + t), fbm(p + vec2(5.2, 1.3) - t));
    float e = 0.015;
    float a = fbm(p + 1.9 * q);
    float bx = fbm(p + vec2(e, 0.0) + 1.9 * q);
    float by = fbm(p + vec2(0.0, e) + 1.9 * q);
    vec3 n = normalize(vec3(a - bx, a - by, 0.022));
    float light = clamp(dot(n, normalize(vec3(-0.5, 0.7, 0.6))), 0.0, 1.0);
    vec3 steel = vec3(0.075, 0.09, 0.1);
    vec3 rust = mix(vec3(0.24, 0.06, 0.025), vec3(0.72, 0.27, 0.08), smoothstep(0.4, 0.75, a + 0.2 * q.y));
    vec3 col = mix(steel, rust, smoothstep(0.42, 0.58, a));
    col *= 0.35 + 0.95 * light;
    col += vec3(0.6, 0.7, 0.75) * pow(light, 24.0) * 0.12 * (1.0 - smoothstep(0.42, 0.5, a));
    fragColor = vec4(col, 1.0);
}
