#version 460
// Shapes: rounded-rect signed distance (soft edge for shadows). Vector glyphs: exact coverage
// from the quadratic outline, rays in +x and +y through the pixel centre, curves found through
// per-glyph bands (after E. Lengyel, "GPU-Centered Font Rendering Directly from Glyph Outlines",
// JCGT 2017). Atlas glyphs: hinted swash bitmaps placed on whole pixels, read byte by byte.
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_nonuniform_qualifier : require
#include "common.glsl"

layout(set = 0, binding = 0) uniform sampler2D tex[];

layout(location = 0) flat in vec4 v_rect;
layout(location = 1) flat in vec4 v_color;
layout(location = 2) flat in vec4 v_a;
layout(location = 3) flat in vec4 v_b;
layout(location = 4) in vec2 v_em;
layout(location = 0) out vec4 o_color;

// Signed coverage of one ray direction. `swap` evaluates the vertical ray by swapping axes.
// Curve entries: (p1, p2), (p3, max coordinate along the ray, -).
void ray(int off, int count, vec2 em, float ppe, bool swap, inout float cov, inout float wgt) {
    for (int k = 0; k < count; k++) {
        vec4 c0 = pc.glyphs.g[off + 2 * k];
        vec4 c1 = pc.glyphs.g[off + 2 * k + 1];
        vec2 p1 = c0.xy - em, p2 = c0.zw - em, p3 = c1.xy - em;
        float far = c1.z - (swap ? em.y : em.x);
        if (swap) { p1 = p1.yx; p2 = p2.yx; p3 = p3.yx; }
        if (far * ppe < -0.5) break; // sorted by descending max: the rest lie behind the pixel
        uint code = (0x2E74u >> ((p1.y > 0.0 ? 2u : 0u) + (p2.y > 0.0 ? 4u : 0u) + (p3.y > 0.0 ? 8u : 0u))) & 3u;
        if (code == 0u) continue;
        vec2 a = p1 - 2.0 * p2 + p3;
        vec2 b = p1 - p2;
        float d = sqrt(max(b.y * b.y - a.y * p1.y, 0.0));
        float t1, t2;
        if (abs(a.y) < 1e-4) {
            t1 = t2 = p1.y * 0.5 / b.y;
        } else {
            t1 = (b.y - d) / a.y;
            t2 = (b.y + d) / a.y;
        }
        float x1 = ((a.x * t1 - 2.0 * b.x) * t1 + p1.x) * ppe;
        float x2 = ((a.x * t2 - 2.0 * b.x) * t2 + p1.x) * ppe;
        if ((code & 1u) != 0u) {
            cov += clamp(x1 + 0.5, 0.0, 1.0);
            wgt = max(wgt, clamp(1.0 - abs(x1) * 2.0, 0.0, 1.0));
        }
        if (code > 1u) {
            cov -= clamp(x2 + 0.5, 0.0, 1.0);
            wgt = max(wgt, clamp(1.0 - abs(x2) * 2.0, 0.0, 1.0));
        }
    }
}

