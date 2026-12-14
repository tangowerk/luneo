// Shared by quad.vert and quad.frag. Instances, vector glyph data and the bitmap atlas are read
// through buffer device addresses: one pipeline, no descriptors, no vertex input.
#extension GL_EXT_buffer_reference : require

// Images are the one exception: a bindless array of sampled textures (set 0, binding 0).
// kind (a.x): 0 shape, 1 vector glyph, 2 atlas glyph, 3 image, 4 backdrop, 5 segment, 6 triangle,
//   7 arc, 8 outrun scene, 9 space, 10 nebula patch, 11 glow.
//   shape:  rect = quad (box grown by blur), a = (0, radius, border, blur), b = box x, y, w, h
//   vector: rect = quad, a = (1, header, px per font unit, -), b = baseline origin x, y
//   atlas:  rect = whole-pixel glyph box, a = (2, byte offset, row width, -)
//   image:  rect = box, a = (3, radius, texture slot, vhs), b = box x, y, w, h; colour = opacity;
//           vhs > 0: colour channels split by it, scanlines, a torn line (music visualizer)
//   segment: rect = quad, a = (5, half width, -, -), b = x0, y0, x1, y1 (round caps)
//   triangle: rect = quad, a = (6, x2, y2, -), b = x0, y0, x1, y1
//   outrun: rect = box, colour = (accent rgb, corner radius px), a = (8, grid phase, kick, level),
//           b = sun x, y, radius, horizon y
//   space:  rect = box, colour = (nebula hue A rgb, px per logical px), a = (9, camera x, y in
//           logical sky px, zoom), b = (nebula hue B rgb, alpha * 1000 (integer) + nebula
//           strength (fraction))
//   nebula: like space (a.yz the sky point at the box centre), nebula only, fading out to the
//           box's edge, added (alpha 0)
//   glow:   rect = quad (box grown by reach), a = (11, radius, reach, noise seed), b = box x, y, w, h
// All in physical pixels, colour premultiplied.
struct Inst { vec4 rect; vec4 color; vec4 a; vec4 b; };
layout(buffer_reference, std430, buffer_reference_align = 16) readonly buffer Insts { Inst i[]; };
layout(buffer_reference, std430, buffer_reference_align = 16) readonly buffer Glyphs { vec4 g[]; };
layout(buffer_reference, std430, buffer_reference_align = 4) readonly buffer Atlas { uint w[]; };
layout(push_constant) uniform PC { vec2 size; Insts insts; Glyphs glyphs; Atlas atlas; } pc;
