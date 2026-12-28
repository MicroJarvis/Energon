use energon_core::Column;
use energon_domain::{
    Fault, Mesh, MeshColumns, Object, Scene, SourceTransform,
    mesh_diagnostics::{Metric, diagnose},
    mesh_simplify::simplify,
    read_mesh_obj_bytes,
    selection::{Domain, SelectionIndex},
    write_mesh_obj_bytes,
};

fn mesh(points: &[[f32; 3]], tri: &[[u32; 3]]) -> Mesh {
    Mesh::new(MeshColumns {
        positions: std::array::from_fn(|i| {
            Column::from_slice(&points.iter().map(|p| p[i]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(tri.as_flattened()),
        ..Default::default()
    })
    .unwrap()
}

fn grid(n: u32, permute: bool) -> Mesh {
    let points: Vec<_> = (0..n * n)
        .map(|i| {
            [
                (i % n) as f32,
                (i / n) as f32,
                if permute { -0. } else { 0. },
            ]
        })
        .collect();
    let mut faces = Vec::new();
    for y in 0..n - 1 {
        for x in 0..n - 1 {
            let i = y * n + x;
            faces.extend([[i, i + 1, i + n + 1], [i, i + n + 1, i + n]]);
        }
    }
    if permute {
        faces.reverse();
        for (i, t) in faces.iter_mut().enumerate() {
            t.rotate_left(i % 3);
        }
    }
    let mut c = mesh(&points, &faces).columns().clone();
    for scale in [1., 2.] {
        c.uv_sets.push(std::array::from_fn(|k| {
            Column::from_slice(
                &faces
                    .as_flattened()
                    .iter()
                    .map(|&v| points[v as usize][k] * scale)
                    .collect::<Vec<_>>(),
            )
        }));
    }
    c.corner_normals = Some([0., 0., 1.].map(|v| Column::filled(3 * faces.len(), v)));
    c.vertex_normals = Some([0., 0., 1.].map(|v| Column::filled(points.len(), v)));
    c.vertex_rgb = Some(Column::filled(points.len(), 0x112233));
    c.face_materials = Some(Column::filled(faces.len(), 3));
    Mesh::new(c).unwrap()
}

fn sorted(m: &Mesh) -> Vec<[u32; 3]> {
    let mut t: Vec<_> = m
        .faces()
        .iter()
        .unwrap()
        .map(|f| {
            let mut t = m.triangle(f).unwrap();
            t.sort_unstable();
            t
        })
        .collect();
    t.sort_unstable();
    t
}

#[test]
fn canonical_cost_ties_rows_attributes_and_sources() {
    let input = grid(10, false);
    let (result, r) = simplify(&input, 80, None).unwrap();
    let m = result.unwrap();
    assert_eq!(r.locks.boundary, 36);
    assert_eq!(r.locks.total, 36);
    assert_eq!(r.changed(), 41);
    assert_eq!(r.removed_faces.len(), 82);
    assert_eq!(m.faces().count().unwrap(), 80);
    let (other, permuted) = simplify(&grid(10, true), 80, None).unwrap();
    let other = other.unwrap();
    assert_eq!(r.merged, permuted.merged);
    assert_eq!(sorted(&m), sorted(&other));
    let mut map: Vec<_> = (0..100).collect();
    for [v, a] in r.merged {
        assert!(!m.vertices().is_active(v).unwrap());
        map[v as usize] = a;
        assert!(m.vertices().is_active(a).unwrap());
    }
    for f in m.faces().iter().unwrap() {
        assert_eq!(
            m.triangle(f).unwrap(),
            input.triangle(f).unwrap().map(|i| map[i as usize])
        );
        assert_eq!(m.face_material(f).unwrap(), Some(3));
        for c in 3 * f..3 * f + 3 {
            let v = m.corner_vertex(c).unwrap();
            let [x, y, z] = m.position(v).unwrap();
            assert_eq!(other.position(v).unwrap(), [x, y, z]);
            assert_eq!(m.corner_uv(0, c).unwrap(), [x, y]);
            assert_eq!(m.corner_uv(1, c).unwrap(), [2. * x, 2. * y]);
            assert_eq!(m.corner_normal(c).unwrap(), Some([0., 0., 1.]));
            assert_eq!(m.vertex_normal(v).unwrap(), Some([0., 0., 1.]));
            assert_eq!(m.vertex_rgb(v).unwrap(), Some([0x33, 0x22, 0x11]));
        }
    }
    let d = diagnose(&m).unwrap();
    assert_eq!(d.self_intersections, Metric::Measured(0));
    assert_eq!(d.boundary_edges, 36);
    assert!(d.non_manifold_vertices.is_empty() && d.degenerate_faces.is_empty());
    assert_eq!(d.non_manifold_edges, 0);
    assert_eq!(d.area_m2, 81.);
    let (same, r) = simplify(&m, 80, None).unwrap();
    assert!(same.is_none() && !r.conflict() && r.changed() == 0);
}

#[test]
fn changing_only_one_corner_locks_both_ends_of_each_seam() {
    let mut input = grid(9, false);
    let c = 3 * (3 * 8 + 3) * 2;
    input.set_corner_uv(1, c, [12., 6.]).unwrap();
    input.set_corner_normal(c + 1, [0., 1., 0.]).unwrap();
    let mut cols = input.columns().clone();
    cols.face_materials
        .as_mut()
        .unwrap()
        .set((c / 3 + 4) as usize, 9)
        .unwrap();
    let mut input = Mesh::new(cols).unwrap();
    input.mark_seam(c + 6).unwrap();
    let (out, r) = simplify(&input, 108, None).unwrap();
    let out = out.unwrap();
    // The two discontinuities and the opposite edge of the inverted UV face.
    assert_eq!(r.locks.uv, [0, 3]);
    assert_eq!(r.locks.material, 3);
    assert_eq!(r.locks.normal, 2);
    assert_eq!(r.locks.marked, 1);
    assert!(out.seam_marked(c + 6).unwrap());
    for i in [c, c + 1, c + 2, c + 6, c + 7, c + 12, c + 13, c + 14] {
        let v = input.corner_vertex(i).unwrap();
        assert_eq!(out.corner_vertex(i).unwrap(), v);
        assert_eq!(out.position(v).unwrap(), input.position(v).unwrap());
        assert_eq!(out.corner_uv(1, i).unwrap(), input.corner_uv(1, i).unwrap());
        assert_eq!(
            out.corner_normal(i).unwrap(),
            input.corner_normal(i).unwrap()
        );
    }
    assert_eq!(out.face_material(c / 3 + 4).unwrap(), Some(9));
}

#[test]
fn selection_keeps_every_outside_corner_and_rejects_stale_or_empty() {
    let input = grid(9, false);
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(input.clone())).unwrap();
    let index = SelectionIndex::new(&scene, id, Domain::Face).unwrap();
    let selected = index.explicit(0..64).unwrap();
    let mut moved = input.clone();
    moved.set_position(0, [100., 0., 0.]).unwrap();
    assert!(matches!(
        simplify(&moved, 110, Some(&selected)),
        Err(Fault::StaleRev)
    ));
    let (out, r) = simplify(&input, 110, Some(&selected)).unwrap();
    assert!(r.locks.selection > 0);
    let out = out.unwrap();
    for f in 64..128 {
        assert_eq!(out.triangle(f).unwrap(), input.triangle(f).unwrap());
        assert_eq!(
            out.face_material(f).unwrap(),
            input.face_material(f).unwrap()
        );
        for c in 3 * f..3 * f + 3 {
            let v = input.corner_vertex(c).unwrap();
            assert_eq!(
                out.position(v).unwrap().map(f32::to_bits),
                input.position(v).unwrap().map(f32::to_bits)
            );
            for set in 0..2 {
                assert_eq!(
                    out.corner_uv(set, c).unwrap().map(f32::to_bits),
                    input.corner_uv(set, c).unwrap().map(f32::to_bits)
                );
            }
            assert_eq!(
                out.corner_normal(c).unwrap(),
                input.corner_normal(c).unwrap()
            );
        }
    }
    let vertices = SelectionIndex::new(&scene, id, Domain::Vertex)
        .unwrap()
        .explicit(0..45)
        .unwrap();
    assert_eq!(simplify(&input, 110, Some(&vertices)).unwrap().1, r);
    assert!(matches!(
        simplify(&out, 100, Some(&selected)),
        Err(Fault::StaleRev)
    ));
    assert!(matches!(
        simplify(&input, 110, Some(&index.explicit([]).unwrap())),
        Err(Fault::EmptySelection)
    ));
}

#[test]
fn link_rejects_the_tetrahedron_and_a_pinched_fan() {
    let t = [[0, 2, 1], [0, 1, 3], [1, 2, 3], [2, 0, 3]];
    let p = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
    let (out, r) = simplify(&mesh(&p, &t), 2, None).unwrap();
    assert!(out.is_none() && r.conflict());
    assert_eq!(r.blocked.link, 6);
    let mut points = p.to_vec();
    points.extend([[-1., 0., 0.], [0., -1., 0.], [0., 0., -1.]]);
    let mut faces = t.to_vec();
    faces.extend(t.map(|tri| tri.map(|v| if v == 0 { 0 } else { v + 3 })));
    let (out, r) = simplify(&mesh(&points, &faces), 6, None).unwrap();
    assert!(out.is_none() && r.conflict());
    assert_eq!(r.locks.invalid_vertices, 1);
    assert_eq!(r.reachable_faces, 8);
}

#[test]
fn remote_triangle_blocks_an_otherwise_legal_octahedron_collapse() {
    let mut p = vec![
        [1., 0., 0.],
        [0., 1., 0.],
        [-1., 0., 0.],
        [0., -1., 0.],
        [0., 0., 1.],
        [0., 0., -1.],
    ];
    let mut t = vec![
        [0, 1, 4],
        [1, 2, 4],
        [2, 3, 4],
        [3, 0, 4],
        [1, 0, 5],
        [2, 1, 5],
        [3, 2, 5],
        [0, 3, 5],
    ];
    for obstacle in [false, true] {
        if obstacle {
            p.extend([
                [-0.17, 0.16, 0.28],
                [-0.17, 0.16, 0.40],
                [-0.18, 0.18, 0.33],
            ]);
            t.push([6, 7, 8]);
        }
        let mut m = mesh(&p, &t);
        m.mark_seam(7).unwrap();
        m.mark_seam(19).unwrap();
        assert_eq!(
            diagnose(&m).unwrap().self_intersections,
            Metric::Measured(0)
        );
        let (out, r) = simplify(&m, t.len() as u32 - 2, None).unwrap();
        assert_eq!(r.blocked.intersection, usize::from(obstacle));
        assert_eq!(out.is_none(), obstacle);
        if let Some(m) = out {
            assert_eq!(m.position(0).unwrap(), [0.5, 0.5, 0.]);
        }
    }
}

#[test]
fn obj_identity_and_signed_zero() {
    let bytes=b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt -0 0\nvt 0 1\nf 1/1 2/2 3/3\nf 1/4 3/3 4/5\n";
    let src = read_mesh_obj_bytes(bytes, &SourceTransform::identity()).unwrap();
    let (out, r) = simplify(&src, 1, None).unwrap();
    assert!(out.is_none() && r.conflict() && r.blocked.parity);
    assert_eq!(r.locks.uv, [1]);
    assert!(!write_mesh_obj_bytes(&src).unwrap().is_empty());
    let mut m = grid(5, false);
    m.set_corner_uv(0, 0, [-0., 0.]).unwrap();
    let (_, r) = simplify(&m, 30, None).unwrap();
    assert_eq!(r.locks.uv, [0, 0]);
}

#[test]
fn overfull_edge_and_distant_degenerate_input_are_isolated() {
    let m = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [0., -1., 0.],
            [0., 0., 1.],
        ],
        &[[0, 1, 2], [1, 0, 3], [0, 1, 4]],
    );
    let (out, r) = simplify(&m, 1, None).unwrap();
    assert!(out.is_none() && r.conflict());
    assert_eq!(r.locks.topology, 1);
    assert_eq!(r.locks.invalid_vertices, 2);
    let mut cols = grid(6, false).columns().clone();
    for col in &mut cols.positions {
        col.extend_from_slice(&[12.]).unwrap();
    }
    cols.vertex_rgb = None;
    cols.vertex_normals = None;
    cols.uv_sets.clear();
    cols.corner_normals = None;
    cols.face_materials = None;
    cols.corner_vertices
        .extend_from_slice(&[36, 36, 36])
        .unwrap();
    let (out, r) = simplify(&Mesh::new(cols).unwrap(), 49, None).unwrap();
    assert_eq!(out.unwrap().triangle(50).unwrap(), [36; 3]);
    assert!(r.blocked.degenerate >= 1);
}

#[test]
fn curved_mesh_preserves_canonical_order_and_rejects_uv_folds() {
    let reduce = |permuted| {
        let mut m = grid(12, permuted);
        for i in 0..144 {
            let [x, y, _] = m.position(i).unwrap();
            m.set_position(i, [x, y, (x * 0.31).sin() + (y * 0.29).cos()])
                .unwrap();
        }
        for c in 0..726 {
            let [x, y, _] = m.position(m.corner_vertex(c).unwrap()).unwrap();
            m.set_corner_uv(
                1,
                c,
                [x + if (y as u32).is_multiple_of(2) { 2. } else { 0. }, y],
            )
            .unwrap();
        }
        let (out, r) = simplify(&m, 140, None).unwrap();
        let m = out.unwrap();
        assert!(r.blocked.attributes > 0);
        let d = diagnose(&m).unwrap();
        assert!(d.degenerate_faces.is_empty() && d.non_manifold_vertices.is_empty());
        assert_eq!(d.self_intersections, Metric::Measured(0));
        let positions: Vec<_> = m
            .vertices()
            .iter()
            .unwrap()
            .map(|v| m.position(v).unwrap().map(f32::to_bits))
            .collect();
        (r.merged, sorted(&m), positions)
    };
    assert_eq!(reduce(false), reduce(true));
}

#[test]
fn zero_area_uv_is_pinned_in_each_set_and_positive_control_still_reduces() {
    let mut uv = [
        [0., 0.],
        [3., 0.],
        [6., 0.],
        [9., 0.],
        [0., 3.],
        [5., 3.],
        [6., 4.],
        [9., 3.],
        [0., 6.],
        [2., 3.],
        [5., 5.],
        [9., 6.],
        [0., 9.],
        [3., 9.],
        [6., 9.],
        [9., 9.],
    ];
    let det = |m: &Mesh, set, f| {
        let [a, b, c] = [0u32, 1, 2].map(|i| m.corner_uv(set, 3 * f + i).unwrap());
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    for set in 0..2 {
        for y in [3., 3.125] {
            uv[9][1] = y;
            let mut input = grid(4, false);
            for c in 0..54 {
                input
                    .set_corner_uv(set, c, uv[input.corner_vertex(c).unwrap() as usize])
                    .unwrap();
            }
            let (out, r) = simplify(&input, 16, None).unwrap();
            assert!(r.blocked.attributes > 0);
            if y == 3. {
                assert_eq!(det(&input, set, 6u32), 0.);
                assert_eq!(r.locks.uv[set], 3);
                assert!(out.is_none() && r.conflict());
                assert_eq!(r.reachable_faces, 18);
                assert!(r.merged.is_empty() && r.removed_faces.is_empty());
                assert_eq!(input.triangle(6).unwrap(), [4, 5, 9]);
            } else {
                assert_eq!(det(&input, set, 6u32), 0.625);
                assert_eq!(r.locks.uv, [0, 0]);
                let out = out.unwrap();
                assert_eq!(out.faces().count().unwrap(), 16);
                for f in out.faces().iter().unwrap() {
                    assert!((0..2).all(|i| det(&out, i, f) > 0.));
                }
            }
        }
    }
}

fn face_normal(m: &Mesh, f: u32) -> [f64; 3] {
    let [a, b, c] = m
        .triangle(f)
        .unwrap()
        .map(|v| m.position(v).unwrap().map(f64::from));
    std::array::from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        (b[j] - a[j]) * (c[k] - a[k]) - (b[k] - a[k]) * (c[j] - a[j])
    })
}

