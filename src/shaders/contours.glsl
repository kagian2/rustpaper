float hash(vec2 p) {
    vec3 q = fract(vec3(p.x, p.y, p.x) * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}
float noise(vec2 p) {
    vec2 i = floor(p), f = fract(p);
    f = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), f.x),
               mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), f.x), f.y);
}
float land(vec2 p) {
    float t = iTime * 0.02;
    return noise(p + t) * 0.65 + noise(p * 2.1 - t * 1.4 + 8.0) * 0.27 + noise(p * 4.3 + 3.0) * 0.08;
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = fragCoord / iResolution.y * 2.4;
    float px = 2.4 / iResolution.y;
    float h = land(p);
    float slope = length(vec2(land(p + vec2(px, 0.0)) - h, land(p + vec2(0.0, px)) - h)) * 26.0;
    float level = h * 26.0;
    float d = abs(fract(level - 0.5) - 0.5) / max(slope, 0.0001);
    bool major = mod(floor(level + 0.5), 5.0) < 0.5;
    float line = 1.0 - smoothstep(major ? 0.9 : 0.4, major ? 2.0 : 1.3, d);
    vec3 col = mix(vec3(0.045, 0.075, 0.07), vec3(0.13, 0.17, 0.13), h);
    col = mix(col, major ? vec3(0.83, 0.72, 0.5) : vec3(0.42, 0.46, 0.37), line * (major ? 0.75 : 0.5));
    fragColor = vec4(col, 1.0);
}
