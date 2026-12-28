use energon_core::Column;
use energon_domain::{
    Fault, Mesh, MeshColumns, Object, Scene, SourceTransform,
    mesh_diagnostics::{Metric, diagnose},
    mesh_simplify::simplify,
    read_mesh_obj_bytes,
    selection::{Domain, SelectionIndex},
    write_mesh_obj_bytes,
};

fn error(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}

fn mesh(points: &[[f32; 3]], tri: &[[u32; 3]]) -> Result<Mesh, String> {
    Mesh::new(MeshColumns {
        positions: std::array::from_fn(|i| {
            Column::from_slice(&points.iter().map(|p| p[i]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(tri.as_flattened()),
        ..Default::default()
    })
    .map_err(error)
}

fn grid(n: u32, permute: bool) -> Result<Mesh, String> {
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
    let mut c = mesh(&points, &faces)?.columns().clone();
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
    Mesh::new(c).map_err(error)
}

fn sorted(m: &Mesh) -> Result<Vec<[u32; 3]>, String> {
    let mut t: Vec<_> = m
        .faces()
        .iter()
        .map_err(error)?
        .map(|f| {
            let mut t = m.triangle(f).map_err(error)?;
            t.sort_unstable();
            Ok(t)
        })
        .collect::<Result<_, String>>()?;
    t.sort_unstable();
    Ok(t)
}

#[test]
fn canonical_cost_ties_rows_attributes_and_sources() -> Result<(), String> {
    let input = grid(10, false)?;
    let (result, r) = simplify(&input, 80, None).map_err(error)?;
    let m = result.ok_or("missing simplified mesh")?;
    assert_eq!(r.locks.boundary, 36);
    assert_eq!(r.locks.total, 36);
    assert_eq!(r.changed(), 41);
    assert_eq!(r.removed_faces.len(), 82);
    assert_eq!(m.faces().count().map_err(error)?, 80);
    let (other, permuted) = simplify(&grid(10, true)?, 80, None).map_err(error)?;
    let other = other.ok_or("missing simplified mesh")?;
    assert_eq!(r.merged, permuted.merged);
    assert_eq!(sorted(&m)?, sorted(&other)?);
    let mut map: Vec<_> = (0..100).collect();
    for [v, a] in r.merged {
        assert!(!m.vertices().is_active(v).map_err(error)?);
        map[v as usize] = a;
        assert!(m.vertices().is_active(a).map_err(error)?);
    }
    for f in m.faces().iter().map_err(error)? {
        assert_eq!(
            m.triangle(f).map_err(error)?,
            input.triangle(f).map_err(error)?.map(|i| map[i as usize])
        );
        assert_eq!(m.face_material(f).map_err(error)?, Some(3));
        for c in 3 * f..3 * f + 3 {
            let v = m.corner_vertex(c).map_err(error)?;
            let [x, y, z] = m.position(v).map_err(error)?;
            assert_eq!(other.position(v).map_err(error)?, [x, y, z]);
            assert_eq!(m.corner_uv(0, c).map_err(error)?, [x, y]);
            assert_eq!(m.corner_uv(1, c).map_err(error)?, [2. * x, 2. * y]);
            assert_eq!(m.corner_normal(c).map_err(error)?, Some([0., 0., 1.]));
            assert_eq!(m.vertex_normal(v).map_err(error)?, Some([0., 0., 1.]));
            assert_eq!(m.vertex_rgb(v).map_err(error)?, Some([0x33, 0x22, 0x11]));
        }
    }
    let d = diagnose(&m).map_err(error)?;
    assert_eq!(d.self_intersections, Metric::Measured(0));
    assert_eq!(d.boundary_edges, 36);
    assert!(d.non_manifold_vertices.is_empty() && d.degenerate_faces.is_empty());
    assert_eq!(d.non_manifold_edges, 0);
    assert_eq!(d.area_m2, 81.);
    let (same, r) = simplify(&m, 80, None).map_err(error)?;
    assert!(same.is_none() && !r.conflict() && r.changed() == 0);
    Ok(())
}

#[test]
fn changing_only_one_corner_locks_both_ends_of_each_seam() -> Result<(), String> {
    let mut input = grid(9, false)?;
    let c = 3 * (3 * 8 + 3) * 2;
    input.set_corner_uv(1, c, [12., 6.]).map_err(error)?;
    input
        .set_corner_normal(c + 1, [0., 1., 0.])
        .map_err(error)?;
    let mut cols = input.columns().clone();
    cols.face_materials
        .as_mut()
        .ok_or("missing attribute column")?
        .set((c / 3 + 4) as usize, 9)
        .map_err(error)?;
    let mut input = Mesh::new(cols).map_err(error)?;
    input.mark_seam(c + 6).map_err(error)?;
    let (out, r) = simplify(&input, 108, None).map_err(error)?;
    let out = out.ok_or("missing simplified mesh")?;
    // The two discontinuities and the opposite edge of the inverted UV face.
    assert_eq!(r.locks.uv, [0, 3]);
    assert_eq!(r.locks.material, 3);
    assert_eq!(r.locks.normal, 2);
    assert_eq!(r.locks.marked, 1);
    assert!(out.seam_marked(c + 6).map_err(error)?);
    for i in [c, c + 1, c + 2, c + 6, c + 7, c + 12, c + 13, c + 14] {
        let v = input.corner_vertex(i).map_err(error)?;
        assert_eq!(out.corner_vertex(i).map_err(error)?, v);
        assert_eq!(
            out.position(v).map_err(error)?,
            input.position(v).map_err(error)?
        );
        assert_eq!(
            out.corner_uv(1, i).map_err(error)?,
            input.corner_uv(1, i).map_err(error)?
        );
        assert_eq!(
            out.corner_normal(i).map_err(error)?,
            input.corner_normal(i).map_err(error)?
        );
    }
    assert_eq!(out.face_material(c / 3 + 4).map_err(error)?, Some(9));
    Ok(())
}

#[test]
fn selection_keeps_every_outside_corner_and_rejects_stale_or_empty() -> Result<(), String> {
    let input = grid(9, false)?;
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(input.clone())).map_err(error)?;
    let index = SelectionIndex::new(&scene, id, Domain::Face).map_err(error)?;
    let selected = index.explicit(0..64).map_err(error)?;
    let mut moved = input.clone();
    moved.set_position(0, [100., 0., 0.]).map_err(error)?;
    assert!(matches!(
        simplify(&moved, 110, Some(&selected)),
        Err(Fault::StaleRev)
    ));
    let (out, r) = simplify(&input, 110, Some(&selected)).map_err(error)?;
    assert!(r.locks.selection > 0);
    let out = out.ok_or("missing simplified mesh")?;
    for f in 64..128 {
        assert_eq!(
            out.triangle(f).map_err(error)?,
            input.triangle(f).map_err(error)?
        );
        assert_eq!(
            out.face_material(f).map_err(error)?,
            input.face_material(f).map_err(error)?
        );
        for c in 3 * f..3 * f + 3 {
            let v = input.corner_vertex(c).map_err(error)?;
            assert_eq!(
                out.position(v).map_err(error)?.map(f32::to_bits),
                input.position(v).map_err(error)?.map(f32::to_bits)
            );
            for set in 0..2 {
                assert_eq!(
                    out.corner_uv(set, c).map_err(error)?.map(f32::to_bits),
                    input.corner_uv(set, c).map_err(error)?.map(f32::to_bits)
                );
            }
            assert_eq!(
                out.corner_normal(c).map_err(error)?,
                input.corner_normal(c).map_err(error)?
            );
        }
    }
    let vertices = SelectionIndex::new(&scene, id, Domain::Vertex)
        .map_err(error)?
        .explicit(0..45)
        .map_err(error)?;
    assert_eq!(simplify(&input, 110, Some(&vertices)).map_err(error)?.1, r);
    assert!(matches!(
        simplify(&out, 100, Some(&selected)),
        Err(Fault::StaleRev)
    ));
    assert!(matches!(
        simplify(&input, 110, Some(&index.explicit([]).map_err(error)?)),
        Err(Fault::EmptySelection)
    ));
    Ok(())
}

#[test]
fn link_rejects_the_tetrahedron_and_a_pinched_fan() -> Result<(), String> {
    let t = [[0, 2, 1], [0, 1, 3], [1, 2, 3], [2, 0, 3]];
    let p = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
    let (out, r) = simplify(&mesh(&p, &t)?, 2, None).map_err(error)?;
    assert!(out.is_none() && r.conflict());
    assert_eq!(r.blocked.link, 6);
    let mut points = p.to_vec();
    points.extend([[-1., 0., 0.], [0., -1., 0.], [0., 0., -1.]]);
    let mut faces = t.to_vec();
    faces.extend(t.map(|tri| tri.map(|v| if v == 0 { 0 } else { v + 3 })));
    let (out, r) = simplify(&mesh(&points, &faces)?, 6, None).map_err(error)?;
    assert!(out.is_none() && r.conflict());
    assert_eq!(r.locks.invalid_vertices, 1);
    assert_eq!(r.reachable_faces, 8);
    Ok(())
}

#[test]
fn remote_triangle_blocks_an_otherwise_legal_octahedron_collapse() -> Result<(), String> {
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
        let mut m = mesh(&p, &t)?;
        m.mark_seam(7).map_err(error)?;
        m.mark_seam(19).map_err(error)?;
        assert_eq!(
            diagnose(&m).map_err(error)?.self_intersections,
            Metric::Measured(0)
        );
        let (out, r) = simplify(&m, t.len() as u32 - 2, None).map_err(error)?;
        assert_eq!(r.blocked.intersection, usize::from(obstacle));
        assert_eq!(out.is_none(), obstacle);
        if let Some(m) = out {
            assert_eq!(m.position(0).map_err(error)?, [0.5, 0.5, 0.]);
        }
    }
    Ok(())
}

#[test]
fn obj_identity_and_signed_zero() -> Result<(), String> {
    let bytes=b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt -0 0\nvt 0 1\nf 1/1 2/2 3/3\nf 1/4 3/3 4/5\n";
    let src = read_mesh_obj_bytes(bytes, &SourceTransform::identity()).map_err(error)?;
    let (out, r) = simplify(&src, 1, None).map_err(error)?;
    assert!(out.is_none() && r.conflict() && r.blocked.parity);
    assert_eq!(r.locks.uv, [1]);
    assert!(!write_mesh_obj_bytes(&src).map_err(error)?.is_empty());
    let mut m = grid(5, false)?;
    m.set_corner_uv(0, 0, [-0., 0.]).map_err(error)?;
    let (_, r) = simplify(&m, 30, None).map_err(error)?;
    assert_eq!(r.locks.uv, [0, 0]);
    Ok(())
}

#[test]
fn overfull_edge_and_distant_degenerate_input_are_isolated() -> Result<(), String> {
    let m = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [0., -1., 0.],
            [0., 0., 1.],
        ],
        &[[0, 1, 2], [1, 0, 3], [0, 1, 4]],
    )?;
    let (out, r) = simplify(&m, 1, None).map_err(error)?;
    assert!(out.is_none() && r.conflict());
    assert_eq!(r.locks.topology, 1);
    assert_eq!(r.locks.invalid_vertices, 2);
    let mut cols = grid(6, false)?.columns().clone();
    for col in &mut cols.positions {
        col.extend_from_slice(&[12.]).map_err(error)?;
    }
    cols.vertex_rgb = None;
    cols.vertex_normals = None;
    cols.uv_sets.clear();
    cols.corner_normals = None;
    cols.face_materials = None;
    cols.corner_vertices
        .extend_from_slice(&[36, 36, 36])
        .map_err(error)?;
    let (out, r) = simplify(&Mesh::new(cols).map_err(error)?, 49, None).map_err(error)?;
    assert_eq!(
        out.ok_or("missing simplified mesh")?
            .triangle(50)
            .map_err(error)?,
        [36; 3]
    );
    assert!(r.blocked.degenerate >= 1);
    Ok(())
}

