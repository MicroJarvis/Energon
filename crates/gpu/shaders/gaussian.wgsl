// SPDX-License-Identifier: MIT
// Two independent dispatches. The host builds the exact, sorted tile lists
// from the first dispatch before allocating the second one's index buffer.
struct Camera {
    clip_x: vec4f,
    clip_y: vec4f,
    distance: vec4f,
    planes: vec4f,
    viewport: vec4f, // width, height, selection mode, linear gray
}

struct Splat {
    // Camera-space center and derivative numerators evaluated in f64 by the host.
    center_alpha: vec4f,
    basis_x: vec4f,
    basis_y: vec4f,
    color_selected: vec4f,
}

struct Ellipse {
    center_depth_alpha: vec4f,
    // Lower triangular whitening transform and independent selection flag.
    inverse_selected: vec4f,
    color: vec4f,
}

struct Pixel {
    rgba: u32,
    expected_m: f32, // 0 iff no contribution
    selected: u32,
}

@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<storage, read> input_rows: array<Splat>;
@group(0) @binding(2) var<storage, read_write> ellipses: array<Ellipse>;
@group(0) @binding(3) var<storage, read_write> bounds: array<vec4u>;
@group(0) @binding(4) var<storage, read> tiles: array<u32>;
@group(0) @binding(5) var<storage, read_write> pixels: array<Pixel>;

fn pack_tile(t: vec2u) -> u32 {
    return t.x | (t.y << 16u);
}

@compute @workgroup_size(64)
fn project(@builtin(global_invocation_id) id: vec3u) {
    let i = id.x;
    if i >= arrayLength(&input_rows) { return; }
    let s = input_rows[i];
    let p = vec4f(s.center_alpha.xyz, 1.0);
    let d = dot(camera.distance, p);
    bounds[i] = vec4u(0u);
    if d < camera.planes.x || d >= camera.planes.y { return; }

    // Nonzero status means the projection cannot be represented safely.
    // Never collapse an invalid covariance to a colored point.
    bounds[i].w = 1u;
    let perspective = camera.planes.w;
    let w = select(1.0, d, perspective != 0.0);
    let size = camera.viewport.xy;
    let clip = vec2f(dot(camera.clip_x, p), dot(camera.clip_y, p));
    if any(abs(clip) > vec2f(1e12 * min(w, 1.0))) { return; }
    let ndc = clip / w;
    let center = (vec2f(1.0) + vec2f(ndc.x, -ndc.y)) * (size * 0.5);
    // Finish the perspective Jacobian and map to pixel coordinates.
    let a = s.basis_x.xyz * (0.5 * size.x / w);
    let b = s.basis_y.xyz * (-0.5 * size.y / w);
    if any(max(abs(a), abs(b)) > vec3f(1e8)) { return; }
    let sigma = vec2f(length(a), length(b));
    let lo = max(center - 3.0 * sigma, vec2f(0));
    let hi = min(center + 3.0 * sigma, size);
    if any(hi - lo <= vec2f(1e-3)) {
        bounds[i] = vec4u(0u);
        return;
    }

    // Cholesky of J*R*S*Sᵀ*Rᵀ*Jᵀ without subtracting nearly equal squares.
    let axis = a / sigma.x;
    let parallel = dot(axis, b);
    let normal = length(cross(axis, b));
    if normal <= 1e-6 * sigma.y { return; }
    let inverse = vec3f(1.0 / sigma.x, -parallel / sigma.x / normal, 1.0 / normal);
    ellipses[i] = Ellipse(vec4f(center, d, s.center_alpha.w),
                          vec4f(inverse, s.color_selected.w), s.color_selected);
    let start = vec2u(floor(lo / 16.0));
    let end = vec2u(ceil(hi / 16.0));
    bounds[i] = vec4u(bitcast<u32>(d) ^ 0x80000000u, pack_tile(start), pack_tile(end), 0u);
}

fn srgb(linear: vec3f) -> vec3f {
    let c = clamp(linear, vec3f(0), vec3f(1));
    return select(1.055 * pow(c, vec3f(1.0 / 2.4)) - 0.055,
                  12.92 * c, c <= vec3f(0.0031308));
}

// Compensated sums of nonnegative terms. Clear the low mantissa bit to
// force a rounded high part even under fast math. Carry the portion not
// absorbed by that step into the next iteration (and the final result).
struct Sum {
    high: vec4f,
    carry: vec4f,
}

fn add_term(sum: Sum, term: vec4f) -> Sum {
    let step = term + sum.carry;
    let rounded = bitcast<vec4f>(bitcast<vec4u>(sum.high + step) & vec4u(0xfffffffeu));
    let absorbed = max(rounded - sum.high, vec4f(0));
    return Sum(max(rounded, sum.high), step - absorbed);
}

// Match G2's signed-distance mapping, including its reserved clear code.
fn ndc_depth(d: f32) -> f32 {
    let p = camera.planes;
    let w = select(1.0, d, p.w != 0.0);
    let near_z = (d - p.x) * p.z / w;
    if near_z <= 0.5 { return near_z; }
    let delta = p.y - d;
    let gap = select(delta * p.z, (delta / p.y) * (p.x * p.z), p.w != 0.0);
    return min(1.0 - gap / w, bitcast<f32>(0x3f7fffffu));
}

