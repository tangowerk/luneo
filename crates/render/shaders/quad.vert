#version 460
#extension GL_GOOGLE_include_directive : require
#include "common.glsl"

layout(location = 0) flat out vec4 v_rect;
layout(location = 1) flat out vec4 v_color;
layout(location = 2) flat out vec4 v_a;
layout(location = 3) flat out vec4 v_b;
layout(location = 4) out vec2 v_em;

const vec2 corners[6] = vec2[](vec2(0, 0), vec2(1, 0), vec2(0, 1), vec2(1, 0), vec2(1, 1), vec2(0, 1));

void main() {
    Inst inst = pc.insts.i[gl_InstanceIndex];
    vec2 px = inst.rect.xy + corners[gl_VertexIndex] * inst.rect.zw;
    gl_Position = vec4(px / pc.size * 2.0 - 1.0, 0.0, 1.0);
    v_rect = inst.rect;
    v_color = inst.color;
    v_a = inst.a;
    v_b = inst.b;
    // Vector glyphs: font units, y up.
    v_em = vec2(px.x - inst.b.x, inst.b.y - px.y) / max(inst.a.z, 1e-6);
}