#[test]
fn cumulative_turn_checked_against_entry_and_shading_normals() {
    for (n, z, target, face) in [
        (
            4,
            vec![
                19, 22, 15, 29, 31, 10, 23, 18, 27, 30, 0, 18, 32, 11, 34, 17,
            ],
            12,
            16,
        ),
        (
            5,
            vec![
                35, 15, 30, 11, 6, 29, 1, 2, 1, 20, 22, 38, 17, 2, 11, 20, 8, 20, 23, 39, 16, 12,
                24, 33, 15,
            ],
            24,
            13,
        ),
    ] {
        let mut input = grid(n, false);
        for (i, h) in z.into_iter().enumerate() {
            let [x, y, _] = input.position(i as u32).unwrap();
            input.set_position(i as u32, [x, y, h as f32]).unwrap();
        }
        if n == 4 {
            let mut c = input.columns().clone();
            c.uv_sets.clear();
            c.vertex_normals = None;
            c.corner_normals = None;
            input = Mesh::new(c).unwrap();
        }
        let (out, r) = simplify(&input, target, None).unwrap();
        assert!(r.blocked.flip > 0);
        let out = if n == 4 {
            // The third collapse used to turn face 16 by about 156 degrees.
            assert!(out.is_none() && r.conflict() && r.merged.is_empty());
            assert_eq!(r.reachable_faces, 14);
            simplify(&input, 14, None).unwrap().0.unwrap()
        } else {
            out.unwrap()
        };
        assert_eq!(out.faces().count().unwrap(), r.reachable_faces);
        assert!(out.faces().is_active(face).unwrap());
        for f in out.faces().iter().unwrap() {
            let a = face_normal(&input, f);
            let b = face_normal(&out, f);
            assert!(a.into_iter().zip(b).map(|(x, y)| x * y).sum::<f64>() > 0.);
            if n == 5 {
                assert!(b[2] > 0.);
                for i in 3 * f..3 * f + 3 {
                    assert_eq!(out.corner_normal(i).unwrap(), Some([0., 0., 1.]));
                }
            }
        }
    }
}

