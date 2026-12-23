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
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float x = (uv.x - 0.5) * iResolution.x / iResolution.y;
    vec3 col = mix(vec3(0.012, 0.035, 0.055), vec3(0.004, 0.008, 0.025), uv.y);
    vec2 cell = floor(fragCoord / iResolution.y * 420.0);
    float star = step(0.9975, hash(cell)) * hash(cell + 7.0);
    col += star * uv.y * (0.6 + 0.4 * sin(iTime * 0.8 + 40.0 * hash(cell + 3.0)));
    for (int i = 0; i < 4; i++) {
        float k = float(i);
        float bend = noise(vec2(x * 1.3 + k * 3.7, iTime * 0.05 + k)) * 0.5
                   + noise(vec2(x * 3.1 - iTime * 0.04, k * 5.1)) * 0.16;
        float h = uv.y - (0.02 + k * 0.08 + bend * 0.75);
        float curtain = smoothstep(0.0, 0.025, h) * exp(-max(h, 0.0) * (5.0 - k * 0.6));
        float rays = 0.5 + 0.5 * noise(vec2(x * 22.0 + bend * 18.0, iTime * 0.25 + k * 9.0));
        vec3 tint = mix(vec3(0.1, 0.85, 0.5), vec3(0.3, 0.25, 0.7), clamp(h * 2.6 + k * 0.08, 0.0, 1.0));
        col += tint * curtain * rays * 0.34;
    }
    float ridge = 0.12 + 0.1 * noise(vec2(x * 2.2 + 4.0, 1.0)) + 0.025 * noise(vec2(x * 11.0, 2.0));
    col = mix(vec3(0.004, 0.009, 0.013), col, smoothstep(ridge - 0.002, ridge + 0.002, uv.y));
    col += (hash(fragCoord) - 0.5) / 255.0;
    fragColor = vec4(col, 1.0);
}
