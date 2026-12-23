// A car on a wet coastal road at night.
float hash(vec2 p) { p = fract(p * vec2(123.34, 456.21)); p += dot(p, p + 45.32); return fract(p.x * p.y); }
float box(vec2 p, vec2 b, float r) { vec2 d = abs(p) - b + r; return length(max(d, 0.0)) + min(max(d.x, d.y), 0.0) - r; }
float fill(float d, float px) { return clamp(0.5 - d / px, 0.0, 1.0); }

// Towers with lit windows; `x` scrolls.
vec3 city(vec2 p, float cell, float base, float seed, vec3 body, vec3 lamp, out float cover) {
    float id = floor(p.x / cell);
    float h = base * (0.35 + 0.65 * hash(vec2(id, seed)));
    cover = step(p.y, h) * step(0.0, p.y);
    vec2 g = vec2(fract(p.x / cell) * 7.0, p.y / cell * 9.0);
    float lit = step(0.72, hash(floor(g) + id * 17.0 + seed)) * step(0.25, fract(g.x)) * step(0.35, fract(g.y));
    lit *= step(1.0, g.x) * step(g.x, 6.0);
    return body + lamp * lit * (0.35 + 0.65 * hash(floor(g) + id));
}

vec3 scene(vec2 p, float px) {
    // Dusk sky with a big low sun, sliced like an old game.
    vec3 col = mix(vec3(0.86, 0.23, 0.38), vec3(0.055, 0.035, 0.16), smoothstep(0.0, 0.62, p.y));
    vec2 star = p * 60.0;
    col += step(0.992, hash(floor(star))) * smoothstep(0.35, 0.0, length(fract(star) - 0.5)) * smoothstep(0.25, 0.6, p.y);
    vec2 s = p - vec2(0.38, 0.2);
    float slices = smoothstep(-0.1, 0.1, sin(s.y * 95.0) + 0.55 + s.y * 6.0);
    vec3 sun = mix(vec3(1.0, 0.25, 0.42), vec3(1.0, 0.79, 0.36), smoothstep(-0.2, 0.2, s.y));
    col = mix(col, sun, fill(length(s) - 0.2, px) * slices);
    float c;
    vec3 far = city(vec2(p.x + iTime * 0.012, p.y), 0.075, 0.24, 3.0, vec3(0.24, 0.08, 0.25), vec3(0.55, 0.22, 0.32), c);
    col = mix(col, far, c);
    vec3 near = city(vec2(p.x + iTime * 0.035, p.y), 0.13, 0.17, 9.0, vec3(0.075, 0.035, 0.12), vec3(0.1, 0.62, 0.72), c);
    return mix(col, near, c);
}

