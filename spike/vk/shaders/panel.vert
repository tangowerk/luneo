#version 460
// One instanced quad per shape or glyph; instances and glyph data are read through
// buffer device addresses, so the pipeline needs no descriptors and no vertex input.
#extension GL_EXT_buffer_reference : require

struct Inst {
    vec4 rect;  // x, y, w, h in physical pixels
    vec4 color; // premultiplied
    vec4 a;     // shape: kind 0, radius, border, -  | glyph: kind 1, header, px per em unit, -
    vec4 b;     // glyph: baseline origin x, y
};
layout(buffer_reference, std430, buffer_reference_align = 16) readonly buffer Insts { Inst i[]; };
layout(buffer_reference, std430, buffer_reference_align = 16) readonly buffer Glyphs { vec4 g[]; };
layout(push_constant) uniform PC { vec2 size; Insts insts; Glyphs glyphs; } pc;

layout(location = 0) flat out vec4 v_rect;
layout(location = 1) flat out vec4 v_color;
layout(location = 2) flat out vec4 v_a;
layout(location = 3) out vec2 v_em;

const vec2 corners[6] = vec2[](vec2(0, 0), vec2(1, 0), vec2(0, 1), vec2(1, 0), vec2(1, 1), vec2(0, 1));

void main() {
    Inst inst = pc.insts.i[gl_InstanceIndex];
    vec2 px = inst.rect.xy + corners[gl_VertexIndex] * inst.rect.zw;
    gl_Position = vec4(px / pc.size * 2.0 - 1.0, 0.0, 1.0);
    v_rect = inst.rect;
    v_color = inst.color;
    v_a = inst.a;
    // Font units, y up.
    v_em = vec2(px.x - inst.b.x, inst.b.y - px.y) / max(inst.a.z, 1e-6);
}
