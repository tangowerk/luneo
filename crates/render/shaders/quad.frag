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
    vec4 c = texture(tex[nonuniformEXT(int(v_a.z))], uv);
    float cov = v_a.y > 0.0 ? clamp(0.5 - rbox(v_b, v_a.y), 0.0, 1.0) : 1.0;
    o_color = c * (v_color.a * cov);
}

void main() {
    if (v_a.x < 0.5) shape();
    else if (v_a.x < 1.5) vector_glyph();
    else if (v_a.x < 2.5) atlas_glyph();
    else image();
}
