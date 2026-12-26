// SPDX-License-Identifier: MIT
// Positions are local to the C2 shift. Normals stay in canonical world axes.
struct Camera {
    clip_x: vec4f,
    clip_y: vec4f,
    distance: vec4f,
    planes: vec4f, // near, far, dz/dd, perspective
}
@group(0) @binding(0) var<uniform> camera: Camera;

struct Vertex {
    @builtin(position) clip: vec4f,
    @location(0) normal: vec3f,
    @location(1) @interpolate(linear) bary: vec3f,
    @location(2) @interpolate(flat) face_normal: vec3f,
    @location(3) far_distance: f32,
}

@vertex fn vs(@location(0) position: vec3f, @location(1) normal: vec3f,
              @builtin(vertex_index) index: u32) -> Vertex {
    var bary = vec3f(0);
    bary[index % 3u] = 1.0;
    let p = vec4f(position, 1);
    let d = dot(camera.distance, p);
    let w = select(1.0, d, camera.planes.w != 0.0);
    // Independent rounding of slope and intercept can move both planes.
    // Preserve exact endpoint identities and leave crossings to the clipper.
    let z = (d - camera.planes.x) * camera.planes.z;
    let near_z = select(z, 0.0, d == camera.planes.x);
    let clip_z = select(near_z, w, d == camera.planes.y);
    let clip = vec4f(dot(camera.clip_x, p), dot(camera.clip_y, p), clip_z, w);
    return Vertex(clip, normal, bary, normal, camera.planes.y - d);
}

// Metal can round w * reciprocal(w) below 1 even with clip.z == w.
// Test the perspective-correct signed distance without biasing the depth
// or shifting the intersection of a triangle with the far plane.
fn exclude_far(v: Vertex) {
    if v.far_distance <= 0.0 {
        discard;
    }
}

// The sRGB attachment performs the sole transfer conversion.
@fragment fn flat_face(v: Vertex) -> @location(0) vec4f {
    exclude_far(v);
    return vec4f(0.5 * (v.face_normal + 1.0), 1);
}

@fragment fn shaded(v: Vertex) -> @location(0) vec4f {
    exclude_far(v);
    return vec4f(0.5 * (normalize(v.normal) + 1.0), 1);
}

@fragment fn wire(v: Vertex) -> @location(0) vec4f {
    // Affine barycentric distance / gradient magnitude gives Euclidean pixels.
    let dx = dpdx(v.bary);
    let dy = dpdy(v.bary);
    let edge = any(v.bary <= 0.5 * sqrt(dx * dx + dy * dy));
    // Write depth even inside the triangle to occlude more distant edges.
    exclude_far(v);
    return vec4f(vec3f(select(0.125, 1.0, edge)), 1);
}
