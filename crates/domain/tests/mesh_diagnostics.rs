use energon_core::Column;
use energon_domain::{
    ContractError, LayoutError, Mesh, MeshColumns, SourceTransform,
    mesh_diagnostics::{Metric::*, Reason::*, diagnose},
    read_mesh_obj_bytes, read_mesh_ply_bytes, write_mesh_ply_bytes,
};

const TETRA: [[f32; 3]; 4] = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
const OUT: [[u32; 3]; 4] = [[0, 2, 1], [0, 1, 3], [1, 2, 3], [2, 0, 3]];

fn columns(points: &[[f32; 3]], faces: &[[u32; 3]]) -> MeshColumns {
    MeshColumns {
        positions: std::array::from_fn(|i| {
            Column::from_slice(&points.iter().map(|p| p[i]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(faces.as_flattened()),
        ..MeshColumns::default()
    }
}

fn mesh(points: &[[f32; 3]], faces: &[[u32; 3]]) -> Mesh {
    Mesh::new(columns(points, faces)).unwrap()
}

#[test]
fn nearly_flat_integer_tetrahedra_keep_their_sign_under_reordering() {
    // D = B + C + (1,1,1), so det(B,C,D) = det(B,C,(1,1,1)) = 1.
    // At n = 500_000 and 1_000_000 the former f64 dot product gave 0 and -128.
    for n in [500_000., 1_000_000., 4_000_000.] {
        let points = [
            [0.; 3],
            [n + 1., n + 2., n + 1.],
            [n + 1., 2. * n + 1., n + 2.],
            [2. * n + 3., 3. * n + 4., 2. * n + 4.],
        ];
        for first in 0..4 {
            for rotation in 0..3 {
                for reverse in [false, true] {
                    let mut faces = OUT;
                    faces.rotate_left(first);
                    for face in &mut faces {
                        face.rotate_left(rotation);
                        if reverse {
                            face.swap(0, 1);
                        }
                    }
                    let r = diagnose(&mesh(&points, &faces)).unwrap();
                    assert_eq!(r.self_intersections, Measured(0));
                    let expected = if reverse { -1. / 6. } else { 1. / 6. };
                    assert_eq!(r.signed_volume_m3, Measured(expected), "n={n}, {faces:?}");
                    assert_eq!(r.volume_m3, Unchecked);
                }
            }
        }
    }
}

#[test]
fn exact_cancellation_between_shells_retains_small_residuals() {
    // Two equal, oppositely wound shells and a unit shell. The large
    // determinant is 2^54, so adding one to it in f64 would lose the unit.
    let mut points = Vec::new();
    let mut faces = Vec::new();
    for (scale, x, y, reverse) in [
        (262_144., 0., 0., false),
        (1., 0., -2., false),
        (262_144., -262_145., 0., true),
    ] {
        let base = points.len() as u32;
        points.extend(TETRA.map(|p| [p[0] * scale + x, p[1] * scale + y, p[2] * scale]));
        faces.extend(OUT.map(|mut t| {
            if reverse {
                t.swap(1, 2);
            }
            t.map(|v| v + base)
        }));
    }
    for _ in 0..faces.len() {
        let r = diagnose(&mesh(&points, &faces)).unwrap();
        assert_eq!(r.signed_volume_m3, Measured(1. / 6.));
        faces.rotate_left(1);
    }
}

#[test]
fn closed_translated_tetrahedron_has_signed_integral_but_no_solid_certificate() {
    let points = TETRA.map(|p| p.map(|x| x + 8_000_000.));
    for (faces, sign) in [(OUT, 1.), (OUT.map(|[a, b, c]| [a, c, b]), -1.)] {
        let m = mesh(&points, &faces);
        let r = diagnose(&m).unwrap();
        assert_eq!(r.faces, 4);
        assert_eq!(r.boundary_edges, 0);
        assert_eq!(r.boundary_loops, Measured(0));
        assert_eq!(r.non_manifold_edges, 0);
        assert!(r.non_manifold_vertices.is_empty());
        assert_eq!(r.inconsistent_winding_edges, 0);
        assert!(r.duplicate_faces.is_empty() && r.degenerate_faces.is_empty());
        assert!((r.area_m2 - (3. + 3_f64.sqrt()) / 2.).abs() < 1e-15);
        assert_eq!(r.signed_volume_m3, Measured(sign / 6.));
        assert_eq!(r.volume_m3, Unchecked);
        assert_eq!(r.self_intersections, Measured(0));
        assert_eq!(r.wall_min_m, Unchecked);
        assert_eq!(diagnose(&m).unwrap(), r);
    }
}

#[test]
fn open_after_deletion_keeps_snapshot_and_marks_both_volumes_undefined() {
    let mut m = mesh(&TETRA, &OUT);
    let snapshot = m.clone();
    m.delete_face(2).unwrap();
    let r = diagnose(&m).unwrap();
    assert_eq!((r.faces, r.area_m2), (3, 1.5));
    assert_eq!(r.boundary_edges, 3);
    assert_eq!(r.boundary_loops, Measured(1));
    assert_eq!(r.signed_volume_m3, Undefined(Open));
    assert_eq!(r.volume_m3, Undefined(Open));
    assert_eq!(
        diagnose(&snapshot).unwrap().signed_volume_m3,
        Measured(1. / 6.)
    );
}

#[test]
fn empty_and_no_live_faces_have_no_volume() {
    let mut deleted = mesh(&TETRA, &OUT[..1]);
    deleted.delete_vertex(1).unwrap();
    for m in [mesh(&[], &[]), mesh(&TETRA, &[]), deleted] {
        let r = diagnose(&m).unwrap();
        assert_eq!((r.faces, r.area_m2, r.boundary_edges), (0, 0., 0));
        assert_eq!(r.boundary_loops, Measured(0));
        assert_eq!(r.volume_m3, Undefined(Empty));
        assert_eq!(r.signed_volume_m3, Undefined(Empty));
        assert_eq!(r.self_intersections, Indeterminate(Empty));
    }
}

#[test]
fn repeated_index_collinear_and_collapsed_positions_locate_physical_rows() {
    let points = [TETRA[0], TETRA[1], TETRA[2], [0.5, 0., 0.], TETRA[0]];
    let mut m = mesh(
        &points,
        &[[0, 1, 2], [0, 1, 1], [0, 1, 3], [4, 2, 0], [1, 1, 0]],
    );
    m.delete_face(0).unwrap();
    let r = diagnose(&m).unwrap();
    assert_eq!(r.degenerate_faces, [1, 2, 3, 4]);
    assert_eq!(r.duplicate_faces, [[1, 4]]);
    assert_eq!(r.area_m2, 0.);
    assert_eq!(r.boundary_edges, 6);
    assert_eq!(r.signed_volume_m3, Undefined(Degenerate));
    let collapsed = mesh(&[[1.; 3]; 3], &[[0, 1, 2]]);
    assert_eq!(diagnose(&collapsed).unwrap().degenerate_faces, [0]);
}

#[test]
fn near_degeneracy_scales_with_live_diagonal_and_extreme_positions_stay_finite() {
    for scale in [1e-20_f32, 1., 1e20] {
        let points = [
            [0.; 3],
            [scale, 0., 0.],
            [0., 1e-12 * scale, 0.],
            [0., 3e-12 * scale, 0.],
        ];
        let r = diagnose(&mesh(&points, &[[0, 1, 2], [0, 1, 3]])).unwrap();
        assert_eq!(r.degenerate_faces, [0]);
        assert!(r.area_m2.is_finite() && r.area_m2 > 0.);
    }
    for scale in [f32::from_bits(1), f32::MAX] {
        let r = diagnose(&mesh(&TETRA.map(|p| p.map(|x| x * scale)), &OUT)).unwrap();
        assert!(r.degenerate_faces.is_empty());
        assert!(matches!(r.signed_volume_m3, Measured(v) if v.is_finite() && v > 0.));
    }
}

#[test]
fn f32_area_is_cyclically_invariant_and_threshold_sides_are_exact() {
    let points = [
        [1., 1., 0.],
        [0., 0., 0.],
        [0., 4.125e-12, 0.],
        [1., 0., 0.25],
    ];
    let mut first_area = None;
    for row in [[0, 1, 2], [1, 2, 0], [2, 0, 1]] {
        let r = diagnose(&mesh(&points, &[row, [0, 3, 1], [1, 3, 2], [2, 3, 0]])).unwrap();
        assert_eq!(r.degenerate_faces, [0]);
        assert_eq!(r.signed_volume_m3, Undefined(Degenerate));
        assert_eq!(r.volume_m3, Undefined(Degenerate));
        if let Some(area) = first_area {
            assert_eq!(r.area_m2, area);
        } else {
            first_area = Some(r.area_m2);
        }
    }

    let points = [[1., 1., 0.], [0., 0., 0.], [0., 4.5e-12, 0.], [1., 0., 0.5]];
    let mut positive = None;
    for row in [[0, 1, 2], [1, 2, 0], [2, 0, 1]] {
        let r = diagnose(&mesh(&points, &[row, [0, 3, 1], [1, 3, 2], [2, 3, 0]])).unwrap();
        assert!(r.degenerate_faces.is_empty());
        assert_eq!(r.signed_volume_m3, Measured(3.7500001657161014e-13));
        if let Some(area) = positive {
            assert_eq!(r.area_m2, area);
        } else {
            positive = Some(r.area_m2);
        }
    }
    let reversed = diagnose(&mesh(
        &points,
        &[[0, 2, 1], [1, 3, 0], [2, 3, 1], [0, 3, 2]],
    ))
    .unwrap();
    assert_eq!(reversed.signed_volume_m3, Measured(-3.7500001657161014e-13));
    assert_eq!(reversed.area_m2, positive.unwrap());
}

#[test]
fn f32_area_keeps_tiny_and_large_single_face_values() {
    let large = mesh(
        &[
            [2_f32.powi(28), 2_f32.powi(28), 0.],
            [0., 0., 0.],
            [0., 2_f32.powi(-27), 0.],
        ],
        &[[0, 1, 2]],
    );
    assert_eq!(diagnose(&large).unwrap().area_m2, 1.);

    let tiny = mesh(
        &[[1., 1., 0.], [0., 0., 0.], [0., 2_f32.powi(-60), 0.]],
        &[[0, 1, 2]],
    );
    assert_eq!(diagnose(&tiny).unwrap().area_m2, 2_f64.powi(-61));
}

#[test]
fn duplicate_pairs_ignore_winding_and_start_at_first_live_face_even_after_ply_import() {
    let m = mesh(
        &TETRA,
        &[[0, 1, 2], [2, 1, 0], [0, 1, 3], [1, 0, 2], [2, 0, 1]],
    );
    let bytes = write_mesh_ply_bytes(&m).unwrap();
    let mut m = read_mesh_ply_bytes(&bytes, &SourceTransform::identity()).unwrap();
    m.delete_face(0).unwrap();
    let r = diagnose(&m).unwrap();
    assert_eq!(r.faces, 4);
    assert_eq!(r.duplicate_faces, [[1, 3], [1, 4]]);
    assert_eq!(r.area_m2, 2.);
    assert_eq!(r.volume_m3, Undefined(Duplicate));
    assert_eq!(r.non_manifold_edges, 3);
    assert_eq!(r.non_manifold_vertices, [0, 1, 2]);
}

#[test]
fn reversed_copy_cannot_turn_a_single_face_into_a_closed_solid() {
    let r = diagnose(&mesh(&TETRA, &[[0, 1, 2], [2, 1, 0]])).unwrap();
    assert_eq!(r.boundary_edges, 0);
    assert_eq!(r.duplicate_faces, [[0, 1]]);
    assert_eq!(r.signed_volume_m3, Undefined(Duplicate));
}

#[test]
fn overfull_edge_marks_both_endpoints_and_refuses_branched_loop_count() {
    let points = [TETRA[0], TETRA[1], TETRA[2], TETRA[3], [0., -1., 0.]];
    let r = diagnose(&mesh(&points, &[[0, 1, 2], [1, 0, 3], [0, 1, 4]])).unwrap();
    assert_eq!(r.boundary_edges, 6);
    assert_eq!(r.boundary_loops, Undefined(BranchedBoundary));
    assert_eq!(r.non_manifold_edges, 1);
    assert_eq!(r.non_manifold_vertices, [0, 1]);
    assert_eq!(r.signed_volume_m3, Undefined(NonManifold));
}

#[test]
fn two_closed_shells_pinched_at_one_vertex_are_not_a_manifold() {
    let mut points = TETRA.to_vec();
    points.extend(TETRA[1..].iter().map(|p| p.map(|v| -v)));
    let mut faces = OUT.to_vec();
    faces.extend(OUT.map(|t| t.map(|v| if v == 0 { 0 } else { v + 3 })));
    let r = diagnose(&mesh(&points, &faces)).unwrap();
    assert_eq!(r.boundary_edges, 0);
    assert_eq!(r.non_manifold_edges, 0);
    assert_eq!(r.non_manifold_vertices, [0]);
    assert_eq!(r.signed_volume_m3, Undefined(NonManifold));
}

#[test]
fn flipped_face_is_distinct_from_non_manifold_edges() {
    let mut faces = OUT;
    faces[0].swap(0, 1);
    let r = diagnose(&mesh(&TETRA, &faces)).unwrap();
    assert_eq!(r.inconsistent_winding_edges, 3);
    assert_eq!(r.non_manifold_edges, 0);
    assert!(r.non_manifold_vertices.is_empty());
    assert_eq!(r.signed_volume_m3, Undefined(InconsistentWinding));
}

#[test]
fn obj_seams_share_position_ids_but_coincident_islands_are_not_welded() {
    let obj = b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv 0 0 0\nv 1 0 0\nv 1 1 0\n\
        vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\n\
        f 1/1 2/2 3/3\nf 1/2 3/4 4/1\nf 5/1 6/2 7/3\n";
    let m = read_mesh_obj_bytes(obj, &SourceTransform::identity()).unwrap();
    let r = diagnose(&m).unwrap();
    assert_eq!(r.boundary_edges, 7);
    assert_eq!(r.boundary_loops, Measured(2));
    assert_eq!(r.area_m2, 1.5);
    assert!(r.duplicate_faces.is_empty() && r.non_manifold_vertices.is_empty());
}

#[test]
fn invalid_indices_fail_construction_and_non_finite_live_positions_fail_diagnosis() {
    assert!(matches!(
        Mesh::new(columns(&TETRA, &[[0, 1, 4]])),
        Err(LayoutError::InvalidTriangle)
    ));
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut m = mesh(&TETRA, &OUT[..1]);
        m.set_position(3, [0., value, 1.]).unwrap();
        assert_eq!(
            diagnose(&m),
            Err(ContractError::NonFiniteValue {
                field: "y",
                index: Some(3)
            })
        );
        m.delete_vertex(3).unwrap();
        assert_eq!(diagnose(&m).unwrap().faces, 1);
    }
}

#[test]
#[ignore = "requires all A3 M03 and X02 meshes via ENERGON_M0_CORPUS_DIR"]
fn full_size_tubes_and_split_panels_match_analytic_area_and_open_rings() {
    let dir = std::path::PathBuf::from(std::env::var_os("ENERGON_M0_CORPUS_DIR").unwrap());
    let frame = SourceTransform::identity();
    for s in 1..=5 {
        let variant = f64::from(s);
        let half_width = 0.5 + variant / 8.;
        let x = (48. + 4. * variant) / 64.;
        let z = (32. + 2. * variant) / 64.;
        for (name, faces, edges, loops, area) in [
            (
                format!("M03-{s}.obj"),
                200_000,
                2000,
                2,
                8. * 4. * (1. + half_width),
            ),
            // Six disjoint panels with independent IDs at coincident creases.
            (
                format!("X02-{s}-mesh.ply"),
                100_000,
                2200,
                6,
                8. * (x + z + x * z),
            ),
        ] {
            let input = std::fs::read(dir.join(&name)).unwrap();
            let mesh = if name.ends_with(".obj") {
                read_mesh_obj_bytes(&input, &frame).unwrap()
            } else {
                read_mesh_ply_bytes(&input, &frame).unwrap()
            };
            let r = diagnose(&mesh).unwrap();
            assert_eq!(r.faces, faces);
            assert_eq!(r.boundary_edges, edges);
            assert_eq!(r.boundary_loops, Measured(loops));
            assert!((r.area_m2 - area).abs() < 1e-9, "{name}: {}", r.area_m2);
            assert_eq!(r.volume_m3, Undefined(Open));
            assert_eq!(r.non_manifold_edges, 0);
            assert!(r.non_manifold_vertices.is_empty());
            assert_eq!(r.inconsistent_winding_edges, 0);
            assert!(r.duplicate_faces.is_empty() && r.degenerate_faces.is_empty());
        }
    }
}

#[test]
fn exact_contacts_exclude_only_the_shared_simplex() -> Result<(), ContractError> {
    let points = [
        [0., -0., 0.],
        [6., 0., 0.],
        [0., 6., 0.],
        [-2., 0., 0.],
        [0., -2., 0.],
        [0., 0., 4.],
        [1., 1., -2.],
        [1., 1., 2.],
        [2., 1., 2.],
        [1., 1., 0.],
        [2., 1., 0.],
        [1., 2., 0.],
        [4., 4., 0.],
        [4., -1., 0.],
        [-1., 4., 0.],
        [0., 0., -0.],
        [6., 0., 0.],
        [6., 6., 0.],
        [4., 3., 0.],
        [3., 4., 0.],
        [8., 1., 0.],
    ];
    for (second, hit) in [
        ([0, 3, 4], false),    // one shared point, coplanar
        ([0, 3, 5], false),    // one shared point, different planes
        ([1, 0, 4], false),    // exterior common edge
        ([0, 1, 5], false),    // crease
        ([1, 2, 17], false),   // exterior diagonal
        ([12, 18, 19], false), // overlapping boxes, separated in plane
        ([6, 7, 8], true),     // crossing through the interior
        ([9, 10, 7], true),    // one edge lies in the interior
        ([9, 7, 8], true),     // isolated tip in the interior
        ([0, 6, 7], true),     // shared vertex plus transverse penetration
        ([0, 10, 11], true),   // shared vertex plus coplanar overlap
        ([0, 1, 9], true),     // folded over a shared edge
        ([9, 10, 11], true),   // containment
        ([12, 13, 14], true),  // crossing edges, no contained vertices
        ([9, 12, 20], true),   // partial overlap
        ([15, 3, 4], true),    // geometric point without shared ID
        ([15, 16, 4], true),   // geometric edge without shared IDs
        ([2, 1, 0], true),     // duplicate
    ] {
        for i in 0..3 {
            for j in 0..3 {
                for reverse in [false, true] {
                    let mut faces = [[0, 1, 2], second];
                    faces[0].rotate_left(i);
                    faces[1].rotate_left(j);
                    if reverse {
                        faces.reverse();
                    }
                    let report = diagnose(&mesh(&points, &faces))?;
                    assert_eq!(
                        report.self_intersections,
                        Measured(usize::from(hit)),
                        "{faces:?}"
                    );
                    assert_eq!(
                        report.self_intersection_pairs,
                        if hit { vec![[0, 1]] } else { vec![] }
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn bvh_orders_physical_rows_and_keeps_partial_evidence() -> Result<(), ContractError> {
    let mut points = Vec::new();
    let mut faces = Vec::new();
    for i in 0..32 {
        let x = (i * 4) as f32;
        points.extend([[x, 0., 0.], [x + 2., 0., 0.], [x, 2., 0.]]);
        faces.push([3 * i, 3 * i + 1, 3 * i + 2]);
    }
    faces.extend([faces[29], faces[1], faces[29], [0, 0, 0]]);
    let mut m = mesh(&points, &faces);
    m.delete_face(2)?;
    let before = diagnose(&m)?;
    assert_eq!(before.self_intersections, Indeterminate(Degenerate));
    assert_eq!(before.degenerate_faces, [35]);
    assert_eq!(
        before.self_intersection_pairs,
        [[1, 33], [29, 32], [29, 34], [32, 34]]
    );
    m.delete_face(29)?;
    m.delete_face(35)?;
    let after = diagnose(&m)?;
    assert_eq!(after.self_intersections, Measured(2));
    assert_eq!(after.self_intersection_pairs, [[1, 33], [32, 34]]);
    Ok(())
}

#[test]
fn lone_degenerate_faces_cannot_certify_zero() -> Result<(), ContractError> {
    for h in [0., -0., f32::from_bits(1), 1.0e-13] {
        let m = mesh(&[[0.; 3], [1., 0., 0.], [0.5, h, 0.]], &[[0, 1, 2]]);
        let report = diagnose(&m)?;
        assert_eq!(report.self_intersections, Indeterminate(Degenerate));
        assert!(report.self_intersection_pairs.is_empty());
    }
    Ok(())
}

#[test]
fn extreme_exponents_do_not_erase_a_fold_or_invent_one() -> Result<(), ContractError> {
    // A subnormal lift off the plane changes a folded pair into a legal
    // crease. Neither face is small, even with the largest finite span.
    let max = f32::MAX;
    for h in [0., f32::from_bits(1), -f32::from_bits(1)] {
        let points = [[-max, 0., 0.], [max, 0., 0.], [0., max, 0.], [0., max, h]];
        let r = diagnose(&mesh(&points, &[[0, 1, 2], [1, 0, 3]]))?;
        assert_eq!(r.self_intersections, Measured(usize::from(h == 0.)));
    }
    Ok(())
}