void mainImage(out vec4 o, in vec2 f) {
    float px = 1.5 / iResolution.y;
    vec2 p = (f - vec2(0.5 * iResolution.x, 0.36 * iResolution.y)) / iResolution.y;
    vec3 col;
    if (p.y > 0.0) {
        col = scene(p, px);
    } else {
        // Wet asphalt mirrors the scene, broken up by ripples.
        float depth = -p.y;
        float ripple = sin(depth * 210.0 + sin(p.x * 9.0 + iTime) * 2.0) * 0.012 * smoothstep(0.0, 0.2, depth);
        col = scene(vec2(p.x + ripple, depth * 1.5), px * 3.0) * mix(0.42, 0.1, smoothstep(0.0, 0.34, depth));
        float lane = step(0.5, fract(p.x * 1.6 + iTime * 1.1)) * fill(abs(p.y + 0.235) - 0.0035, px);
        col = mix(col, vec3(0.95, 0.75, 0.6), lane * 0.75);
        col = mix(col, vec3(0.9, 0.3, 0.42), fill(abs(p.y + 0.006) - 0.002, px) * 0.8);
    }

    // The car, side on, low and wide.
    vec2 c = (p - vec2(-0.2, -0.145 + 0.0012 * sin(iTime * 9.0))) / 1.35;
    float q = px / 1.35;
    col *= 1.0 - 0.75 * smoothstep(0.03, 0.0, abs(c.y + 0.062)) * smoothstep(0.27, 0.16, abs(c.x));
    float nose = 0.018 * smoothstep(0.02, 0.23, c.x) + 0.006 * smoothstep(-0.12, -0.22, c.x);
    float body = box(c + vec2(0.0, nose * 0.6 + 0.018), vec2(0.225, 0.032 - nose * 0.5), 0.016);
    float roof = max(length((c - vec2(-0.03, -0.045)) / vec2(1.62, 1.0)) - 0.098, -c.y);
    float shape = min(body, roof);
    shape = min(shape, box(c - vec2(-0.205, 0.045), vec2(0.028, 0.0035), 0.003));
    shape = min(shape, box(c - vec2(-0.195, 0.028), vec2(0.004, 0.018), 0.001));
    vec3 paint = mix(vec3(0.03, 0.02, 0.055), vec3(0.16, 0.05, 0.16), smoothstep(-0.05, 0.05, c.y));
    paint += vec3(1.0, 0.36, 0.45) * smoothstep(0.012, 0.0, abs(shape + 0.004)) * smoothstep(-0.02, 0.05, c.y) * 0.8;
    paint += vec3(0.1, 0.55, 0.65) * smoothstep(0.003, 0.0, abs(c.y + 0.012 + nose)) * 0.5;
    col = mix(col, paint, fill(shape, q));
    float glass = max(length((c - vec2(-0.03, -0.045)) / vec2(1.55, 0.95)) - 0.088, 0.013 - c.y);
    glass = max(glass, -(abs(c.x + 0.045) - 0.003));
    col = mix(col, mix(vec3(0.3, 0.1, 0.24), vec3(0.95, 0.42, 0.45), smoothstep(0.01, 0.06, c.y + c.x * 0.25)), fill(glass, q) * 0.85);
    for (int i = 0; i < 2; i++) {
        vec2 w = c - vec2(i == 0 ? -0.138 : 0.142, -0.043);
        float r = length(w);
        col = mix(col, vec3(0.012, 0.01, 0.02), fill(r - 0.034, q));
        float a = atan(w.y, w.x) + iTime * 14.0;
        float rim = fill(abs(r - 0.0225) - 0.0018, q) + fill(r - 0.021, q) * smoothstep(0.55, 0.9, cos(a * 5.0)) * 0.55;
        col = mix(col, vec3(0.75, 0.72, 0.85), clamp(rim, 0.0, 1.0));
    }
    // Lights: a beam ahead, a red trail behind.
    vec2 h = c - vec2(0.216, -0.022);
    col += vec3(1.0, 0.93, 0.78) * fill(box(h, vec2(0.009, 0.004), 0.003), q);
    float beam = step(0.0, h.x) * smoothstep(0.14, 0.0, abs(h.y + h.x * 0.05) / (0.12 + h.x * 0.8)) * exp(-h.x * 5.0);
    col += vec3(1.0, 0.85, 0.62) * beam * 0.45;
    vec2 t = c - vec2(-0.222, -0.012);
    col += vec3(1.0, 0.09, 0.16) * (fill(box(t, vec2(0.005, 0.005), 0.002), q)
        + step(t.x, 0.0) * exp(t.x * 7.0) * smoothstep(0.007, 0.0, abs(t.y)) * 0.8);

    // Rain, thin and slanted.
    vec2 rain = vec2(f.x + f.y * 0.18, f.y) / iResolution.y;
    float column = floor(rain.x * 130.0);
    float drop = fract(rain.y * 1.4 + iTime * (1.8 + hash(vec2(column, 1.0))) + hash(vec2(column, 7.0)));
    col += vec3(0.55, 0.55, 0.75) * step(0.86, hash(vec2(column, 4.0))) * smoothstep(0.93, 1.0, drop) * 0.16;
    o = vec4(col, 1.0);
}