@group(0) @binding(6) var opaque_layer: texture_2d<u32>;

fn accumulate(id: vec3u, tile: vec3u, mixed: bool, hybrid: bool, mesh: vec4f) {
    let size = vec2u(camera.viewport.xy);
    if any(id.xy >= size) { return; }
    let xy = vec2f(id.xy) + 0.5;
    let block = tile.y * ((size.x + 15u) / 16u) + tile.x;
    let index = id.y * size.x + id.x;
    var background = vec3f(camera.viewport.w);
    var surface = 1.0;
    if mixed {
        // The second dispatch starts with G2 sRGB8 + Depth32Float in each
        // invocation's own slot. Convert only covered pixels back to linear.
        surface = pixels[index].expected_m;
        if surface < 1.0 {
            let c = unpack4x8unorm(pixels[index].rgba).rgb;
            background = select(pow((c + 0.055) / 1.055, vec3f(2.4)),
                                c / 12.92, c <= vec3f(0.04045));
        }
    }
    if hybrid && mesh.w > 0.0 {
        background = mesh.rgb;
    }
    var weighted: Sum; // (RGB, distance from first contributor)
    var opacity: Sum; // x only
    var transmittance = 1.0;
    var first = 0.0;
    var last = 0.0;
    var mask = 0u;
    for (var k = tiles[block]; k < tiles[block + 1u]; k++) {
        let e = ellipses[tiles[k]];
        // U1 compares the actual view distances. Even when far/near is
        // large, adjacent centers can have distinct d and identical NDC.
        // Do not drop a faint tail or the transmitted surface color.
        if hybrid && (transmittance == 0.0 || (mesh.w > 0.0 && e.center_depth_alpha.z >= mesh.w)) {
            break;
        }
        let stopped = !hybrid && transmittance < 1.0 / 255.0;
        // Mesh wins equal depths. Test each sorted splat, never its mean.
        if mixed && (stopped || (surface < 1.0 && ndc_depth(e.center_depth_alpha.z) >= surface)) {
            break;
        }
        // A3 uses the *unoccluded* union of selected contributions.
        if stopped {
            if camera.viewport.z == 0.0 || mask != 0u { break; }
            if e.inverse_selected.w == 0.0 { continue; }
        }
        let offset = xy - e.center_depth_alpha.xy;
        let inv = e.inverse_selected.xyz;
        let uv = vec2f(offset.x * inv.x, dot(offset, inv.yz));
        let r2 = dot(uv, uv);
        if r2 > 9.0 { continue; }
        let alpha = e.center_depth_alpha.w * exp(-0.5 * r2);
        if e.inverse_selected.w != 0.0 && alpha >= 0.5 && mask == 0u {
            // One-based dense row of the nearest visible selected hit.
            mask = select(1u, tiles[k] + 1u, mixed);
        }
        if stopped { continue; }
        let contribution = transmittance * alpha;
        if contribution > 0.0 {
            last = e.center_depth_alpha.z;
            if first == 0.0 { first = last; }
            weighted = add_term(weighted, contribution * vec4f(e.color.xyz, last - first));
            opacity = add_term(opacity, vec4f(contribution, 0, 0, 0));
            // T = 1 - sum(T_i * alpha_i). Tiny alpha must not round away in 1-alpha.
            transmittance = max(0.0, (1.0 - opacity.high.x) - opacity.carry.x);
        }
    }
    let result = weighted.high + weighted.carry;
    let weight = opacity.high.x + opacity.carry.x;
    var mean = 0.0;
    if weight > 0.0 { mean = clamp(first + result.w / weight, first, last); }
    let color = srgb(result.xyz + transmittance * background);
    if hybrid {
        // Reuse the two diagnostic words for the nearest contributor and
        // its class (0 clear, 1 mesh, 2 Gaussian), independent of opacity.
        mean = select(mesh.w, first, first > 0.0);
        mask = select(select(0u, 1u, mesh.w > 0.0), 2u, first > 0.0);
    }
    pixels[index] = Pixel(pack4x8unorm(vec4f(color, 1)), mean, mask);
}

@compute @workgroup_size(16, 16)
fn blend(@builtin(global_invocation_id) id: vec3u, @builtin(workgroup_id) tile: vec3u) {
    accumulate(id, tile, false, false, vec4f(0));
}

@compute @workgroup_size(16, 16)
fn composite(@builtin(global_invocation_id) id: vec3u, @builtin(workgroup_id) tile: vec3u) {
    accumulate(id, tile, true, false, vec4f(0));
}

@compute @workgroup_size(16, 16)
fn hybrid_blend(@builtin(global_invocation_id) id: vec3u, @builtin(workgroup_id) tile: vec3u) {
    if any(id.xy >= vec2u(camera.viewport.xy)) { return; }
    let mesh = bitcast<vec4f>(textureLoad(opaque_layer, id.xy, 0));
    accumulate(id, tile, false, true, mesh);
}