#[test]
fn vertex_numbering_preserves_actual_oriented_geometry_and_attributes() {
    for (n, target, curved) in [(4, 16, false), (10, 36, false), (10, 90, true)] {
        let mut input = grid(n, false);
        for v in 0..n * n {
            let [x, y, _] = input.position(v).unwrap();
            let z = if curved {
                (x * 0.35).sin() + (y * 0.6).cos()
            } else {
                0.
            };
            input.set_position(v, [x, y, z]).unwrap();
        }
        let mut c = input.columns().clone();
        c.vertex_rgb = Some(Column::from_slice(
            &(0..n * n).map(|v| v * 0x010101).collect::<Vec<_>>(),
        ));
        let input = Mesh::new(c.clone()).unwrap();
        let remap = |v| match (n, v) {
            (4, _) => 15 - v,
            (_, 15) => 46,
            (_, 46) => 15,
            _ => v,
        };
        for v in 0..n * n {
            let j = remap(v);
            let [x, y, z] = input.position(v).unwrap();
            for (col, p) in c
                .positions
                .iter_mut()
                .zip([x, y, if z == 0. { -0. } else { z }])
            {
                col.set(j as usize, p).unwrap();
            }
            c.vertex_rgb
                .as_mut()
                .unwrap()
                .set(j as usize, v * 0x010101)
                .unwrap();
        }
        for i in 0..c.corner_vertices.len() {
            c.corner_vertices
                .set(i, remap(input.corner_vertex(i as u32).unwrap()))
                .unwrap();
        }
        let reduce = |m: &Mesh| {
            let (out, r) = simplify(m, target, None).unwrap();
            let out = out.unwrap();
            assert_eq!(out.faces().count().unwrap(), target as usize);
            assert!(!r.conflict() && r.changed() > 0);
            out
        };
        let a = reduce(&input);
        let b = reduce(&Mesh::new(c).unwrap());
        for f in a.faces().iter().unwrap() {
            assert_eq!(a.face_material(f).unwrap(), b.face_material(f).unwrap());
            assert_eq!(a.triangle(f).unwrap().map(remap), b.triangle(f).unwrap());
            for i in 3 * f..3 * f + 3 {
                let v = a.corner_vertex(i).unwrap();
                assert_eq!(a.position(v).unwrap(), b.position(remap(v)).unwrap());
                assert_eq!(a.vertex_rgb(v).unwrap(), b.vertex_rgb(remap(v)).unwrap());
                assert_eq!(
                    a.vertex_normal(v).unwrap(),
                    b.vertex_normal(remap(v)).unwrap()
                );
                assert_eq!(a.corner_normal(i).unwrap(), b.corner_normal(i).unwrap());
                for set in 0..2 {
                    assert_eq!(a.corner_uv(set, i).unwrap(), b.corner_uv(set, i).unwrap());
                }
            }
        }
    }
}

