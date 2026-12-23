float hash(vec2 p) {
    vec3 q = fract(vec3(p.x, p.y, p.x) * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    vec2 look = iMouse.xy / iResolution.xy - 0.5;
    vec3 col = mix(vec3(0.012, 0.014, 0.022), vec3(0.03, 0.03, 0.045), uv.y + 0.5);
    for (int i = 0; i < 5; i++) {
        float depth = fract(float(i) / 5.0 + iTime * 0.012);
        float zoom = mix(16.0, 2.0, depth);
        float fade = smoothstep(0.0, 0.25, depth) * smoothstep(1.0, 0.75, depth);
        vec2 p = uv * zoom + float(i) * 31.7 + look * depth * 0.5;
        vec2 cell = floor(p);
        float r = hash(cell);
        if (r > 0.3) {
            vec2 at = 0.2 + 0.6 * vec2(hash(cell + 1.7), hash(cell + 9.2));
            float d = length(fract(p) - at) * iResolution.y / zoom;
            float size = 0.9 + 2.2 * hash(cell + 4.4) * depth;
            float light = exp(-d * d / (size * size)) + 0.05 * exp(-d / (size * 5.0));
            col += light * fade * mix(vec3(0.65, 0.78, 1.0), vec3(1.0, 0.8, 0.6), hash(cell + 2.2));
        }
    }
    fragColor = vec4(col, 1.0);
}
