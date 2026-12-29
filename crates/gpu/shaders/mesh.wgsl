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

struct OpaqueVertex {
    @builtin(position) position: vec4f,
    @location(0) @interpolate(flat) normal: vec3f,
    @location(1) @interpolate(flat) plane: vec4f,
    @location(2) @interpolate(flat) center: vec2f,
    @location(3) @interpolate(flat) residual: vec4f,
    @location(4) @interpolate(flat) band: u32,
}

@vertex fn opaque_vs(@location(0) a: vec3f, @location(1) b: vec3f, @location(2) c: vec3f,
                     @location(3) normal: vec3f, @location(4) plane: vec4f,
                     @location(5) residual: vec4f, @location(6) center: vec2f,
                     @builtin(vertex_index) index: u32) -> OpaqueVertex {
    let p = vec4f(array(a, b, c)[index % 3u], 1);
    let perspective = camera.planes.w != 0.0;
    let w = select(1.0, -p.z, perspective);
    // Keep the clipper safely in front of the eye. Deciding [near,far) below avoids
    // snapping a sloping plane's intersection with a clip plane to the grid.
    let z = select(0.0, 0.5 * camera.planes.x, perspective);
    let clip = vec4f(dot(camera.clip_x, p), dot(camera.clip_y, p), z, w);
    return OpaqueVertex(clip, normal, plane, center, residual, index / 3u);
}

// Split the arithmetic, never the final depth. Twelve significant bits
// in each high part let their product fit a 24-bit significand. Keep the
// low part separate across fast-math reassociation, as in G3 add_term.
fn split_add(x: f32, y: f32) -> vec2f {
    let high = bitcast<f32>(bitcast<u32>(x + y) & 0xfffff000u);
    let low = select((y - high) + x, (x - high) + y, abs(x) >= abs(y));
    return vec2f(high, bitcast<f32>(bitcast<u32>(low) & 0xfffffffeu));
}

@fragment fn opaque(v: OpaqueVertex) -> Surface {
    // Coverage uses hardware rasterization, but no interpolated attribute
    // contributes to depth. Solve n.z*d = k + w*offset at the pixel center.
    let xy = v.position.xy - v.center;
    let p = v.plane;
    let r = v.residual;
    let prod = bitcast<vec2f>(bitcast<vec2u>(p.xy * xy) & vec2u(0xfffff000u));
    let err = fma(p.xy, xy, -prod) + r.xy * xy;
    let offset = split_add(prod.x, prod.y);
    let tail = offset.y + (err.x + err.y);
    var d = 0.0;
    if camera.planes.w == 0.0 {
        if p.z <= 0.0 { discard; }
        let sum = split_add(p.w, offset.x);
        d = (sum.x + (sum.y + (r.w + tail))) / p.z;
    } else {
        let den = split_add(p.z, -offset.x);
        let low = den.y + (r.z - tail);
        if den.x + low <= 0.0 { discard; }
        let divisor = den.x + low;
        // Correct the coarse quotient with the residual of the plane equation.
        let q = bitcast<f32>(bitcast<u32>(p.w / divisor) & 0xfffff000u);
        let rem = fma(-q, den.x, p.w) + (r.w - q * low);
        d = q + rem / divisor;
    }
    // Positive normal f32 endpoints make this test reject nonfinite
    // values, negative distances and both out-of-range intervals.
    let bits = bitcast<u32>(d);
    if bits < bitcast<u32>(camera.planes.x) || bits >= bitcast<u32>(camera.planes.y) { discard; }

    // Distinct positive f32 distances can round to identical perspective
    // NDC. Use their ordered bit ranks as private depth keys instead. Each
    // band fits in [min_normal,1); public NDC is derived from d in unpack.
    let rank = bits - bitcast<u32>(camera.planes.x) - v.band * 0x3f000000u;
    if rank >= 0x3f000000u { discard; }
    let key = bitcast<f32>(rank + 0x00800000u);
    let rgb = 0.5 * (v.normal + 1.0);
    return Surface(bitcast<vec4u>(vec4f(rgb, d)), key);
}
