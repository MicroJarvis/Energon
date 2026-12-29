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
    @location(5) @interpolate(flat) face: u32,
}

@vertex fn opaque_vs(@location(0) a: vec3f, @location(1) b: vec3f, @location(2) c: vec3f,
                     @location(3) normal: vec3f, @location(4) plane: vec4f,
                     @location(5) residual: vec4f, @location(6) center: vec2f,
                     @builtin(instance_index) face: u32,
                     @builtin(vertex_index) index: u32) -> OpaqueVertex {
    let p = vec4f(array(a, b, c)[index % 3u], 1);
    let perspective = camera.planes.w != 0.0;
    let w = select(1.0, -p.z, perspective);
    // Keep the clipper safely in front of the eye. Deciding [near,far) below avoids
    // snapping a sloping plane's intersection with a clip plane to the grid.
    let z = select(0.0, 0.5 * camera.planes.x, perspective);
    let clip = vec4f(dot(camera.clip_x, p), dot(camera.clip_y, p), z, w);
    return OpaqueVertex(clip, normal, plane, center, residual, index / 3u, face);
}

// Each coefficient is a sum of two binary32 values. Pixel offsets are
// integers (the viewport limit is 65535). Accumulate their products in
// base 2^16, with the units digit worth 2^-149. This keeps even the
// low-part products exact through cancellation, independent of fast math.
// 277 bits for finite f32, 16 for the offset, 3 for six signed terms.
struct Accumulator {
    digits: array<i32, 19>,
    top: i32,
}

fn accumulate(a: ptr<function, Accumulator>, x: f32, offset: i32) {
    let bits = bitcast<u32>(x);
    let exp = (bits >> 23u) & 255u;
    let m = (bits & 0x7fffffu) | select(0u, 0x800000u, exp != 0u);
    let factor = u32(abs(offset));
    let sign = select(1, -1, (offset < 0) != (bits >= 0x80000000u));
    let base = max(1u, exp) - 1u;
    let i = base >> 4u;
    let s = base & 15u;
    let lo = m * factor;
    let hi = (((m >> 16u) * factor) + (((m & 65535u) * factor) >> 16u)) >> 16u;
    (*a).digits[i] += sign * i32((lo << s) & 65535u);
    (*a).digits[i+1u] += sign * i32((lo >> (16u - s)) & 65535u);
    (*a).digits[i+2u] += sign * i32((((lo >> 16u) >> (16u - s)) | (hi << s)) & 65535u);
    (*a).digits[i+3u] += sign * i32(hi >> (16u - s));
}

fn digit(a: ptr<function, Accumulator>, i: i32) -> u32 {
    if i < 0 || i >= 19 { return 0u; }
    return u32((*a).digits[i]);
}

// Read a 16-bit window starting at any bit, zero-extending at both ends.
fn window(a: ptr<function, Accumulator>, bit: i32) -> u32 {
    let i = bit >> 4u;
    let s = u32(bit & 15);
    return ((digit(a, i) >> s) | (digit(a, i+1) << (16u-s))) & 65535u;
}

// Propagate signed carries once. Return the leading 31 bits, or zero
// for nonpositive values. Neither a negative divisor nor a point behind
// the camera can yield a visible front-facing sample.
fn normalize_sum(a: ptr<function, Accumulator>) -> u32 {
    var carry = 0;
    var top = -1;
    for (var i = 0; i < 19; i++) {
        let d = (*a).digits[i] + carry;
        carry = d >> 16u;
        (*a).digits[i] = d & 65535;
        if (d & 65535) != 0 { top = i; }
    }
    if carry < 0 || top < 0 { return 0u; }
    let bit = 16 * top + 31 - i32(countLeadingZeros(digit(a, top)));
    (*a).top = bit;
    return (window(a, bit-15) << 15u) | (window(a, bit-30) & 32767u);
}

// Compare N with D * (2q+1) * 2^(e-24) using all digits, including
// those below the leading window. The highest differing digit wins.
// The multiplier has 25 bits; splitting its carry avoids u32 overflow.
fn above(n: ptr<function, Accumulator>, d: ptr<function, Accumulator>,
         m: u32, e: i32, tie_up: bool) -> bool {
    var carry = 0u;
    var up = tie_up;
    for (var i = min(0, (24-e) >> 4u); i < 21; i++) {
        let a = digit(d, i);
        let product = a * (m & 65535u) + (carry & 65535u);
        carry = a * (m >> 16u) + (product >> 16u) + (carry >> 16u);
        let rhs = product & 65535u;
        let lhs = window(n, 16*i + e - 24);
        if lhs != rhs { up = lhs > rhs; }
    }
    return up;
}