#[test]
fn draft_proof_checks_both_tickets_and_keeps_order_without_reselection() {
    use energon_domain::selection::SelectionError::{
        AmbiguousMapping, StaleSelection, StaleTopology,
    };
    let input = grid(4, false);
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(input.clone())).unwrap();
    let mut moved = input.clone();
    for v in 0..16 {
        let [x, y, z] = input.position(v).unwrap();
        moved.set_position(v, [x + 100., y, z]).unwrap();
    }
    let collapsed = simplify(&input, 16, None).unwrap().0.unwrap();
    for (domain, ids, active) in [
        (Domain::Vertex, [6, 5, 9], 16),
        (Domain::Face, [8, 3, 0], 18),
    ] {
        let entry = SelectionIndex::new(&scene, id, domain).unwrap();
        let old = entry.explicit(ids).unwrap();
        assert_eq!(old.mesh_counts(&moved), Err(StaleSelection));
        let current = entry
            .with_mesh_draft(&moved, |draft| {
                assert!(matches!(draft.validate(&old), Err(StaleSelection)));
                let r = draft.rebind(&old)?;
                assert_eq!((r.retained, r.lost, r.added), (3, 0, 0));
                assert_eq!(
                    draft.validate(&r.selection)?.iter().collect::<Vec<_>>(),
                    ids
                );
                Ok(r.selection)
            })
            .unwrap();
        assert_eq!(current.mesh_counts(&moved).unwrap(), (3, active));
        assert_eq!(current.mesh_counts(&input), Err(StaleSelection));
        entry
            .with_mesh_draft(&collapsed, |draft| {
                assert!(matches!(draft.validate(&old), Err(StaleTopology)));
                assert!(matches!(draft.rebind(&old), Err(AmbiguousMapping)));
                Ok(())
            })
            .unwrap();
    }
}
