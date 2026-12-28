use energon_core::Column;
use energon_domain::{
    ContractError, Mesh, MeshColumns, SourceTransform,
    mesh_diagnostics::sampling::{Direction, distance, identical_surface, wall},
    read_mesh_obj_bytes,
};

type Test = Result<(), String>;
fn ok<T, E: std::fmt::Debug>(v: Result<T, E>) -> Result<T, String> {
    v.map_err(|e| format!("{e:?}"))
}
fn mesh(p: &[[f32; 3]], f: &[[u32; 3]]) -> Result<Mesh, String> {
    ok(Mesh::new(MeshColumns {
        positions: std::array::from_fn(|i| {
            Column::from_slice(&p.iter().map(|x| x[i]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(f.as_flattened()),
        ..Default::default()
    }))
}
const BOX: [[u32; 3]; 12] = [
    [0, 2, 1],
    [0, 3, 2],
    [4, 5, 6],
    [4, 6, 7],
    [0, 1, 5],
    [0, 5, 4],
    [1, 2, 6],
    [1, 6, 5],
    [2, 3, 7],
    [2, 7, 6],
    [3, 0, 4],
    [3, 4, 7],
];
fn slab(left: f32, right: f32) -> [[f32; 3]; 8] {
    [
        [0., 0., 0.],
        [6., 0., 0.],
        [6., 6., 0.],
        [0., 6., 0.],
        [0., 0., left],
        [6., 0., right],
        [6., 6., right],
        [0., 6., left],
    ]
}

#[test]
fn plate_wedge_and_hollow_cavity() -> Test {
    for (right, thickness) in [(1., 1.), (4., 2.)] {
        let m = mesh(&slab(1., right), &BOX)?;
        let r = ok(wall(&m))?;
        assert_eq!(r.hits, 12);
        let w = r.minimum.ok_or("no hit")?;
        assert_eq!((w.source_face, w.target_face), (1, 3));
        assert_eq!(w.source_m, [2., 4., 0.]);
        assert_eq!(w.target_m, [2., 4., thickness]);
        assert_eq!(w.distance_m, thickness);
        assert_eq!(r.direction, Some([0., 0., 1.]));
    }
    let mut p = slab(6., 6.).to_vec();
    p.extend(slab(6., 6.).map(|v| v.map(|x| 1. + x * 2. / 3.)));
    let mut f = BOX.to_vec();
    f.extend(BOX.map(|[a, b, c]| [a + 8, c + 8, b + 8]));
    let r = ok(wall(&mesh(&p, &f)?))?;
    assert_eq!(r.hits, 24);
    let w = r.minimum.ok_or("missing cavity")?;
    assert_eq!(w.distance_m, 1.);
    assert_ne!(w.source_face < 12, w.target_face < 12);
    Ok(())
}

#[test]
fn winding_holes_deleted_rows_nonfinite_and_empty() -> Test {
    let mut f = BOX.to_vec();
    f.insert(0, [0, 0, 0]);
    let mut m = mesh(&slab(1., 1.), &f)?;
    assert_eq!(ok(wall(&m))?.degenerate, 1);
    assert_eq!(ok(identical_surface(&m, &m))?, None);
    ok(m.delete_face(0))?;
    let r = ok(wall(&m))?;
    assert_eq!(r.minimum.ok_or("no hit")?.source_face, 2);
    let mut other = mesh(&slab(1., 1.), &BOX)?;
    assert_eq!(ok(identical_surface(&m, &other))?, Some(false));
    ok(m.delete_face(1))?;
    let r = ok(wall(&m))?;
    assert_eq!((r.open, r.hits, r.minimum), (11, 0, None));
    for row in 2..13 {
        ok(m.delete_face(row))?;
    }
    let r = ok(distance(&m, &other))?;
    assert_eq!(r.b_to_a.live, 12);
    assert_eq!(r.b_to_a.samples, 0);
    assert!(r.symmetric.statistics.is_none());
    let flat = mesh(&slab(1., 1.), &[[0, 1, 1]])?;
    assert_eq!(ok(distance(&other, &flat))?.symmetric.samples, 0);
    let mut reversed = BOX.map(|[a, b, c]| [b, a, c]);
    assert_eq!(ok(wall(&mesh(&slab(1., 1.), &reversed)?))?.misses, 12);
    reversed[0] = BOX[0];
    assert_eq!(ok(wall(&mesh(&slab(1., 1.), &reversed)?))?.unoriented, 12);
    for x in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        ok(other.set_position(0, [x, 0., 0.]))?;
        assert!(matches!(
            wall(&other),
            Err(ContractError::NonFiniteValue { .. })
        ));
        for (a, b) in [(&other, &m), (&m, &other)] {
            assert!(matches!(
                distance(a, b),
                Err(ContractError::NonFiniteValue { .. })
            ));
        }
    }
    Ok(())
}

#[test]
fn extreme_scales_and_permutations_keep_both_witnesses() -> Test {
    for factor in [f32::from_bits(1), 1e-23, 1., 1e37] {
        let mut p = slab(1., 1.).map(|v| v.map(|x| x * factor));
        let q = p.map(|[x, y, z]| [x, y, z + factor * 3.]);
        let mut f = BOX;
        let a = mesh(&p, &f)?;
        let b = mesh(&q, &f)?;
        let w = ok(wall(&a))?.minimum.ok_or("no hit")?;
        assert!((w.distance_m / f64::from(factor) - 1.).abs() < 8. * f64::EPSILON);
        let stats = ok(distance(&a, &b))?.symmetric.statistics.ok_or("empty")?;
        for x in p.as_flattened_mut() {
            if *x == 0. {
                *x = -0.;
            }
        }
        f.reverse();
        for face in &mut f {
            face.rotate_left(1);
        }
        let a = mesh(&p, &f)?;
        let b = mesh(&q, &f)?;
        let v = ok(wall(&a))?.minimum.ok_or("no hit")?;
        assert_eq!(
            (v.distance_m, v.source_m, v.target_m),
            (w.distance_m, w.source_m, w.target_m)
        );
        assert_eq!(
            (v.source_face, v.target_face),
            (11 - w.source_face, 11 - w.target_face)
        );
        let t = ok(distance(&a, &b))?.symmetric.statistics.ok_or("empty")?;
        assert_eq!(
            (
                t.maximum.source_m,
                t.maximum.target_m,
                t.maximum.distance_m,
                t.rms_m,
                t.p95_m
            ),
            (
                stats.maximum.source_m,
                stats.maximum.target_m,
                stats.maximum.distance_m,
                stats.rms_m,
                stats.p95_m
            )
        );
    }
    Ok(())
}

#[test]
fn nearest_triangle_interior_pooled_weights_and_rank() -> Test {
    let tri = [[0., 0., 0.], [6., 0., 0.], [0., 6., 0.]];
    let a = mesh(&tri, &[[0, 1, 2]])?;
    let mut p = tri.to_vec();
    p.extend(tri.map(|[x, y, _]| [x, y, 3.]));
    let b = mesh(&p, &[[0, 1, 2], [3, 4, 5]])?;
    let d = ok(distance(&a, &b))?;
    assert_eq!(d.a_to_b.statistics.ok_or("a")?.maximum.distance_m, 0.);
    let ba = d.b_to_a.statistics.ok_or("b")?;
    assert_eq!(ba.maximum.target_m, [2., 2., 0.]);
    assert_eq!(ba.maximum.distance_m, 3.);
    let pooled = d.symmetric.statistics.ok_or("pooled")?;
    assert_eq!(pooled.direction, Direction::BToA);
    assert_eq!(pooled.p95_m, 3.);
    assert!((pooled.rms_m - 3_f64.sqrt()).abs() < 1e-14);
    let mut faces = vec![[0, 1, 2]; 19];
    faces.push([3, 4, 5]);
    let d = ok(distance(&a, &mesh(&p, &faces)?))?;
    assert_eq!(d.b_to_a.statistics.ok_or("b")?.p95_m, 0.);
    // Equidistant planes: geometric order wins over storage order.
    let planes = mesh(&p, &[[3, 4, 5], [0, 1, 2]])?;
    let mid = mesh(&tri.map(|[x, y, _]| [x, y, 1.5]), &[[0, 1, 2]])?;
    let w = ok(distance(&mid, &planes))?
        .a_to_b
        .statistics
        .ok_or("tie")?
        .maximum;
    assert_eq!(w.target_face, 1);
    assert_eq!(w.target_m, [2., 2., 0.]);
    Ok(())
}

#[test]
fn different_world_origins_and_spike_between_samples() -> Test {
    let read = |bytes: &[u8]| ok(read_mesh_obj_bytes(bytes, &SourceTransform::identity()));
    let a = read(b"v 0 0 2\nv 6 0 2\nv 0 6 2\nf 1 2 3\n")?;
    let b = read(b"v 0 0 5\nv 6 0 5\nv 0 6 5\nf 1 2 3\n")?;
    let w = ok(distance(&a, &b))?
        .a_to_b
        .statistics
        .ok_or("missing distance")?
        .maximum;
    assert_eq!(
        (w.source_m, w.target_m, w.distance_m),
        ([2., 2., 2.], [2., 2., 5.], 3.)
    );
    let mut p = [
        [0., 0., 0.],
        [0., 1., 0.],
        [0., 1., 1.],
        [0., 0., 1.],
        [0., 0.5, 0.5],
    ];
    let f = [[0, 1, 4], [1, 2, 4], [2, 3, 4], [3, 0, 4]];
    let flat = mesh(&p, &f)?;
    p[4][0] = 3.;
    let spike = mesh(&p, &f)?;
    let d = ok(distance(&flat, &spike))?;
    assert_eq!(d.symmetric.samples, 8);
    let s = d.symmetric.statistics.ok_or("empty")?;
    // Independent truth: the apex has distance 3 from the entire x=0 plane.
    assert_eq!(s.maximum.distance_m, 1.);
    assert_eq!(s.maximum.source_m[0], 1.);
    assert!(s.maximum.distance_m < 1.5 && f64::from(p[4][0]) > 1.5);
    Ok(())
}

#[test]
fn bvh_matches_exhaustive_distances_to_parallel_right_triangles() -> Test {
    // For a right triangle x,y>=0, x+y<=3, the nearest point clamps to
    // the positive quadrant or the closed diagonal segment. No BVH or
    // triangle plane tests enter this oracle.
    let cloud = |k: i32, n: i32| -> Result<_, String> {
        let mut points = Vec::new();
        let mut faces = Vec::new();
        let mut bases = Vec::new();
        for i in 0..n {
            let (x, y, z) = (
                ((i * 17 + k) % 39) as f32,
                ((i * 23 + 2 * k) % 67) as f32,
                ((i * 5 + k) % 13) as f32,
            );
            points.extend([[x, y, z], [x + 3., y, z], [x, y + 3., z]]);
            faces.push([3 * i as u32, 3 * i as u32 + 1, 3 * i as u32 + 2]);
            bases.push([x, y, z].map(f64::from));
        }
        Ok((mesh(&points, &faces)?, bases))
    };
    let (a, x) = cloud(3, 83)?;
    let (b, y) = cloud(8, 125)?;
    let d = ok(distance(&a, &b))?;
    for (source, targets, coverage) in [(&x, &y, d.a_to_b), (&y, &x, d.b_to_a)] {
        let mut values = Vec::new();
        for &[px, py, pz] in source {
            let mut best = f64::INFINITY;
            for &[tx, ty, tz] in targets {
                let (u, v) = (px + 1. - tx, py + 1. - ty);
                let (mut a, mut b) = (u.max(0.), v.max(0.));
                if a + b > 3. {
                    a = ((u - v + 3.) / 2.).clamp(0., 3.);
                    b = 3. - a;
                }
                best = best.min(((u - a).powi(2) + (v - b).powi(2) + (pz - tz).powi(2)).sqrt());
            }
            values.push(best);
        }
        values.sort_by(f64::total_cmp);
        let stats = coverage.statistics.ok_or("missing coverage")?;
        assert_eq!(values.len(), coverage.samples);
        assert_eq!(stats.maximum.distance_m, values[values.len() - 1]);
        assert_eq!(stats.p95_m, values[(values.len() * 95).div_ceil(100) - 1]);
        let mean = values.iter().map(|v| v * v).sum::<f64>() / values.len() as f64;
        assert!((stats.rms_m - mean.sqrt()).abs() < 1e-13);
    }
    Ok(())
}

#[test]
fn changed_connectivity_and_ambiguous_exit_are_not_identity_or_thickness() -> Test {
    let p = slab(1., 1.);
    let base = mesh(&p, &BOX)?;
    let mut f = BOX;
    f[0] = [0, 2, 5];
    assert_eq!(ok(identical_surface(&base, &mesh(&p, &f)?))?, Some(false));
    let mut points = p.to_vec();
    points.extend([[0., 0., 0.5], [6., 0., 0.5], [6., 6., 0.5], [0., 6., 0.5]]);
    let mut faces = BOX.to_vec();
    faces.extend([[8, 9, 10], [8, 10, 11]]);
    let r = ok(wall(&mesh(&points, &faces)?))?;
    assert_eq!((r.open, r.ambiguous, r.hits), (2, 4, 8));
    assert_eq!(r.minimum.ok_or("missing side")?.distance_m, 6.);
    // Two coincident, disconnected closed components: t=0 on the other
    // component must not yield either a zero minimum or the far exit.
    let mut points = p.to_vec();
    points.extend(p);
    let mut faces = BOX.to_vec();
    faces.extend(BOX.map(|face| face.map(|v| v + 8)));
    let r = ok(wall(&mesh(&points, &faces)?))?;
    assert_eq!((r.ambiguous, r.minimum), (24, None));
    Ok(())
}

#[test]
fn deviation_certificates_use_only_live_triangles_and_check_connectivity() -> Test {
    use energon_domain::mesh_diagnostics::sampling::deviation::{Deviation, bounds};
    let p = [
        [0., 0., 0.],
        [2., 0., 0.],
        [2., 2., 2.],
        [0., 2., 0.],
        [0., 0., 3.],
    ];
    let ac = mesh(&p, &[[0, 1, 2], [0, 2, 3]])?;
    let bd = mesh(&p, &[[0, 1, 3], [1, 2, 3]])?;
    let cert = |lower_m, upper_m, corresponding_faces| Deviation::Bounded {
        lower_m,
        upper_m,
        corresponding_faces,
    };
    // (1,1,1) on AC is at least 1/sqrt(3) from either plane of BD.
    for (a, b) in [(&ac, &bd), (&bd, &ac)] {
        assert_eq!(ok(bounds(Some(a), b))?, cert(0., 6., false));
    }
    let mut moved = mesh(&p, &[[0, 4, 2], [2, 3, 0], [1, 2, 0]])?;
    ok(moved.delete_face(0))?;
    ok(moved.set_position(4, [100., 100., 100.]))?;
    assert_eq!(ok(bounds(Some(&ac), &moved))?, cert(0., 0., true));
    ok(moved.set_position(2, [3., 4., 2.]))?;
    assert_eq!(ok(bounds(Some(&ac), &moved))?, cert(2., 3., true));
    ok(moved.delete_face(1))?;
    assert_eq!(ok(bounds(Some(&ac), &moved))?, cert(2., 9., false));
    ok(moved.delete_face(2))?;
    assert_eq!(ok(bounds(Some(&ac), &moved))?, Deviation::Undefined);
    let partial = mesh(&p, &[[0, 1, 2], [0, 0, 3]])?;
    assert_eq!(ok(bounds(Some(&partial), &ac))?, Deviation::Undefined);
    Ok(())
}
