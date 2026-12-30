//! Synthetic registered backrest. The reference is a continuous circular
//! arc integrated analytically, independent of the proxy triangulation,
//! closest-point search, barycentric coordinates and deformation gradient.
use super::*;
use std::time::Instant;

const W: usize = 250;
const H: usize = 400;
const N: usize = W * H * 10;
const SEED: u64 = 0x56_2026_1230;

// Flat lower 40 cm, 80 cm arc blending to a rigid upper 40 cm panel.
fn bend([x, y, h]: [f64; 3]) -> [f64; 3] {
    if y <= 0.4 {
        return [x, y, h];
    }
    let radius = 0.8 / 10f64.to_radians();
    let (s, c) = ((y - 0.4).min(0.8) / radius).sin_cos();
    let upper = (y - 1.2).max(0.);
    [
        x,
        0.4 + (radius - h) * s + upper * c,
        radius * (1. - c) + h * c + upper * s,
    ]
}

fn stats(label: &str, mut errors: Vec<f64>) {
    let d = 1f64.hypot(f64::from(1.6f32));
    assert_eq!(errors.len(), N);
    assert!(errors.iter().all(|e| e.is_finite()));
    errors.sort_unstable_by(f64::total_cmp);
    let meters = [errors[N / 2 - 1], errors[95 * N / 100 - 1], errors[N - 1]];
    println!(
        "X01 {label} D_m={d:.15} p50_p95_max_m={meters:?} p50_p95_max_percent_D={:?}",
        meters.map(|e| e * 100. / d)
    );
    assert!(meters[1] <= 0.002 * d);
    assert!(meters[2] <= 1e-4 * d);
}

#[test]
#[ignore = "X01 200k triangles and one million registered SH3 Gaussians"]
fn million_sh3() {
    let start = Instant::now();
    let points: Vec<_> = (0..(W + 1) * (H + 1))
        .map(|i| [(i % (W + 1)) as f32 / 250., (i / (W + 1)) as f32 / 250., 0.])
        .collect();
    let faces: Vec<_> = (0..W * H)
        .flat_map(|i| {
            let a = (i + i / W) as u32;
            let b = a + W as u32 + 1;
            [[a, a + 1, b], [b, a + 1, b + 1]]
        })
        .collect();
    let mut seed = SEED;
    let mut random = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 32) as f64 + 0.5) / 4294967296.
    };
    let truth: Vec<_> = (0..N)
        .map(|i| {
            let cell = i / 10;
            [
                ((cell % W) as f64 + random()) / 250.,
                ((cell / W) as f64 + random()) / 250.,
                (random() - 0.5) * 0.0014,
            ]
        })
        .collect();
    let splats: Vec<_> = truth.iter().map(|p| p.map(|x| x as f32)).collect();
    let (store, mut reg) = scene(surface(&points, &faces), cloud(&splats));
    reg.max_distance_m = 0.00071;
    println!(
        "X01 vertices={} faces={} SH3={N} seed={SEED:#x} reference=flat+circular_arc_10deg",
        points.len(),
        faces.len()
    );
    let root = store.snapshot();
    let binding = bind(&root, reg).unwrap();
    let version = binding.version();
    binding.check(&root, version, binding.rows()).unwrap();
    for (row, p) in binding.rows().iter().zip(&splats) {
        // On this plane the projection must be vertical. A wrong face
        // cannot pass by storing a compensating tangential displacement.
        assert!(row.offset_m[0].abs().max(row.offset_m[1].abs()) < 1e-15);
        assert!((row.offset_m[2] - f64::from(p[2])).abs() < 1e-17);
    }
    let rebuilt = binding.reconstruct(&root, version).unwrap();
    stats(
        "bind",
        rebuilt
            .into_iter()
            .zip(&truth)
            .map(|(a, p)| error(a, *p))
            .collect(),
    );
    let bound = start.elapsed();
    let edits: Vec<_> = points
        .iter()
        .enumerate()
        .map(|(i, p)| (i as u32, bend(p.map(f64::from)).map(|x| x as f32)))
        .collect();
    use energon_domain::selection::{Domain, SelectionIndex};
    let vertices = SelectionIndex::at(&root, reg.mesh, Domain::Vertex)
        .unwrap()
        .explicit(0..(101 * (W + 1)) as u32)
        .unwrap();
    let gaussians = SelectionIndex::at(&root, reg.gs, Domain::Gaussian)
        .unwrap()
        .explicit(0..250_000)
        .unwrap();
    let gate = Instant::now();
    let result = follow_checked(
        &store,
        Some(&binding),
        version,
        Driver::Positions(&edits),
        Fixed {
            vertices: Some(&vertices),
            gaussians: Some(&gaussians),
        },
        OPTIONS,
    )
    .unwrap();
    println!("X01 gate={:?} report={:?}", gate.elapsed(), result.report);
    assert_eq!(result.report.fixed_vertices, 25351);
    assert_eq!(result.report.fixed_gaussians, 250_000);
    assert!(
        result
            .report
            .coverage
            .iter()
            .all(|c| c.status == Status::Checked && c.checked == c.required)
    );
    assert_eq!(result.active, N);
    let after = store.snapshot();
    let Object::Gaussians(g) = after.state().objects().get(reg.gs).unwrap() else {
        unreachable!()
    };
    let errors = splats
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let actual = g.center(i as u32).unwrap();
            if p[1] <= 0.4 {
                assert_eq!(actual, *p);
            }
            error(actual.map(f64::from), bend(truth[i]))
        })
        .collect();
    stats("follow", errors);
    println!(
        "X01 stored_max_rounding_m={} through_bind={bound:?} total={:?}",
        result.max_error_m,
        start.elapsed()
    );
}
