use energon_core::{Column, PAGE_LEN};
use energon_domain::{
    Fault, Mat4, Material, MaterialLibrary, Mesh, MeshColumns, MeshNode, MeshNodes, Metadata,
    Object, Options, Scene, SceneStore, SourceTransform, Step, StorageError, TextureRef,
    mesh_diagnostics::{Metric, diagnose},
    mesh_remesh::{Report, remesh},
    read_mesh_obj_bytes, write_mesh_obj_bytes,
};
use std::{fs, sync::Arc};

fn mesh(points: &[[f32; 3]], triangles: &[[u32; 3]]) -> Result<Mesh, Fault> {
    Mesh::new(MeshColumns {
        positions: std::array::from_fn(|k| {
            Column::from_slice(&points.iter().map(|p| p[k]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(triangles.as_flattened()),
        ..Default::default()
    })
    .map_err(|_| Fault::InvalidField)
}

fn changed(m: &Mesh, faces: &[u32], length: f64) -> Result<(Mesh, Report), Fault> {
    let (next, r) = remesh(m, faces, length)?;
    let next = next.ok_or(Fault::InvalidField)?;
    let d = diagnose(&next).map_err(|_| Fault::InvalidField)?;
    assert_eq!(d.self_intersections, Metric::Measured(0));
    assert!(
        d.non_manifold_vertices.is_empty()
            && d.duplicate_faces.is_empty()
            && d.degenerate_faces.is_empty()
    );
    Ok((next, r))
}

#[test]
fn thresholds_empty_selection_and_nonfinite_inputs() -> Result<(), Fault> {
    let mut m = mesh(
        &[[0., 0., 0.], [4., 0., 0.], [2., 1., 0.], [2., -1., 0.]],
        &[[0, 1, 2], [1, 0, 3]],
    )?;
    for target in [3., 5.] {
        let (next, r) = remesh(&m, &[1, 0], target)?;
        assert!(next.is_none());
        assert_eq!((r.changed(), r.editable, r.in_range), (0, 1, 1));
    }
    for target in [
        0.,
        -1.,
        f64::NAN,
        f64::INFINITY,
        f64::MAX,
        f64::MIN_POSITIVE,
    ] {
        assert!(matches!(
            remesh(&m, &[0, 1], target),
            Err(Fault::InvalidField)
        ));
    }
    assert!(matches!(remesh(&m, &[], 1.), Err(Fault::EmptySelection)));
    for ids in [[0, 0], [1, 2], [u32::MAX, 1]] {
        assert!(matches!(remesh(&m, &ids, 1.), Err(Fault::InvalidField)));
    }
    let (_, r) = remesh(&m, &[1, 0], 5.1)?;
    assert_eq!((r.changed(), r.editable, r.in_range), (0, 1, 0));
    assert!(remesh(&m, &[0], 1.)?.0.is_none());
    m.delete_face(1)?;
    assert!(matches!(remesh(&m, &[1], 1.), Err(Fault::InvalidField)));
    m.set_position(1, [f32::NAN, 0., 0.])?;
    assert!(matches!(remesh(&m, &[0], 1.), Err(Fault::InvalidField)));
    Ok(())
}

#[test]
fn seam_children_keep_per_side_data_and_inactive_rows() -> Result<(), Fault> {
    let base = mesh(
        &[
            [0., 0., 0.],
            [2., 0., 0.],
            [1., 1., 0.],
            [1., 0., 1.],
            [0., 0., -1.],
            [1., -1., 0.],
        ],
        &[[0, 1, 2], [1, 0, 3], [0, 2, 4], [0, 3, 5]],
    )?;
    let mut c = base.columns().clone();
    let u = Column::from_slice(&[0., 2., 1., 2., 0., 1., 0., 1., 2., 0., 1., 2.]);
    let v = Column::from_slice(&[0., 0., 1., 0., 0., 1., 0., 1., 0., 0., 1., 0.]);
    c.uv_sets = vec![
        [u, v.clone()],
        [
            Column::from_slice(&[0., 4., 2., 14., 10., 12., 0., 1., 2., 0., 1., 2.]),
            v,
        ],
    ];
    c.corner_normals = Some([
        Column::filled(12, 0.),
        Column::from_slice(&[0., 0., 0., 1., 1., 1., 0., 0., 0., 0., 0., 0.]),
        Column::from_slice(&[1., 1., 1., 0., 0., 0., 1., 1., 1., 1., 1., 1.]),
    ]);
    c.vertex_normals = Some([
        Column::filled(6, 0.),
        Column::filled(6, 0.),
        Column::filled(6, 1.),
    ]);
    c.vertex_rgb = Some(Column::from_slice(&[0, 0x2468ac, 2, 3, 4, 5]));
    let mut m = Mesh::new(c).map_err(|_| Fault::InvalidField)?;
    m.delete_vertex(5)?;
    m.mark_seam(0)?;
    m.bind_materials(
        MaterialLibrary {
            textures: vec!["t".into()],
            materials: vec![
                Material::default(),
                Material {
                    name: Some("other".into()),
                    base_color: Some(TextureRef {
                        texture: 0,
                        uv_set: 1,
                    }),
                },
            ],
        },
        Column::from_slice(&[0, 1, 0, 1]),
    )?;
    m.bind_nodes(MeshNodes {
        mesh_node: 0,
        nodes: vec![MeshNode {
            name: None,
            parent: None,
            local: Mat4::IDENTITY,
        }],
    })?;
    let (next, r) = changed(&m, &[0, 1], 1.1)?;
    assert_eq!((r.splits, r.moves, r.flips, r.collapses), (1, 0, 0, 0));
    assert_eq!(next.nodes(), m.nodes());
    assert_eq!(next.materials(), m.materials());
    assert!(!next.vertices().is_active(5)? && !next.faces().is_active(3)?);
    assert_eq!(next.triangle(2)?, m.triangle(2)?);
    for i in 6..9 {
        for set in 0..2 {
            assert_eq!(next.corner_uv(set, i)?, m.corner_uv(set, i)?);
        }
    }
    for v in 0..5 {
        assert_eq!(next.position(v)?, m.position(v)?);
    }
    assert_eq!(next.position(6)?, [1., 0., 0.]);
    assert_eq!(next.vertex_rgb(6)?, Some([86, 52, 18]));
    assert_eq!(next.vertex_normal(6)?, Some([0., 0., 1.]));
    let mut marks = Vec::new();
    let mut mid = Vec::new();
    for f in next.faces().iter()? {
        let tri = next.triangle(f)?;
        for i in 0..3 {
            let row = 3 * f + i as u32;
            if next.seam_marked(row)? {
                marks.push([tri[i], tri[(i + 1) % 3]]);
            }
            if tri[i] == 6 {
                let side = next.face_material(f)?.ok_or(Fault::InvalidField)?;
                mid.push(side);
                assert_eq!(next.corner_uv(0, row)?, [1., 0.]);
                assert_eq!(
                    next.corner_uv(1, row)?,
                    [if side == 0 { 2. } else { 12. }, 0.]
                );
                assert_eq!(
                    next.corner_normal(row)?,
                    Some(if side == 0 {
                        [0., 0., 1.]
                    } else {
                        [0., 1., 0.]
                    })
                );
            }
        }
    }
    mid.sort_unstable();
    marks.sort_unstable();
    assert_eq!(mid, [0, 0, 1, 1]);
    assert_eq!(marks, [[0, 6], [6, 1]]);
    Ok(())
}

#[test]
fn thin_unselected_opposite_blocks_motion_and_intersections_abort() -> Result<(), Fault> {
    let mut points = vec![
        [0., 0., 0.],
        [2., 0., 0.],
        [2., 2., 0.],
        [0., 2., 0.],
        [0.8, 1., 0.],
    ];
    let mut faces = vec![[0, 1, 4], [1, 2, 4], [2, 3, 4], [3, 0, 4]];
    let ids = [0, 1, 2, 3];
    let (free, r) = changed(&mesh(&points, &faces)?, &ids, 1.45)?;
    assert!(r.moves > 0 && free.position(4)?[0] > 0.8);
    points.extend([
        [0., 0., 0.01],
        [2., 0., 0.01],
        [2., 2., 0.01],
        [0., 2., 0.01],
    ]);
    faces.extend([[5, 7, 6], [5, 8, 7]]);
    let m = mesh(&points, &faces)?;
    assert_eq!(remesh(&m, &ids, 1.45)?.1.changed(), 0);
    assert_eq!(remesh(&m, &ids, 2.)?.1.collapses, 0);
    points[6][2] = -0.01;
    assert!(matches!(
        remesh(&mesh(&points, &faces)?, &ids, 1.45),
        Err(Fault::InvalidField)
    ));
    Ok(())
}

#[test]
fn grid_coarsens_regularizes_and_is_permutation_invariant() -> Result<(), Fault> {
    let mut points = Vec::new();
    let mut faces = Vec::new();
    for y in 0..16 {
        for x in 0..16 {
            points.push([x as f32, y as f32, 0.]);
            let i = y * 16 + x;
            if x < 15 && y < 15 {
                if x % 2 == y % 2 {
                    faces.extend([[i, i + 1, i + 17], [i, i + 17, i + 16]]);
                } else {
                    faces.extend([[i, i + 1, i + 16], [i + 1, i + 17, i + 16]]);
                }
            }
        }
    }
    let ids = (0..faces.len() as u32).collect::<Vec<_>>();
    let (a, r) = changed(&mesh(&points, &faces)?, &ids, 1.8)?;
    assert!(r.collapses > 0 && r.flips > 0 && r.moves > 0, "{r:?}");
    faces.reverse();
    for f in &mut faces {
        f.rotate_left(1);
    }
    let (b, s) = changed(&mesh(&points, &faces)?, &ids, 1.8)?;
    assert_eq!(r, s);
    let canonical = |m: &Mesh| -> Result<Vec<_>, StorageError> {
        let mut triangles = Vec::new();
        for i in m.faces().iter()? {
            let mut t = m.triangle(i)?;
            while t[0] > t[1] || t[0] > t[2] {
                t.rotate_left(1);
            }
            let [a, b, c] = t.map(|v| m.position(v));
            let [a, b, c] = [a?, b?, c?];
            assert!((b[0] - a[0]) * (c[1] - a[1]) > (b[1] - a[1]) * (c[0] - a[0]));
            triangles.push((t, [a, b, c].map(|p| p.map(f32::to_bits))));
        }
        triangles.sort_unstable();
        Ok(triangles)
    };
    assert_eq!(canonical(&a)?, canonical(&b)?);
    Ok(())
}

#[test]
fn real_spilled_mesh_pages_fail_closed() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!("q2-cold-{}", std::process::id()));
    let err = |e: std::io::Error| e.to_string();
    fs::create_dir(&dir).map_err(err)?;
    let input=b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nf 1/1 2/2 3/3\nf 1/1 3/3 4/4\n";
    let mesh =
        read_mesh_obj_bytes(input, &SourceTransform::identity()).map_err(|e| e.to_string())?;
    // A second live store pins exactly 8,935 data + 280 mask pages.
    // Only the real OBJ pages can spill across the 9,216-page threshold.
    let filler = Column::filled(8935 * PAGE_LEN, 0.);
    let ballast = Mesh::new(MeshColumns {
        positions: [filler.clone(), filler.clone(), filler],
        ..Default::default()
    })
    .map_err(|e| format!("{e:?}"))?;
    let meta = |name: &str| Metadata {
        name: name.into(),
        rev: 1,
    };
    let mut pins = Scene::default();
    pins.insert(Object::Mesh(ballast.clone()))
        .map_err(|e| format!("{e:?}"))?;
    let pins = SceneStore::new(pins, 0, usize::MAX, meta).map_err(|e| format!("{e:?}"))?;
    let mut scene = Scene::default();
    let a = scene
        .insert(Object::Mesh(ballast))
        .map_err(|e| format!("{e:?}"))?;
    let b = scene
        .insert(Object::Mesh(mesh.clone()))
        .map_err(|e| format!("{e:?}"))?;
    let s = SceneStore::new_with_spill_dir(scene, 0, usize::MAX, meta, Some(dir.clone()))
        .map_err(|e| format!("{e:?}"))?;
    let options = Options {
        if_rev: Some(0),
        reserve_bytes: 0,
        budget_bytes: usize::MAX,
    };
    let mut hide = s
        .begin(options, &[Step::On(a, 1), Step::On(b, 1)])
        .map_err(|e| format!("{e:?}"))?;
    for _ in 0..2 {
        hide.step(|e| {
            e.set_visible(false);
            Ok(())
        })
        .map_err(|e| format!("{e:?}"))?;
    }
    hide.commit().map_err(|e| format!("{e:?}"))?;
    s.flush_spills().map_err(|e| format!("{e:?}"))?;
    let before = s.snapshot();
    let writes = s.spill_stats().writes;
    assert!(writes > 10);
    assert!(changed(&mesh, &[0, 1], 0.8).is_ok());
    let original = write_mesh_obj_bytes(&mesh).map_err(|e| e.to_string())?;
    for file in fs::read_dir(&dir).map_err(err)? {
        let path = file.map_err(err)?.path();
        let bytes = fs::read(&path).map_err(err)?;
        for fault in [StorageError::ColdCorrupt, StorageError::ColdIo] {
            if fault == StorageError::ColdIo {
                fs::remove_file(&path).map_err(err)?;
            } else {
                fs::write(&path, [0]).map_err(err)?;
            }
            assert!(matches!(remesh(&mesh,&[0,1],0.8),Err(Fault::Storage(e)) if e==fault));
            let mut tx = s
                .begin(
                    Options {
                        if_rev: Some(1),
                        ..options
                    },
                    &[Step::On(b, 2)],
                )
                .map_err(|e| format!("{e:?}"))?;
            let result = tx.step(|e| e.edit_mesh(|m| remesh(m, &[0, 1], 0.8)));
            assert!(matches!(result,Err(e) if e.fault==Fault::Storage(fault)));
            assert!(Arc::ptr_eq(&before, &s.snapshot()));
            fs::write(&path, &bytes).map_err(err)?;
        }
    }
    assert_eq!(
        write_mesh_obj_bytes(&mesh).map_err(|e| e.to_string())?,
        original
    );
    println!("real cold pages {writes}, corrupt and missing checked on every page");
    drop((before, pins, s, mesh));
    fs::remove_dir(&dir).map_err(err)?;
    Ok(())
}

#[test]
fn swept_collapses_detect_an_enclosed_unselected_sheet() -> Result<(), Fault> {
    let mut points = vec![
        [0., 0., 0.],
        [2., 0., 0.],
        [2., 2., 0.],
        [0., 2., 0.],
        [1., 1., 0.125],
    ];
    let mut triangles = vec![[0, 1, 4], [1, 2, 4], [2, 3, 4], [3, 0, 4]];
    let ids = [0, 1, 2, 3];
    let (flat, r) = changed(&mesh(&points, &triangles)?, &ids, 2.2)?;
    assert_eq!(r.collapses, 1);
    assert_eq!(flat.faces().count()?, 2);
    // Both endpoints have disjoint surfaces. Only the intervening sweep
    // reaches this same-facing sheet (not a back-face clearance rejection).
    points.extend([[1.1, 0.7, 0.04], [1.2, 0.7, 0.04], [1.1, 0.8, 0.04]]);
    triangles.push([5, 6, 7]);
    let before = mesh(&points, &triangles)?;
    let (next, r) = remesh(&before, &ids, 2.2)?;
    assert!(next.is_none(), "{r:?}");
    assert_eq!(r.in_range, 0);
    Ok(())
}

#[test]
fn equal_obj_uv_values_with_distinct_indices_stay_split() -> Result<(), String> {
    let input=b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nvt 0 0\nvt 1 1\nvn 0 0 1\nf 1/1/1 2/2/1 3/3/1\nf 1/5/1 3/6/1 4/4/1\n";
    let m = read_mesh_obj_bytes(input, &SourceTransform::identity()).map_err(|e| e.to_string())?;
    let (next, r) = changed(&m, &[0, 1], 0.8).map_err(|e| format!("{e:?}"))?;
    assert_eq!(r.splits, 1);
    let data = write_mesh_obj_bytes(&next).map_err(|e| e.to_string())?;
    let reread =
        read_mesh_obj_bytes(&data, &SourceTransform::identity()).map_err(|e| e.to_string())?;
    let mut vt = std::collections::BTreeSet::new();
    let mut vn = std::collections::BTreeSet::new();
    for i in 0..12 {
        if reread.corner_vertex(i) == Ok(4) {
            let (u, n) = reread.obj_corner_indices(i).map_err(|e| format!("{e:?}"))?;
            vt.insert(u);
            vn.insert(n);
        }
    }
    assert_eq!((vt.len(), vn.len()), (2, 1));
    Ok(())
}

#[path = "mesh_remesh/curved.rs"]
mod curved;
