//! N1, independent of the downstream deformation solvers.
use energon_core::{Column, StorageError};
use energon_domain::{
    GaussianColumns, Gaussians, Mesh, MeshColumns, Object, Scene,
    weight_field::{
        Constraints, Error,
        Mode::{self, *},
        Region, Sample, WeightField,
    },
};
use std::array::from_fn;

fn mesh(points: &[[f32; 3]], triangles: &[[u32; 3]]) -> Mesh {
    Mesh::new(MeshColumns {
        positions: from_fn(|i| {
            Column::from_slice(&points.iter().map(|p| p[i]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(triangles.as_flattened()),
        ..Default::default()
    })
    .unwrap()
}

fn gs(points: &[[f32; 3]]) -> Gaussians {
    let zero = Column::filled(points.len(), 0.);
    Gaussians::new(
        3,
        GaussianColumns {
            centers: from_fn(|i| {
                Column::from_slice(&points.iter().map(|p| p[i]).collect::<Vec<_>>())
            }),
            rotations_wxyz: from_fn(|i| {
                if i == 0 {
                    Column::filled(points.len(), 1.)
                } else {
                    zero.clone()
                }
            }),
            log_scales: from_fn(|_| Column::filled(points.len(), -5.)),
            sh_dc: from_fn(|_| zero.clone()),
            sh_rest: vec![zero.clone(); 45],
            opacity_logits: zero,
        },
    )
    .unwrap()
}

fn spec(mode: Mode) -> Constraints<'static> {
    Constraints {
        mode,
        radius_m: 4.,
        controls: &[0],
        fixed: &[],
    }
}

const SQUARE: [[f32; 3]; 4] = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [1., 1., 0.]];
const FACES: [[u32; 3]; 2] = [[0, 1, 2], [1, 3, 2]];

fn exact(s: Sample, w: f64) {
    assert_eq!(s.weight.to_bits(), w.to_bits());
    assert_eq!(s.gradient.map(f64::to_bits), [0; 3]);
}

#[test]
fn hard_constraints_and_support_endpoints() {
    let m = mesh(&SQUARE, &FACES);
    for mode in [Euclidean, Geodesic] {
        let field = WeightField::mesh(
            &m,
            Constraints {
                controls: &[0, 0],
                fixed: &[3],
                ..spec(mode)
            },
        )
        .unwrap();
        exact(field.sample(0).unwrap(), 1.);
        exact(field.sample(3).unwrap(), 0.);
        for v in [1, 2] {
            let s = field.sample(v).unwrap();
            assert_eq!(s.region(), Region::Transition);
            assert!(s.gradient.into_iter().any(|a| a != 0.));
        }
        let field = WeightField::mesh(
            &m,
            Constraints {
                radius_m: 1.,
                ..spec(mode)
            },
        )
        .unwrap();
        for v in 1..4 {
            exact(field.sample(v).unwrap(), 0.);
        }
        for x in [0., 1., 1.1] {
            let eval = |dx: f64| field.evaluate([x + dx, 0., 0.], Some(1)).unwrap();
            exact(eval(0.), if x == 0. { 1. } else { 0. });
            let h = 1e-6;
            assert!(((eval(h).weight - eval(-h).weight) / (2. * h)).abs() < 1e-9);
        }
    }
}

#[test]
fn rejects_invalid_inputs_and_reused_slots() {
    let m = mesh(&SQUARE, &FACES);
    for mode in [Euclidean, Geodesic] {
        let base = spec(mode);
        let err = |s| WeightField::mesh(&m, s).err();
        assert_eq!(
            err(Constraints {
                controls: &[],
                ..base
            }),
            Some(Error::EmptyControl)
        );
        assert_eq!(
            err(Constraints {
                fixed: &[3, 0],
                ..base
            }),
            Some(Error::Conflict(0))
        );
        assert_eq!(
            err(Constraints {
                controls: &[4],
                ..base
            }),
            Some(Error::Storage(StorageError::OutOfBounds))
        );
        for radius_m in [
            0.,
            -0.,
            -1.,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::from_bits(1),
        ] {
            assert_eq!(
                err(Constraints { radius_m, ..base }),
                Some(Error::InvalidRadius)
            );
        }
        let field = WeightField::mesh(&m, base).unwrap();
        for v in [f64::INFINITY, f64::NAN] {
            assert_eq!(field.evaluate([0., v, 0.], Some(1)), Err(Error::NonFinite));
            let mut invalid = SQUARE;
            invalid[2][0] = v as f32;
            assert_eq!(
                WeightField::mesh(&mesh(&invalid, &FACES), base).err(),
                Some(Error::NonFinite)
            );
        }
    }
    let mut scene = Scene::default();
    let old = scene.insert(Object::Mesh(m.clone())).unwrap();
    scene.remove(old).unwrap();
    let current = scene.insert(Object::Gaussians(gs(&SQUARE))).unwrap();
    assert_eq!(current.slot(), old.slot());
    assert_ne!(old.generation(), current.generation());
    assert_eq!(
        WeightField::at(&scene, old, spec(Euclidean)).err(),
        Some(Error::Storage(StorageError::StaleHandle))
    );
    assert_eq!(
        WeightField::at(&scene, current, spec(Geodesic)).err(),
        Some(Error::MissingBinding)
    );
    let other = Scene::default();
    assert!(WeightField::at(&other, current, spec(Euclidean)).is_err());
    let mut g = gs(&SQUARE);
    g.delete(0).unwrap();
    assert_eq!(
        WeightField::gaussians(&g, spec(Euclidean)).err(),
        Some(Error::Storage(StorageError::InactiveRow))
    );
    let mut p = SQUARE;
    p[3] = p[0];
    assert_eq!(
        WeightField::gaussians(
            &gs(&p),
            Constraints {
                fixed: &[3],
                ..spec(Euclidean)
            }
        )
        .err(),
        Some(Error::Conflict(3))
    );
    p[2][0] = f32::NAN;
    assert_eq!(
        WeightField::gaussians(&gs(&p), spec(Euclidean)).err(),
        Some(Error::NonFinite)
    );
    assert_eq!(
        WeightField::mesh(&mesh(&SQUARE, &[[0, 1, 1]]), spec(Geodesic)).err(),
        Some(Error::InvalidSurface)
    );
}

#[test]
fn geodesic_seams_are_vertex_barriers_even_at_a_single_split_corner() {
    let mut marked = mesh(&SQUARE, &FACES);
    marked.mark_seam(1).unwrap();
    let mut c = mesh(&SQUARE, &FACES).columns().clone();
    c.face_materials = Some(Column::from_slice(&[1, 2]));
    let material = Mesh::new(c).unwrap();
    let mut c = mesh(&SQUARE, &FACES).columns().clone();
    c.uv_sets.push([
        Column::from_slice(&[0., 1., 0., 0., 1., 0.]),
        Column::filled(6, 0.),
    ]);
    let uv = Mesh::new(c).unwrap();
    for m in [marked, material, uv] {
        let field = WeightField::mesh(&m, spec(Geodesic)).unwrap();
        exact(field.sample(0).unwrap(), 1.);
        for v in 1..4 {
            let s = field.sample(v).unwrap();
            assert_eq!(s.distance, None);
            exact(s, 0.);
        }
        assert_eq!(
            WeightField::mesh(
                &m,
                Constraints {
                    controls: &[2],
                    ..spec(Geodesic)
                }
            )
            .err(),
            Some(Error::Conflict(2))
        );
    }
    let m = mesh(&SQUARE, &FACES);
    let f = WeightField::mesh(
        &m,
        Constraints {
            fixed: &[1, 2],
            ..spec(Geodesic)
        },
    )
    .unwrap();
    for v in 1..4 {
        exact(f.sample(v).unwrap(), 0.);
    }
    assert_eq!(f.sample(3).unwrap().distance, None);
}

#[test]
fn disconnected_coincident_shells_pinches_and_folded_narrow_gap() {
    let mut p = vec![];
    for (x, z) in [(0., 0.), (2., 0.), (2., 0.0001), (0., 0.0001), (0., 0.)] {
        p.extend([[x, 0., z], [x, 1., z]]);
    }
    p.push([-1., 0., 0.]);
    let triangles = [
        [0, 2, 1],
        [1, 2, 3],
        [2, 4, 3],
        [3, 4, 5],
        [4, 6, 5],
        [5, 6, 7],
        [8, 9, 10],
    ];
    let m = mesh(&p, &triangles);
    let e = WeightField::mesh(&m, spec(Euclidean)).unwrap();
    let g = WeightField::mesh(&m, spec(Geodesic)).unwrap();
    assert!(e.sample(6).unwrap().weight > 0.99);
    assert!(g.sample(6).unwrap().distance.unwrap().metres > 4.);
    exact(g.sample(6).unwrap(), 0.);
    exact(g.sample(8).unwrap(), 0.);
    assert_eq!(g.sample(8).unwrap().distance, None);
    let s = gs(&[p[8]]);
    assert_eq!(g.center(&s, 0, None), Err(Error::MissingBinding));
    exact(g.center(&s, 0, Some(8)).unwrap(), 0.);
    exact(g.center(&s, 0, Some(0)).unwrap(), 1.);
    let pinch = mesh(&p, &[[0, 2, 1], [1, 10, 8]]);
    let field = WeightField::mesh(&pinch, spec(Geodesic)).unwrap();
    for id in [1, 8, 10] {
        exact(field.sample(id).unwrap(), 0.);
    }
}

#[test]
fn deterministic_relabel_reorder_rotate_signed_zero_and_equal_paths() {
    let a = mesh(&SQUARE, &FACES);
    let perm = [2u32, 3, 1, 0];
    let mut points = SQUARE;
    for i in 0..4 {
        points[perm[i] as usize] = SQUARE[i].map(|x| if x == 0. { -0. } else { x });
    }
    let b = mesh(&points, &[[2, 1, 3], [1, 2, 0]].map(|f| f.map(|i| perm[i])));
    for mode in [Geodesic, Euclidean] {
        for controls in [&[0u32][..], &[1, 2], &[0, 1, 2]] {
            let remap = controls
                .iter()
                .rev()
                .map(|&i| perm[i as usize])
                .collect::<Vec<_>>();
            let first = WeightField::mesh(
                &a,
                Constraints {
                    controls,
                    ..spec(mode)
                },
            )
            .unwrap();
            let second = WeightField::mesh(
                &b,
                Constraints {
                    controls: &remap,
                    ..spec(mode)
                },
            )
            .unwrap();
            for (v, &id) in perm.iter().enumerate() {
                let x = first.sample(v as u32).unwrap();
                let y = second.sample(id).unwrap();
                assert_eq!(x.weight.to_bits(), y.weight.to_bits());
                assert_eq!(x.gradient.map(f64::to_bits), y.gradient.map(f64::to_bits));
                assert_eq!(
                    x.distance.unwrap().metres.to_bits(),
                    y.distance.unwrap().metres.to_bits()
                );
                assert_eq!(
                    x.distance.unwrap().gradient.map(f64::to_bits),
                    y.distance.unwrap().gradient.map(f64::to_bits)
                );
            }
        }
    }
}

#[test]
fn analytic_spatial_gradients_match_central_differences() {
    let m = mesh(&SQUARE, &FACES);
    let h = 1e-5;
    for mode in [Euclidean, Geodesic] {
        let mut max_w = 0f64;
        let mut max_d = 0f64;
        let mut axes = 0;
        for controls in [&[0][..], &[0, 2]] {
            let field = WeightField::mesh(
                &m,
                Constraints {
                    controls,
                    fixed: &[3],
                    ..spec(mode)
                },
            )
            .unwrap();
            for i in 1..=1024 {
                let t = i as f64 / 1025.;
                let point = [0.05 + 0.9 * t, 0.22 + 0.4 * t, 0.12 * (8. * t).cos()];
                let sample = |x| field.evaluate(x, Some(1)).unwrap();
                let s = sample(point);
                assert_eq!(s.region(), Region::Transition);
                for axis in 0..3 {
                    let delta = |dx| {
                        let mut x = point;
                        x[axis] += dx;
                        sample(x)
                    };
                    let (a, b) = (delta(h), delta(-h));
                    let dw = (a.weight - b.weight) / (2. * h);
                    let dd = (a.distance.unwrap().metres - b.distance.unwrap().metres) / (2. * h);
                    max_w = max_w.max((dw - s.gradient[axis]).abs());
                    max_d = max_d.max((dd - s.distance.unwrap().gradient[axis]).abs());
                    axes += 1;
                }
            }
        }
        println!("N1 {mode:?} axes={axes} h={h} max_abs_grad_w={max_w:e} max_abs_grad_d={max_d:e}");
        assert!(max_w < 1e-8 && max_d < 1e-8);
    }
}

#[test]
#[ignore = "full-size synthetic M04/X01 field evaluation, no solver or rendering"]
fn m04_x01_full_size_field_and_bound_centres() {
    for (case, nx, ny) in [("M04", 300u32, 250u32), ("X01", 400, 250)] {
        let width = nx + 1;
        let points = (0..=(ny))
            .flat_map(|j| {
                (0..=nx).map(move |i| [0.4 * i as f32 / nx as f32, 0.5 * j as f32 / ny as f32, 0.])
            })
            .collect::<Vec<_>>();
        let mut triangles = vec![];
        for j in 0..ny {
            for i in 0..nx {
                let a = j * width + i;
                triangles.extend([[a, a + 1, a + width], [a + 1, a + 1 + width, a + width]]);
            }
        }
        let m = mesh(&points, &triangles);
        let controls = (ny * width..(ny + 1) * width).collect::<Vec<_>>();
        let fixed = (0..width).collect::<Vec<_>>();
        let f = WeightField::mesh(
            &m,
            Constraints {
                controls: &controls,
                fixed: &fixed,
                radius_m: 0.6,
                ..spec(Geodesic)
            },
        )
        .unwrap();
        let mut samples = Vec::new();
        let mut max_error = 0f64;
        let mut drift = 0f64;
        let mut max_gradient = 0f64;
        for row in f.rows().iter().unwrap() {
            let s = f.sample(row).unwrap();
            let displacement_mm = 10. * s.weight;
            let y = row / width;
            if y == 0 {
                exact(s, 0.);
                drift = drift.max(displacement_mm);
            } else if y == ny {
                exact(s, 1.);
                max_error = max_error.max((10. - displacement_mm).abs());
            } else {
                assert_eq!(s.region(), Region::Transition);
            }
            assert!(s.weight.is_finite() && (0.0..=1.).contains(&s.weight));
            for g in s.gradient {
                assert!(g.is_finite());
                max_gradient = max_gradient.max(g.abs());
            }
            samples.push(s);
        }
        let mut centres = 0;
        if case == "X01" {
            centres = 1_000_000;
            let splats = gs(&points
                .iter()
                .copied()
                .cycle()
                .take(centres)
                .collect::<Vec<_>>());
            for row in 0..centres {
                let v = row % points.len();
                let s = f.center(&splats, row as u32, Some(v as u32)).unwrap();
                assert_eq!(s, samples[v]);
                if v >= ny as usize * width as usize {
                    assert_eq!(10. * s.weight, 10.);
                }
            }
        }
        println!(
            "N1 {case} vertices={} faces={} SH3_centres={centres} control={} fixed={} max_control_error_mm={max_error} fixed_drift_mm={drift} max_abs_grad={max_gradient} proxy_mismatches=0",
            points.len(),
            triangles.len(),
            controls.len(),
            fixed.len()
        );
    }
}

#[test]
fn dense_handles_retain_a_transition_on_both_asset_types() {
    let mut p = (0..256)
        .map(|i| [0., i as f32 / 1024., 0.])
        .collect::<Vec<_>>();
    p.push([1., 0., 0.]);
    let rows = (0..256).collect::<Vec<_>>();
    let m = mesh(&p, &[]);
    let g = gs(&p);
    let setup = Constraints {
        controls: &rows,
        ..spec(Euclidean)
    };
    let f = WeightField::mesh(&m, setup).unwrap();
    let a = f.sample(256).unwrap();
    assert_eq!(a.region(), Region::Transition);
    assert_eq!(
        a,
        WeightField::gaussians(&g, setup)
            .unwrap()
            .sample(256)
            .unwrap()
    );
    assert_eq!(a, f.center(&g, 256, None).unwrap());
    for i in rows {
        exact(f.sample(i).unwrap(), 1.);
    }
}

#[test]
fn single_ball_derivative_stays_finite_at_tiny_radii() {
    let m = mesh(&SQUARE, &FACES);
    for radius_m in [1e-300, 1e-307] {
        let field = WeightField::mesh(
            &m,
            Constraints {
                radius_m,
                ..spec(Euclidean)
            },
        )
        .unwrap();
        let x = radius_m * 1e-5;
        let t = x / radius_m;
        let expected = -20. * t * (1. - t).powi(3) / radius_m;
        let s = field.evaluate([x, 0., 0.], None).unwrap();
        assert_eq!(s.region(), Region::Transition);
        assert_eq!(s.gradient, [expected, 0., 0.]);
    }
}

#[test]
fn both_metrics_are_invariant_under_128_grid_permutations() {
    let points: [[f32; 3]; 16] = from_fn(|i| [(i % 4) as f32, (i / 4) as f32, 0.]);
    let mut faces = Vec::new();
    for i in (0..12).filter(|i| i % 4 != 3) {
        faces.extend([[i, i + 1, i + 4], [i + 1, i + 5, i + 4]]);
    }
    let mut seed = 73u32;
    let mut random = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed as usize
    };
    for mode in [Geodesic, Euclidean] {
        let mut reference = None;
        for round in 0..=128 {
            let mut ids: [u32; 16] = from_fn(|i| i as u32);
            let mut triangles = faces.clone();
            if round > 0 {
                for i in 1..ids.len() {
                    ids.swap(i, random() % (i + 1));
                }
                for i in 0..triangles.len() {
                    triangles[i].rotate_left(random() % 3);
                    if round % 2 == 1 {
                        triangles[i].reverse();
                    }
                    triangles.swap(i, random() % (i + 1));
                }
            }
            let mut vertices = points;
            for (i, &id) in ids.iter().enumerate() {
                vertices[id as usize] =
                    points[i].map(|x| if x == 0. && random() & 1 == 1 { -0. } else { x });
            }
            for tri in &mut triangles {
                *tri = tri.map(|i| ids[i as usize]);
            }
            let m = mesh(&vertices, &triangles);
            let mut controls = [ids[0], ids[3]];
            let mut fixed = [ids[12], ids[15]];
            if round % 2 == 1 {
                controls.reverse();
                fixed.reverse();
            }
            let field = WeightField::mesh(
                &m,
                Constraints {
                    controls: &controls,
                    fixed: &fixed,
                    ..spec(mode)
                },
            )
            .unwrap();
            let rows = ids.map(|v| {
                let s = field.sample(v).unwrap();
                let d = s.distance.unwrap();
                (
                    s.weight.to_bits(),
                    s.gradient.map(f64::to_bits),
                    d.metres.to_bits(),
                    d.gradient.map(f64::to_bits),
                )
            });
            assert_eq!(rows, *reference.get_or_insert(rows));
        }
        eprintln!("N1 {mode:?} 128 permutations x 16 rows bitwise equal");
    }
}