// Signed distance to the rounded box b (x, y, w, h) with radius r.
float rbox(vec4 b, float radius) {
    vec2 half_size = b.zw * 0.5;
    vec2 p = gl_FragCoord.xy - b.xy - half_size;
    float r = min(radius, min(half_size.x, half_size.y));
    vec2 q = abs(p) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void shape() {
    float d = rbox(v_b, v_a.y);
    float blur = v_a.w;
    if (blur > 0.0) {
        o_color = v_color * (1.0 - smoothstep(-blur, blur, d));
        return;
    }
    float cov = clamp(0.5 - d, 0.0, 1.0);
    if (v_a.z > 0.0) cov -= clamp(0.5 - (d + v_a.z), 0.0, 1.0);
    o_color = v_color * cov;
}

void atlas_glyph() {
    uvec2 p = uvec2(gl_FragCoord.xy - v_rect.xy);
    uint i = uint(v_a.y) + p.y * uint(v_a.z) + p.x;
    uint m = (pc.atlas.w[i >> 2] >> ((i & 3u) * 8u)) & 0xffu;
    o_color = v_color * (float(m) / 255.0);
}

void vector_glyph() {
    int h = int(v_a.y);
    float ppe = v_a.z;
    vec4 bbox = pc.glyphs.g[h];
    vec4 info = pc.glyphs.g[h + 1];
    int nh = int(info.x), nv = int(info.y);
    vec2 em = v_em;

    int bh = clamp(int((em.y - bbox.y) / (bbox.w - bbox.y) * float(nh)), 0, nh - 1);
    int bv = clamp(int((em.x - bbox.x) / (bbox.z - bbox.x) * float(nv)), 0, nv - 1);
    vec4 hb = pc.glyphs.g[h + 2 + bh];
    vec4 vb = pc.glyphs.g[h + 2 + nh + bv];

    float xcov = 0.0, xwgt = 0.0, ycov = 0.0, ywgt = 0.0;
    ray(int(hb.x), int(hb.y), em, ppe, false, xcov, xwgt);
    ray(int(vb.x), int(vb.y), em, ppe, true, ycov, ywgt);
    ycov = -ycov; // swapping the axes mirrors the winding
    float cov = max(abs(xcov * xwgt + ycov * ywgt) / max(xwgt + ywgt, 1.0 / 65536.0), min(abs(xcov), abs(ycov)));
    o_color = v_color * clamp(cov, 0.0, 1.0);
}

void image() {
    vec2 uv = (gl_FragCoord.xy - v_b.xy) / v_b.zw;
    vec4 c;
    float vhs = v_a.w;
    if (vhs > 0.0) {
        // A worn tape on the beat: red and blue drift apart, one line tears sideways, scanlines.
        float d = vhs * 0.07;
        float band = fract(vhs * 3.7);
        if (abs(uv.y - band) < 0.03) uv.x += d * 1.5;
        int s = int(v_a.z);
        vec4 m = texture(tex[nonuniformEXT(s)], uv);
        c = vec4(texture(tex[nonuniformEXT(s)], uv - vec2(d, 0.0)).r, m.g, texture(tex[nonuniformEXT(s)], uv + vec2(d, d * 0.3)).b, m.a);
        float px = max(v_b.w / 36.0, 1.0);
        c.rgb *= mod(gl_FragCoord.y, 2.0 * px) < px ? 1.0 : 0.82 - 0.15 * min(vhs, 1.0);
    } else {
        c = texture(tex[nonuniformEXT(int(v_a.z))], uv);
    }
    float cov = v_a.y > 0.0 ? clamp(0.5 - rbox(v_b, v_a.y), 0.0, 1.0) : 1.0;
    o_color = c * (v_color.a * cov);
}

float hash(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

float vnoise(vec2 p) {
    vec2 i = floor(p), f = fract(p);
    vec2 u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2(1, 0)), u.x), mix(hash(i + vec2(0, 1)), hash(i + vec2(1, 1)), u.x), u.y);
}

// Procedural background: vertical gradient from v_color (top) to v_b (bottom), a soft glow
// (v_a.yzw, premultiplied) above the centre, slow cloudy variation and fine grain against banding.
void backdrop() {
    vec2 uv = (gl_FragCoord.xy - v_rect.xy) / v_rect.zw;
    vec4 c = mix(v_color, v_b, smoothstep(0.0, 1.0, uv.y));
    vec2 q = uv * vec2(v_rect.z / v_rect.w, 1.0);
    vec2 d = (uv - vec2(0.5, 0.3)) * vec2(v_rect.z / v_rect.w, 1.0);
    float glow = exp(-dot(d, d) * 2.5);
    float n = 0.5 * vnoise(q * 3.0) + 0.3 * vnoise(q * 7.0 + 11.0) + 0.2 * vnoise(q * 17.0 + 37.0);
    c.rgb += v_a.yzw * glow * (0.7 + 0.6 * n);
    c.rgb *= 0.94 + 0.12 * n;
    c.rgb += (hash(gl_FragCoord.xy) - 0.5) * (2.0 / 255.0) * c.a;
    o_color = vec4(clamp(c.rgb, vec3(0.0), vec3(c.a)), c.a);
}

