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
    @location(3) distances: vec4f, // unadjusted z, w, f-d, positive view distance
}

// w - clip.z, evaluated without subtracting nearly equal clip coordinates.
// In perspective the slope is f/(f-n), so this gives n*(f-d)/(f-n).
fn from_far(distance: f32) -> f32 {
    let p = camera.planes;
    if p.w != 0.0 {
        return (distance / p.y) * (p.x * p.z);
    }
    return distance * p.z;
}

@vertex fn vs(@location(0) position: vec3f, @location(1) normal: vec3f,
              @builtin(vertex_index) index: u32) -> Vertex {
    var bary = vec3f(0);
    bary[index % 3u] = 1.0;
    let p = vec4f(position, 1);
    let d = dot(camera.distance, p);
    let w = select(1.0, d, camera.planes.w != 0.0);
    // Evaluate from the closer NDC endpoint to keep both planes exact.
    let near_z = (d - camera.planes.x) * camera.planes.z;
    let far_distance = camera.planes.y - d;
    var clip_z = near_z;
    if near_z > 0.5 * w {
        let gap = from_far(far_distance);
        clip_z = max(0.0, w - gap);
        // If the rounded coordinate understates the gap, take its immediate
        // predecessor. Otherwise a shallow crossing can lose samples before
        // the signed-distance test. Only the clipper uses this coordinate.
        if clip_z > 0.0 && w - clip_z < gap {
            clip_z = bitcast<f32>(bitcast<u32>(clip_z) - 1u);
        }
    }
    let clip = vec4f(dot(camera.clip_x, p), dot(camera.clip_y, p), clip_z, w);
    return Vertex(clip, normal, bary, normal, vec4f(near_z, w, far_distance, d));
}

struct Fragment {
    @location(0) color: vec4f,
    @builtin(frag_depth) depth: f32,
}

// The hardware divide can round an interior depth to 1 or a far endpoint
// below 1. Test the signed distance first. In the far half, divide the
// remaining distance by w before subtracting from 1. Interpolate both
// distances together so any common perspective normalization cancels.
fn fragment(v: Vertex, color: vec4f) -> Fragment {
    if v.distances.z <= 0.0 {
        discard;
    }
    let z = v.distances.x / v.distances.y;
    if z <= 0.5 {
        return Fragment(color, z);
    }
    let depth = 1.0 - from_far(v.distances.z) / v.distances.y;
    // Reserve exactly the clear code for uncovered samples, even when
    // the final Depth32Float rounding itself would produce 1.
    return Fragment(color, min(depth, bitcast<f32>(0x3f7fffffu)));
}

// The sRGB attachment performs the sole transfer conversion.
@fragment fn flat_face(v: Vertex) -> Fragment {
    return fragment(v, vec4f(0.5 * (v.face_normal + 1.0), 1));
}

@fragment fn shaded(v: Vertex) -> Fragment {
    return fragment(v, vec4f(0.5 * (normalize(v.normal) + 1.0), 1));
}

@fragment fn wire(v: Vertex) -> Fragment {
    // Affine barycentric distance / gradient magnitude gives Euclidean pixels.
    let dx = dpdx(v.bary);
    let dy = dpdy(v.bary);
    let edge = any(v.bary <= 0.5 * sqrt(dx * dx + dy * dy));
    // Write depth even inside the triangle to occlude more distant edges.
    return fragment(v, vec4f(vec3f(select(0.125, 1.0, edge)), 1));
}

struct Surface {
    @location(0) linear: vec4u,
    @builtin(frag_depth) depth: f32,
}

// Preserve the linear normal color and perspective-correct view distance
// without a transfer curve or an inverse of a quantized NDC value.
@fragment fn opaque(v: Vertex) -> Surface {
    let face = fragment(v, vec4f(0.5 * (v.face_normal + 1.0), 1));
    let d = clamp(v.distances.w, camera.planes.x,
                  bitcast<f32>(bitcast<u32>(camera.planes.y) - 1u));
    return Surface(bitcast<vec4u>(vec4f(face.color.rgb, d)), face.depth);
}