#[test]
fn curved_mesh_preserves_canonical_order_and_rejects_uv_folds() -> Result<(), String> {
    let reduce = |permuted| -> Result<_, String> {
        let mut m = grid(12, permuted)?;
        for i in 0..144 {
            let [x, y, _] = m.position(i).map_err(error)?;
            m.set_position(i, [x, y, (x * 0.31).sin() + (y * 0.29).cos()])
                .map_err(error)?;
        }
        for c in 0..726 {
            let [x, y, _] = m
                .position(m.corner_vertex(c).map_err(error)?)
                .map_err(error)?;
            m.set_corner_uv(
                1,
                c,
                [x + if (y as u32).is_multiple_of(2) { 2. } else { 0. }, y],
            )
            .map_err(error)?;
        }
        let (out, r) = simplify(&m, 140, None).map_err(error)?;
        let m = out.ok_or("missing simplified mesh")?;
        assert!(r.blocked.attributes > 0);
        let d = diagnose(&m).map_err(error)?;
        assert!(d.degenerate_faces.is_empty() && d.non_manifold_vertices.is_empty());
        assert_eq!(d.self_intersections, Metric::Measured(0));
        let positions: Vec<_> = m
            .vertices()
            .iter()
            .map_err(error)?
            .map(|v| m.position(v).map(|p| p.map(f32::to_bits)))
            .collect::<Result<_, _>>()
            .map_err(error)?;
        Ok((r.merged, sorted(&m)?, positions))
    };
    assert_eq!(reduce(false)?, reduce(true)?);
    Ok(())
}