// Capsule from (x0, y0) to (x1, y1) with half width v_a.y.
void segment() {
    vec2 p = gl_FragCoord.xy, a = v_b.xy, b = v_b.zw;
    vec2 pa = p - a, ba = b - a;
    float t = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);
    float d = length(pa - ba * t) - v_a.y;
    o_color = v_color * clamp(0.5 - d, 0.0, 1.0);
}

// Filled triangle (either winding), antialiased by the signed edge distance.
void triangle() {
    vec2 p = gl_FragCoord.xy, p0 = v_b.xy, p1 = v_b.zw, p2 = v_a.yz;
    vec2 e0 = p1 - p0, e1 = p2 - p1, e2 = p0 - p2;
    vec2 v0 = p - p0, v1 = p - p1, v2 = p - p2;
    vec2 pq0 = v0 - e0 * clamp(dot(v0, e0) / dot(e0, e0), 0.0, 1.0);
    vec2 pq1 = v1 - e1 * clamp(dot(v1, e1) / dot(e1, e1), 0.0, 1.0);
    vec2 pq2 = v2 - e2 * clamp(dot(v2, e2) / dot(e2, e2), 0.0, 1.0);
    float s = sign(e0.x * e2.y - e0.y * e2.x);
    vec2 d = min(min(vec2(dot(pq0, pq0), s * (v0.x * e0.y - v0.y * e0.x)),
                     vec2(dot(pq1, pq1), s * (v1.x * e1.y - v1.y * e1.x))),
                     vec2(dot(pq2, pq2), s * (v2.x * e2.y - v2.y * e2.x)));
    float dist = -sqrt(d.x) * sign(d.y);
    o_color = v_color * clamp(0.5 - dist, 0.0, 1.0);
}

// Ring segment with butt ends: centre v_b.xy, radius v_b.z, half width v_b.w, from angle v_a.y
// to v_a.z (radians, counter-clockwise from +x with y up; span at most pi).
void arc() {
    vec2 q = vec2(gl_FragCoord.x - v_b.x, v_b.y - gl_FragCoord.y);
    float ring = abs(length(q) - v_b.z) - v_b.w;
    vec2 n0 = vec2(sin(v_a.y), -cos(v_a.y)), n1 = vec2(-sin(v_a.z), cos(v_a.z));
    float wedge = max(dot(q, n0), dot(q, n1));
    float d = max(ring, wedge);
    o_color = v_color * clamp(0.5 - d, 0.0, 1.0);
}

// Outrun scene of the music visualizer: dusk sky, a striped sun, a neon grid floor running
// toward the viewer and a glowing horizon, inside the rounded box (v_rect, radius v_color.a).
// v_a = (8, grid phase 0..1, kick 0..1, level 0..1); v_b = sun centre x, y, radius, horizon y.
void outrun() {
    vec4 box = v_rect;
    float cov = clamp(0.5 - rbox(box, v_color.a), 0.0, 1.0);
    if (cov <= 0.0) { o_color = vec4(0.0); return; }
    vec3 A = v_color.rgb;
    vec3 B = vec3(0.84, 0.14, 0.43);
    vec3 C = mix(A, vec3(1.0, 0.86, 0.55), 0.55);
    float phase = v_a.y, kick = v_a.z, level = v_a.w;
    vec2 p = gl_FragCoord.xy;
    vec2 sc = v_b.xy;
    float sr = v_b.z, hy = v_b.w;
    float px = sr / 27.0; // one logical pixel
    vec3 col;
    if (p.y < hy) {
        float u = clamp((p.y - box.y) / max(hy - box.y, 1.0), 0.0, 1.0);
        col = mix(vec3(0.027, 0.016, 0.04), vec3(0.14, 0.035, 0.12), u);
        float d = length(p - sc) - sr;
        col += B * exp(-max(d, 0.0) / (sr * 0.45)) * (0.22 + 0.25 * kick);
        float su = clamp((p.y - (sc.y - sr)) / (2.0 * sr), 0.0, 1.0);
        vec3 sun = su < 0.5 ? mix(C, A, su * 2.0) : mix(A, B, su * 2.0 - 1.0);
        // Six gaps in the lower half, every 5 px, thicker further down and on a kick, drifting down.
        float rel = (p.y - sc.y - 2.0 * px) / (5.0 * px) - phase * 2.0;
        float k = floor(rel);
        float th = (0.8 + (k + phase * 2.0) * 0.45 + kick * 1.4) / 5.0;
        float inside = clamp(0.5 - d, 0.0, 1.0) * (rel > 0.0 && fract(rel) < th ? 0.0 : 1.0);
        col = mix(col, sun, inside);
    } else {
        float H = max(box.y + box.w - hy, 1.0);
        float dy = max(p.y - hy, 0.5);
        col = mix(vec3(0.078, 0.02, 0.1), vec3(0.02, 0.008, 0.03), dy / H);
        float z = 0.9 * H / dy;
        float gz = z + phase;
        float lz = fract(gz);
        float fz = fwidth(gz);
        // Nine lines in view: the far ones would only blur into a band.
        float hline = (1.0 - smoothstep(0.0, fz * 1.2, min(lz, 1.0 - lz))) * (1.0 - smoothstep(3.5, 7.0, z));
        float vx = box.x + box.z * 0.56;
        float gx = (p.x - vx) * z / (46.0 * px * 1.5);
        float lx = fract(gx);
        float fx = fwidth(gx);
        float vline = 1.0 - smoothstep(0.0, fx * 1.2, min(lx, 1.0 - lx));
        float fade = clamp(dy / H * 1.6, 0.0, 1.0);
        vec3 grid = mix(A, B, 0.2);
        col += grid * (hline * (0.15 + 0.7 * fade) + vline * 0.45 * (0.15 + 0.85 * fade)) * (0.85 + 0.3 * level);
    }
    col += B * exp(-abs(p.y - hy) / (2.2 * px)) * (0.55 + 0.3 * kick);
    o_color = vec4(col, 1.0) * cov;
}