fn plane_depth(p: vec4f, r: vec4f, xy: vec2i, perspective: bool) -> u32 {
    var n: Accumulator;
    var d: Accumulator;
    accumulate(&n, p.w, 1);
    accumulate(&n, r.w, 1);
    accumulate(&d, p.z, 1);
    accumulate(&d, r.z, 1);
    if perspective {
        accumulate(&d, p.x, -xy.x);
        accumulate(&d, r.x, -xy.x);
        accumulate(&d, p.y, -xy.y);
        accumulate(&d, r.y, -xy.y);
    } else {
        accumulate(&n, p.x, xy.x);
        accumulate(&n, r.x, xy.x);
        accumulate(&n, p.y, xy.y);
        accumulate(&n, r.y, xy.y);
    }
    var a = normalize_sum(&n);
    let b = normalize_sum(&d);
    if a == 0u || b == 0u { return 0u; }
    var e = n.top - d.top;
    if a < b {
        a *= 2u;
        e -= 1;
    }
    if e < -127 || e > 127 { return 0u; }
    // The only subnormal-range quotient that can pass the normal near
    // clip rounds up across (2^24 - 1) * 2^-150 to the minimum normal.
    if e == -127 {
        return select(0u, 0x00800000u, above(&n, &d, 0xffffffu, -126, true));
    }
    // Truncating 31-bit heads perturbs the normalized 24-bit quotient
    // by less than 1/32 ulp. Only its nearest half-integer needs testing.
    var q = 0u;
    for (var i = 0; i < 24; i++) {
        q <<= 1u;
        if a >= b {
            a -= b;
            q += 1u;
        }
        a <<= 1u;
    }
    if above(&n, &d, 2u*q + 1u, e, (q & 1u) != 0u) {
        q += 1u;
    }
    return (u32(e + 126) << 23u) + q;
}

@fragment fn opaque(v: OpaqueVertex) -> Surface {
    let xy = vec2i(v.position.xy - v.center);
    let bits = plane_depth(v.plane, v.residual, xy, camera.planes.w != 0.0);
    return resolve_surface(v, bits);
}

fn resolve_surface(v: OpaqueVertex, bits: u32) -> Surface {
    let d = bitcast<f32>(bits);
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

// Only planes whose packing is not lossless enter this pass. No depth
// test, near/far rejection or Gaussian termination precedes this append.
struct Sample {
    face: u32,
    pixel: u32,
    bits: u32,
}
struct Queries {
    count: atomic<u32>,
    overflow: atomic<u32>,
    samples: array<Sample>,
}
@group(0) @binding(1) var<storage, read_write> queries: Queries;
@group(0) @binding(2) var<storage, read> patches: array<Sample>;

fn address(v: OpaqueVertex) -> u32 {
    return (u32(v.position.y) << 16u) | u32(v.position.x);
}

@fragment fn collect(v: OpaqueVertex) -> Surface {
    let index = atomicAdd(&queries.count, 1u);
    if index < arrayLength(&queries.samples) {
        let xy = vec2i(v.position.xy - v.center);
        let bits = plane_depth(v.plane, v.residual, xy, camera.planes.w != 0.0);
        queries.samples[index] = Sample(v.face, address(v), bits);
    } else {
        atomicStore(&queries.overflow, 1u);
    }
    return Surface(vec4u(0u), 0.5);
}

// Re-run all faces in submission order. Substitute a corrected distance
// before clipping, band selection, hardware depth and Gaussian blending.
@fragment fn corrected(v: OpaqueVertex) -> Surface {
    let pixel = address(v);
    var lo = 0u;
    var hi = arrayLength(&patches);
    while lo < hi {
        let mid = lo + (hi - lo) / 2u;
        let p = patches[mid];
        if p.face == v.face && p.pixel == pixel {
            return resolve_surface(v, p.bits);
        }
        if p.face < v.face || (p.face == v.face && p.pixel < pixel) {
            lo = mid + 1u;
        } else {
            hi = mid;
        }
    }
    let xy = vec2i(v.position.xy - v.center);
    return resolve_surface(v, plane_depth(v.plane, v.residual, xy, camera.planes.w != 0.0));
}
