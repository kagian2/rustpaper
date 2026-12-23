void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 col = mix(vec3(0.035, 0.035, 0.04), vec3(0.055, 0.052, 0.055), uv.y);
    float across = (uv.x - 0.1) / 0.8;
    if (across > 0.0 && across < 1.0) {
        float slot = across * 64.0;
        float band = floor(slot) / 63.0;
        float idle = 0.012 + 0.006 * sin(iTime * 0.9 + band * 14.0);
        float h = idle + 0.42 * audio(band);
        float inside = step(0.18, fract(slot)) * step(fract(slot), 0.82);
        float y = uv.y - 0.36;
        vec3 ember = mix(vec3(0.62, 0.2, 0.1), vec3(0.96, 0.66, 0.36), clamp(y / 0.42, 0.0, 1.0));
        // Soft one-pixel edges, and a faint reflection below the line.
        float bar = clamp((h - y) * iResolution.y, 0.0, 1.0) * step(0.0, y);
        float mirror = step(0.006, -y) * clamp(1.0 + (y + 0.006) / (h * 0.45), 0.0, 1.0);
        col = mix(col, ember, inside * (bar + mirror * 0.22));
    }
    fragColor = vec4(col, 1.0);
}