#[test]
fn zero_area_uv_is_pinned_in_each_set_and_positive_control_still_reduces() -> Result<(), String> {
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
    let det = |m: &Mesh, set, f: u32| -> Result<f32, String> {
        let [a, b, c] = [0u32, 1, 2].map(|i| m.corner_uv(set, 3 * f + i).map_err(error));
        let (a, b, c) = (a?, b?, c?);
        Ok((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]))
    };
    for set in 0..2 {
        for y in [3., 3.125] {
            uv[9][1] = y;
            let mut input = grid(4, false)?;
            for c in 0..54 {
                input
                    .set_corner_uv(set, c, uv[input.corner_vertex(c).map_err(error)? as usize])
                    .map_err(error)?;
            }
            let (out, r) = simplify(&input, 16, None).map_err(error)?;
            assert!(r.blocked.attributes > 0);
            if y == 3. {
                assert_eq!(det(&input, set, 6u32)?, 0.);
                assert_eq!(r.locks.uv[set], 3);
                assert!(out.is_none() && r.conflict());
                assert_eq!(r.reachable_faces, 18);
                assert!(r.merged.is_empty() && r.removed_faces.is_empty());
                assert_eq!(input.triangle(6).map_err(error)?, [4, 5, 9]);
            } else {
                assert_eq!(det(&input, set, 6u32)?, 0.625);
                assert_eq!(r.locks.uv, [0, 0]);
                let out = out.ok_or("missing simplified mesh")?;
                assert_eq!(out.faces().count().map_err(error)?, 16);
                for f in out.faces().iter().map_err(error)? {
                    for i in 0..2 {
                        assert!(det(&out, i, f)? > 0.);
                    }
                }
            }
        }
    }
    Ok(())
}