// Space behind the islands (B-131): three star layers at different depths and a nebula cloud far
// behind, all moving with the camera by their depth (parallax). A layer at depth d moves d times
// as far as the windows and zooms by 1 - (1 - zoom) * d * 2.2.
float h21(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}
float snoise(vec2 p) {
    vec2 i = floor(p), f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(mix(h21(i), h21(i + vec2(1, 0)), f.x), mix(h21(i + vec2(0, 1)), h21(i + vec2(1, 1)), f.x), f.y);
}
float fbm(vec2 p) {
    float v = 0.0, a = 0.5;
    // Each octave turned against the last: value noise shows its grid (square clouds) otherwise.
    mat2 r = mat2(0.8, -0.6, 0.6, 0.8);
    for (int k = 0; k < 4; k++) { v += a * snoise(p); p = r * p * 2.03 + vec2(1.7, 9.2); a *= 0.5; }
    return v;
}
// The nebula's colour at sky point q (units of 900 logical px), added onto the sky.
vec3 nebula_col(vec2 q, vec3 A, vec3 B, float strength) {
    float n = fbm(q);
    float m = fbm(q * 1.6 + vec2(5.2, 1.3));
    // Wide soft veil plus brighter knots; the hues mix by a second field. fbm stays near 0.5:
    // stretch it.
    vec3 hue = mix(A, B, smoothstep(0.3, 0.7, m));
    float veil = smoothstep(0.36, 0.62, n);
    float knot = smoothstep(0.52, 0.68, n) * smoothstep(0.35, 0.7, m);
    return hue * (veil * 0.3 + knot * 0.38) * strength;
}

const float NEB_D = 0.06;

