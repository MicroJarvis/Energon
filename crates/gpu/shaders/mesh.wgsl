// SPDX-License-Identifier: MIT
// Positions are local to the C2 shift. Normals stay in canonical world axes.
@group(0) @binding(0) var<uniform> local_to_clip: mat4x4f;

struct Vertex {
    @builtin(position) clip: vec4f,
    @location(0) normal: vec3f,
    @location(1) @interpolate(linear) bary: vec3f,
    @location(2) @interpolate(flat) face_normal: vec3f,
}

@vertex fn vs(@location(0) position: vec3f, @location(1) normal: vec3f,
              @builtin(vertex_index) index: u32) -> Vertex {
    var bary = vec3f(0);
    bary[index % 3u] = 1.0;
    return Vertex(local_to_clip * vec4f(position, 1), normal, bary, normal);
}

// The sRGB attachment performs the sole transfer conversion.
@fragment fn flat_face(v: Vertex) -> @location(0) vec4f {
    return vec4f(0.5 * (v.face_normal + 1.0), 1);
}

@fragment fn shaded(v: Vertex) -> @location(0) vec4f {
    return vec4f(0.5 * (normalize(v.normal) + 1.0), 1);
}

@fragment fn wire(v: Vertex) -> @location(0) vec4f {
    // Affine barycentric distance / gradient magnitude gives Euclidean pixels.
    let dx = dpdx(v.bary);
    let dy = dpdy(v.bary);
    let edge = any(v.bary <= 0.5 * sqrt(dx * dx + dy * dy));
    // Write depth even inside the triangle to occlude more distant edges.
    return vec4f(vec3f(select(0.125, 1.0, edge)), 1);
}
