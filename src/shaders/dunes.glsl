float hash(float n) { return fract(sin(n * 127.1) * 43758.5453); }
float noise(float x) {
    float i = floor(x), f = fract(x);
    return mix(hash(i), hash(i + 1.0), f * f * (3.0 - 2.0 * f));
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float aspect = iResolution.x / iResolution.y;
    float x = uv.x * aspect;
    vec3 col = mix(vec3(0.93, 0.62, 0.38), vec3(0.16, 0.24, 0.38), smoothstep(0.35, 1.0, uv.y));
    vec2 sun = vec2(aspect * 0.68, 0.6);
    float d = length(vec2(x, uv.y) - sun);
    col = mix(col, vec3(1.0, 0.86, 0.66), 1.0 - smoothstep(0.069, 0.071, d));
    col += vec3(0.35, 0.16, 0.05) * exp(-d * 3.5);
    for (int i = 0; i < 6; i++) {
        float k = float(i);
        float s = x * (0.7 + k * 0.12) + k * 7.3 + iTime * (0.004 + k * 0.005);
        float crest = noise(s);
        float top = 0.54 - k * 0.095 + 0.16 * crest + 0.02 * noise(s * 4.0);
        float cover = clamp((top - uv.y) * iResolution.y + 0.5, 0.0, 1.0);
        if (cover > 0.0) {
            vec3 behind = col;
            float facing = clamp((noise(s + 0.05) - crest) * 7.0 + 0.5, 0.0, 1.0);
            vec3 sand = mix(vec3(0.76, 0.42, 0.27), vec3(0.17, 0.09, 0.12), k / 5.0);
            float ripple = 0.5 + 0.5 * sin((top - uv.y) * 420.0 / (1.0 + k * 0.4) + noise(s * 9.0) * 9.0);
            col = sand * (0.72 + 0.5 * facing) * (0.96 + 0.05 * ripple);
            col = mix(col, vec3(0.93, 0.62, 0.38), 0.32 * (1.0 - k / 5.0));
            col = mix(behind, col, cover);
        }
    }
    fragColor = vec4(col, 1.0);
}