void space() {
    float s = v_color.a;
    float al = floor(v_b.w) / 1000.0, nebula = fract(v_b.w);
    vec2 lp = (gl_FragCoord.xy - (v_rect.xy + v_rect.zw * 0.5)) / s;
    vec2 cam = v_a.yz;
    float z = v_a.w;
    // True black between the stars and clouds (KC 2026-12-13).
    vec3 col = vec3(0.0);
    if (nebula > 0.0) {
        float ln = 1.0 - (1.0 - z) * NEB_D * 3.0;
        col += nebula_col((lp / ln + cam * NEB_D) / 900.0, v_color.rgb, v_b.rgb, nebula);
    }
    // Stars: per layer a grid of cells, at most one star per cell.
    for (int k = 0; k < 3; k++) {
        float d = k == 0 ? 0.06 : (k == 1 ? 0.18 : 0.45);
        float cell = k == 0 ? 74.0 : (k == 1 ? 112.0 : 196.0);
        float rmin = k == 0 ? 0.5 : (k == 1 ? 0.8 : 1.2), rmax = k == 0 ? 1.1 : (k == 1 ? 1.7 : 2.6);
        float ls = 1.0 - (1.0 - z) * d * 2.2;
        vec2 sp = lp / ls + cam * d + vec2(float(k) * 1913.0, float(k) * 777.0);
        vec2 id = floor(sp / cell);
        vec2 f = sp - id * cell;
        float pr = h21(id + float(k) * 17.31);
        // About one cell in five holds a star (was 86 %, then 40 %; KC 2026-12-13: fewer stars).
        if (pr > 0.2) continue;
        vec2 at = (0.15 + 0.7 * vec2(h21(id * 1.37 + 3.1), h21(id * 0.71 + 8.4))) * cell;
        float r = mix(rmin, rmax, h21(id + 5.7)) * (0.85 + 0.15 * ls) * s;
        float dist = length(f - at) * ls * s;
        float a = mix(k == 0 ? 0.18 : (k == 1 ? 0.3 : 0.5), 1.0, h21(id + 2.9));
        float t = h21(id + 11.3);
        vec3 tint = t < 0.08 ? vec3(0.67, 0.78, 1.0) : (t < 0.13 ? vec3(1.0, 0.84, 0.67) : vec3(1.0));
        float core = clamp(r + 0.5 - dist, 0.0, 1.0);
        float halo = r > 1.8 * s ? exp(-dist / (r * 1.6)) * 0.18 : 0.0;
        col += tint * a * (core + halo);
    }
    o_color = vec4(col, 1.0) * al;
}

// One island's nebula (kind 10): the nebula over the box, fading out towards its edge
// (ellipse), added onto what lies below (alpha 0). The box moves with its island.
void nebula_patch() {
    float s = v_color.a;
    float al = floor(v_b.w) / 1000.0, strength = fract(v_b.w);
    vec2 hb = v_rect.zw * 0.5;
    vec2 rel = gl_FragCoord.xy - (v_rect.xy + hb);
    float env = 1.0 - smoothstep(0.25, 1.0, length(rel / max(hb, vec2(1.0))));
    if (env <= 0.0) { o_color = vec4(0.0); return; }
    float z = v_a.w;
    float ln = 1.0 - (1.0 - z) * NEB_D * 3.0;
    vec3 add = nebula_col((rel / s / ln + v_a.yz * NEB_D) / 900.0, v_color.rgb, v_b.rgb, strength);
    o_color = vec4(add * env * al, 0.0);
}

// An agent's glow (kind 11, KC 2026-12-14): light around the rounded box b fading out over
// `reach`, broken up by the nebula's noise so it reads as mist rather than a frame. Static: the
// noise depends only on the position in the box and the seed.
void glow() {
    float reach = max(v_a.z, 1.0);
    float d = max(rbox(v_b, v_a.y), 0.0) / reach;
    if (d >= 1.0) { o_color = vec4(0.0); return; }
    // No bright rim at the window's edge: a low, long falloff.
    float env = (1.0 - d) * exp(-2.6 * d) * 0.8;
    vec2 p = (gl_FragCoord.xy - v_b.xy) / reach * 0.6 + vec2(v_a.w, v_a.w * 0.37);
    float n = smoothstep(0.28, 0.74, fbm(p));
    // Clouded even at the edge, fraying into wisps further out.
    float mist = mix(0.5 + 0.8 * n, 0.08 + 1.5 * n, smoothstep(0.0, 0.6, d));
    o_color = v_color * env * mist;
}

void main() {
    if (v_a.x < 0.5) shape();
    else if (v_a.x < 1.5) vector_glyph();
    else if (v_a.x < 2.5) atlas_glyph();
    else if (v_a.x < 3.5) image();
    else if (v_a.x < 4.5) backdrop();
    else if (v_a.x < 5.5) segment();
    else if (v_a.x < 6.5) triangle();
    else if (v_a.x < 7.5) arc();
    else if (v_a.x < 8.5) outrun();
    else if (v_a.x < 9.5) space();
    else if (v_a.x < 10.5) nebula_patch();
    else glow();
}