fn face_normal(m: &Mesh, f: u32) -> Result<[f64; 3], String> {
    let [a, b, c] = m
        .triangle(f)
        .map_err(error)?
        .map(|v| m.position(v).map(|p| p.map(f64::from)).map_err(error));
    let (a, b, c) = (a?, b?, c?);
    Ok(std::array::from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        (b[j] - a[j]) * (c[k] - a[k]) - (b[k] - a[k]) * (c[j] - a[j])
    }))
}

#[test]
fn cumulative_turn_checked_against_entry_and_shading_normals() -> Result<(), String> {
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
        let mut input = grid(n, false)?;
        for (i, h) in z.into_iter().enumerate() {
            let [x, y, _] = input.position(i as u32).map_err(error)?;
            input
                .set_position(i as u32, [x, y, h as f32])
                .map_err(error)?;
        }
        if n == 4 {
            let mut c = input.columns().clone();
            c.uv_sets.clear();
            c.vertex_normals = None;
            c.corner_normals = None;
            input = Mesh::new(c).map_err(error)?;
        }
        let (out, r) = simplify(&input, target, None).map_err(error)?;
        assert!(r.blocked.flip > 0);
        let out = if n == 4 {
            // The third collapse used to turn face 16 by about 156 degrees.
            assert!(out.is_none() && r.conflict() && r.merged.is_empty());
            assert_eq!(r.reachable_faces, 14);
            simplify(&input, 14, None)
                .map_err(error)?
                .0
                .ok_or("missing simplified mesh")?
        } else {
            out.ok_or("missing simplified mesh")?
        };
        assert_eq!(out.faces().count().map_err(error)?, r.reachable_faces);
        assert!(out.faces().is_active(face).map_err(error)?);
        for f in out.faces().iter().map_err(error)? {
            let a = face_normal(&input, f)?;
            let b = face_normal(&out, f)?;
            assert!(a.into_iter().zip(b).map(|(x, y)| x * y).sum::<f64>() > 0.);
            if n == 5 {
                assert!(b[2] > 0.);
                for i in 3 * f..3 * f + 3 {
                    assert_eq!(out.corner_normal(i).map_err(error)?, Some([0., 0., 1.]));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn vertex_numbering_preserves_actual_oriented_geometry_and_attributes() -> Result<(), String> {
    for (n, target, curved) in [(4, 16, false), (10, 36, false), (10, 90, true)] {
        let mut input = grid(n, false)?;
        for v in 0..n * n {
            let [x, y, _] = input.position(v).map_err(error)?;
            let z = if curved {
                (x * 0.35).sin() + (y * 0.6).cos()
            } else {
                0.
            };
            input.set_position(v, [x, y, z]).map_err(error)?;
        }
        let mut c = input.columns().clone();
        c.vertex_rgb = Some(Column::from_slice(
            &(0..n * n).map(|v| v * 0x010101).collect::<Vec<_>>(),
        ));
        let input = Mesh::new(c.clone()).map_err(error)?;
        let remap = |v| match (n, v) {
            (4, _) => 15 - v,
            (_, 15) => 46,
            (_, 46) => 15,
            _ => v,
        };
        for v in 0..n * n {
            let j = remap(v);
            let [x, y, z] = input.position(v).map_err(error)?;
            for (col, p) in c
                .positions
                .iter_mut()
                .zip([x, y, if z == 0. { -0. } else { z }])
            {
                col.set(j as usize, p).map_err(error)?;
            }
            c.vertex_rgb
                .as_mut()
                .ok_or("missing attribute column")?
                .set(j as usize, v * 0x010101)
                .map_err(error)?;
        }
        for i in 0..c.corner_vertices.len() {
            c.corner_vertices
                .set(i, remap(input.corner_vertex(i as u32).map_err(error)?))
                .map_err(error)?;
        }
        let reduce = |m: &Mesh| -> Result<Mesh, String> {
            let (out, r) = simplify(m, target, None).map_err(error)?;
            let out = out.ok_or("missing simplified mesh")?;
            assert_eq!(out.faces().count().map_err(error)?, target as usize);
            assert!(!r.conflict() && r.changed() > 0);
            Ok(out)
        };
        let a = reduce(&input)?;
        let b = reduce(&Mesh::new(c).map_err(error)?)?;
        for f in a.faces().iter().map_err(error)? {
            assert_eq!(
                a.face_material(f).map_err(error)?,
                b.face_material(f).map_err(error)?
            );
            assert_eq!(
                a.triangle(f).map_err(error)?.map(remap),
                b.triangle(f).map_err(error)?
            );
            for i in 3 * f..3 * f + 3 {
                let v = a.corner_vertex(i).map_err(error)?;
                assert_eq!(
                    a.position(v).map_err(error)?,
                    b.position(remap(v)).map_err(error)?
                );
                assert_eq!(
                    a.vertex_rgb(v).map_err(error)?,
                    b.vertex_rgb(remap(v)).map_err(error)?
                );
                assert_eq!(
                    a.vertex_normal(v).map_err(error)?,
                    b.vertex_normal(remap(v)).map_err(error)?
                );
                assert_eq!(
                    a.corner_normal(i).map_err(error)?,
                    b.corner_normal(i).map_err(error)?
                );
                for set in 0..2 {
                    assert_eq!(
                        a.corner_uv(set, i).map_err(error)?,
                        b.corner_uv(set, i).map_err(error)?
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn draft_proof_checks_both_tickets_and_keeps_order_without_reselection() -> Result<(), String> {
    use energon_domain::selection::SelectionError::{
        AmbiguousMapping, StaleSelection, StaleTopology,
    };
    let input = grid(4, false)?;
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(input.clone())).map_err(error)?;
    let mut moved = input.clone();
    for v in 0..16 {
        let [x, y, z] = input.position(v).map_err(error)?;
        moved.set_position(v, [x + 100., y, z]).map_err(error)?;
    }
    let collapsed = simplify(&input, 16, None)
        .map_err(error)?
        .0
        .ok_or("missing simplified mesh")?;
    for (domain, ids, active) in [
        (Domain::Vertex, [6, 5, 9], 16),
        (Domain::Face, [8, 3, 0], 18),
    ] {
        let entry = SelectionIndex::new(&scene, id, domain).map_err(error)?;
        let old = entry.explicit(ids).map_err(error)?;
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
            .map_err(error)?;
        assert_eq!(current.mesh_counts(&moved).map_err(error)?, (3, active));
        assert_eq!(current.mesh_counts(&input), Err(StaleSelection));
        entry
            .with_mesh_draft(&collapsed, |draft| {
                assert!(matches!(draft.validate(&old), Err(StaleTopology)));
                assert!(matches!(draft.rebind(&old), Err(AmbiguousMapping)));
                Ok(())
            })
            .map_err(error)?;
    }
    Ok(())
}
