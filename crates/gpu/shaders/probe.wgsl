// SPDX-License-Identifier: MIT
// G1 only. Coordinates are clip-space points, one invocation per physical row.
@group(0) @binding(0) var<storage, read> xs: array<f32>;
@group(0) @binding(1) var<storage, read> ys: array<f32>;
@group(0) @binding(2) var<storage, read> zs: array<f32>;
@group(0) @binding(3) var<storage, read> mask: array<u32>;

struct Point {
    @builtin(position) position: vec4f,
    @location(0) color: vec3f,
}

@vertex fn vs(@builtin(vertex_index) i: u32, @builtin(instance_index) kind: u32) -> Point {
    let visible = (mask[i / 32u] & (1u << (i % 32u))) != 0u;
    let pos = select(vec4f(2, 2, 2, 1), vec4f(xs[i], ys[i], zs[i], 1), visible);
    return Point(pos, select(vec3f(1, 0, 0), vec3f(0, 1, 0), kind == 1u));
}

@fragment fn fs(point: Point) -> @location(0) vec4f {
    return vec4f(point.color, 1);
}
