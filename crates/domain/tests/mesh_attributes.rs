use energon_core::{Column, StorageError};
use energon_domain::{
    Fault, Mat3, Mat4, Material, MaterialLibrary, Mesh, MeshColumns, MeshNode, MeshNodes, Metadata,
    NO_MATERIAL, Object, Options, Scene, SceneStore, SourceTransform, Step, TextureRef, WeldBlock,
    mesh_clip::clip_box,
    mesh_diagnostics::diagnose,
    read_mesh_obj_bytes, read_mesh_ply_bytes,
    selection::{Domain, SelectionIndex},
    write_mesh_obj_bytes, write_mesh_obj_writer, write_mesh_ply_bytes, write_mesh_ply_writer,
};

const OBJ: &[u8] = b"v -1 0 0\nv 1 0 0\nv 1 2 0\nv -1 2 0\n\
    vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nvn 0 0 1\ng a\nf 1/1/1 2/2/1 3/3/1\ng b\nf 1/1/1 3/3/1 4/4/1\n";

fn square() -> Mesh {
    read_mesh_obj_bytes(OBJ, &SourceTransform::identity()).unwrap()
}

fn library(uv_set: usize) -> MaterialLibrary {
    MaterialLibrary {
        textures: vec!["paint.png".into()],
        materials: vec![
            Material::default(),
            Material {
                name: Some("paint".into()),
                base_color: Some(TextureRef { texture: 0, uv_set }),
            },
        ],
    }
}

fn nodes() -> MeshNodes {
    // Parent follows child. Local translation is scaled by the parent.
    let mut scale = Mat3::IDENTITY;
    scale.cols[0][0] = 2.;
    MeshNodes {
        mesh_node: 0,
        nodes: vec![
            MeshNode {
                name: Some("leaf".into()),
                parent: Some(1),
                local: Mat4::from_linear_translation(Mat3::IDENTITY, [1., 0., 0.]),
            },
            MeshNode {
                name: None,
                parent: None,
                local: Mat4::from_linear_translation(scale, [8., 2., 0.]),
            },
            MeshNode {
                name: Some("leaf".into()),
                parent: Some(1),
                local: Mat4::IDENTITY,
            },
        ],
    }
}

fn world(m: &Mesh, id: u32) -> [f64; 3] {
    let p = m.position(id).unwrap();
    std::array::from_fn(|i| f64::from(p[i]) + m.source_transform().origin_shift()[i])
}

#[test]
fn external_nodes_round_trip_geometry_once_in_both_formats() {
    let graph = nodes();
    let frame = graph.source_transform().unwrap();
    assert_eq!(frame.source_to_canonical().translation(), [10., 2., 0.]);
    let ply = include_bytes!("../../../benchmarks/m0/negative/unknown_units.ply");
    for obj in [false, true] {
        let read = |bytes: &[u8], tx: &SourceTransform| {
            if obj {
                read_mesh_obj_bytes(bytes, tx).unwrap()
            } else {
                read_mesh_ply_bytes(bytes, tx).unwrap()
            }
        };
        let input = if obj { OBJ } else { ply.as_slice() };
        let mut m = read(input, &frame);
        let expected = if obj { [8., 2., 0.] } else { [10., 2., 0.] };
        assert_eq!(world(&m, 0), expected);
        m.bind_nodes(graph.clone()).unwrap();
        assert_eq!(world(&m, 0), expected);
        let mut sink = Vec::new();
        if obj {
            assert!(write_mesh_obj_writer(&m, &mut sink).is_err());
        } else {
            assert!(write_mesh_ply_writer(&m, &mut sink).is_err());
        }
        assert!(sink.is_empty());
        let mut p = m.position(0).unwrap();
        p[0] += 0.5;
        m.set_position(0, p).unwrap();
        let (geometry, external) = m.clone().split_nodes().unwrap();
        let bytes = if obj {
            write_mesh_obj_bytes(&geometry).unwrap()
        } else {
            write_mesh_ply_bytes(&geometry).unwrap()
        };
        let local = read(&bytes, &SourceTransform::identity());
        assert_eq!(world(&local, 0)[0], if obj { -0.75 } else { 0.25 });
        let mut after = read(&bytes, &external.source_transform().unwrap());
        after.bind_nodes((*external).clone()).unwrap();
        assert_eq!(after.nodes(), Some(&graph));
        for v in m.vertices().iter().unwrap() {
            assert_eq!(world(&after, v), world(&m, v));
        }
    }
}

#[test]
fn invalid_forests_and_frame_mismatch_never_replace_nodes() {
    let mut m = read_mesh_obj_bytes(OBJ, &nodes().source_transform().unwrap()).unwrap();
    m.bind_nodes(nodes()).unwrap();
    for bad in 0..7 {
        let mut g = nodes();
        match bad {
            0 => g.mesh_node = 3,
            1 => g.nodes[2].parent = Some(9),
            2 => g.nodes[1].parent = Some(0),
            3 => g.nodes[2].local.cols[0][0] = f64::NAN,
            4 => g.nodes[0].local.cols[0][0] = 0.,
            5 => g.nodes[0].local.cols[0][3] = 1e-14,
            _ => g.nodes[1].local = Mat4::IDENTITY,
        }
        assert_eq!(m.bind_nodes(g), Err(Fault::InvalidField));
        assert_eq!(m.nodes(), Some(&nodes()));
        assert_eq!(world(&m, 0), [8., 2., 0.]);
    }
}

#[test]
fn material_references_are_checked_before_assignment() {
    let mut m = square();
    assert_eq!(m.face_material(0), Ok(None));
    assert!(m.set_face_material(0, Some(0)).is_err());
    m.bind_materials(library(0), Column::from_slice(&[NO_MATERIAL, 1]))
        .unwrap();
    assert_eq!(m.face_material(0), Ok(None));
    assert_eq!(
        m.weld_index().unwrap().check_vertices(0, 2),
        Err(WeldBlock::Material)
    );
    assert!(m.set_face_material(0, Some(NO_MATERIAL)).is_err());
    for bad in 0..5 {
        let mut lib = library(0);
        let mut ids = vec![1, 0];
        match bad {
            0 => ids[1] = 2,
            1 => ids.push(0),
            2 => lib.textures.clear(),
            3 => lib.textures[0] = " \0".into(),
            _ => lib = library(1),
        }
        assert_eq!(
            m.bind_materials(lib, Column::from_slice(&ids)),
            Err(Fault::InvalidField)
        );
        assert_eq!(m.materials(), Some(&library(0)));
        assert_eq!(m.face_material(0), Ok(None));
        assert_eq!(m.face_material(1), Ok(Some(1)));
    }
    let mut out = vec![];
    assert!(write_mesh_obj_writer(&m, &mut out).is_err());
    assert!(out.is_empty());
    m.set_face_material(1, None).unwrap();
    m.delete_face(1).unwrap();
    assert!(m.set_face_material(1, Some(1)).is_err());
    assert_eq!(m.face_material(1), Err(StorageError::InactiveRow));
}

#[test]
fn coincident_edges_check_both_endpoints_every_set_and_the_whole_fan() {
    // Two copies of the same edge with opposite winding.
    let mut m = Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[0., 1., 0., 1., 0., 1.]),
            Column::from_slice(&[0., 0., 1., 0., 0., -1.]),
            Column::filled(6, 0.),
        ],
        corner_vertices: Column::from_slice(&[0, 1, 2, 3, 4, 5]),
        uv_sets: vec![[Column::filled(6, 0.), Column::filled(6, 0.)]; 2],
        corner_normals: Some([
            Column::filled(6, 0.),
            Column::filled(6, 0.),
            Column::filled(6, 1.),
        ]),
        ..Default::default()
    })
    .unwrap();
    m.bind_materials(library(1), Column::from_slice(&[1, 0]))
        .unwrap();
    let before = diagnose(&m).unwrap();
    let locks = m.weld_index().unwrap();
    assert_eq!(m.position(0), m.position(4));
    assert_eq!(locks.check_vertices(0, 4), Err(WeldBlock::Material));
    assert_eq!(locks.check_edges(0, 3), Err(WeldBlock::Material));
    assert_eq!(m.triangle(1), Ok([3, 4, 5]));
    assert_eq!(m.face_material(1), Ok(Some(0)));
    assert_eq!(diagnose(&m).unwrap(), before);
    m.set_face_material(1, Some(1)).unwrap();
    assert_eq!(m.weld_index().unwrap().check_edges(0, 3), Ok(()));
    let clean = m.clone();
    m.set_corner_uv(1, 3, [0.5; 2]).unwrap();
    assert_eq!(m.corner_uv(0, 3), Ok([0.; 2]));
    assert_eq!(m.corner_uv(1, 1), Ok([0.; 2]));
    assert_eq!(
        m.weld_index().unwrap().check_edges(0, 3),
        Err(WeldBlock::Uv(1))
    );
    let mut m = clean.clone();
    m.set_corner_normal(3, [0., 1., 0.]).unwrap();
    assert_eq!(
        m.weld_index().unwrap().check_edges(0, 3),
        Err(WeldBlock::Normal)
    );
    let mut m = clean;
    m.mark_seam(0).unwrap();
    assert_eq!(
        m.weld_index().unwrap().check_vertices(1, 3),
        Err(WeldBlock::Marked)
    );
    assert_eq!(
        m.weld_index().unwrap().check_edges(0, 3),
        Err(WeldBlock::Marked)
    );
    assert!(m.mark_seam(u32::MAX).is_err());

    let mut shared = square();
    shared
        .bind_materials(library(0), Column::from_slice(&[0, 1]))
        .unwrap();
    let locks = shared.weld_index().unwrap();
    // Both endpoints see exactly the same two-material fan.
    assert_eq!(locks.check_vertices(0, 2), Err(WeldBlock::Material));
    assert_eq!(locks.check_vertices(0, 1), Err(WeldBlock::Material));
    assert_eq!(locks.check_edges(2, 3), Err(WeldBlock::Material));
    shared.delete_face(1).unwrap();
    assert_eq!(shared.weld_index().unwrap().check_vertices(0, 0), Ok(()));
    assert_eq!(
        shared.weld_index().unwrap().check_vertices(0, 3),
        Err(WeldBlock::NoIncidentFace)
    );
    assert!(shared.weld_index().unwrap().check_edges(2, 3).is_err());
}

#[test]
fn distinct_obj_indices_lock_even_when_the_numbers_match() {
    for normal in [false, true] {
        let text = std::str::from_utf8(OBJ)
            .unwrap()
            .replace("g b", "g b\nvt 0 0\nvn 0 0 1")
            .replace("f 1/1/1 3", if normal { "f 1/1/2 3" } else { "f 1/5/1 3" });
        let mesh = read_mesh_obj_bytes(text.as_bytes(), &SourceTransform::identity()).unwrap();
        assert_eq!(mesh.corner_uv(0, 0), mesh.corner_uv(0, 3));
        assert_eq!(mesh.corner_normal(0), mesh.corner_normal(3));
        let reason = if normal {
            WeldBlock::Normal
        } else {
            WeldBlock::Uv(0)
        };
        assert_eq!(mesh.weld_index().unwrap().check_edges(2, 3), Err(reason));
    }
}

#[test]
fn clipped_children_retain_materials_nodes_marks_and_corner_sources() {
    let graph = nodes();
    let mut m = read_mesh_obj_bytes(OBJ, &graph.source_transform().unwrap()).unwrap();
    m.bind_nodes(graph.clone()).unwrap();
    m.bind_materials(library(0), Column::from_slice(&[0, 1]))
        .unwrap();
    m.mark_seam(2).unwrap();
    let (m, ()) = m
        .edited_corner(3, Some((0, [2., 0.])), Some([0., 2., 0.]))
        .unwrap();
    let m = m.unwrap();
    let (out, report) = clip_box(&m, [10., 1., -1.], [13., 5., 1.]).unwrap();
    let out = out.unwrap();
    assert_eq!(out.nodes(), Some(&graph));
    assert_eq!(out.source_transform(), m.source_transform());
    assert_eq!(out.materials(), m.materials());
    assert_eq!(diagnose(&out).unwrap().area_m2, 4.);
    assert_eq!(report.face_sources, [0, 0, 1]);
    let mut marks = 0;
    for f in out.faces().iter().unwrap() {
        assert_eq!(
            out.face_material(f),
            m.face_material(report.face_sources[f as usize])
        );
        let tri = out.triangle(f).unwrap();
        for i in 0..3 {
            if out.seam_marked(f * 3 + i).unwrap() {
                marks += 1;
                assert_eq!(world(&out, tri[i as usize]), [12., 4., 0.]);
                assert_eq!(world(&out, tri[((i + 1) % 3) as usize]), [10., 3., 0.]);
            }
        }
    }
    assert_eq!(marks, 1);
    let mut hits = [false; 2];
    let mut shared = None;
    for c in &report.new_corners {
        let face = c.id / 3;
        let source = report.face_sources[face as usize];
        let v = out.triangle(face).unwrap()[(c.id % 3) as usize];
        let expected = std::array::from_fn(|axis| {
            (0..3)
                .map(|i| {
                    c.weights[i] * f64::from(m.corner_uv(0, source * 3 + i as u32).unwrap()[axis])
                })
                .sum::<f64>() as f32
        });
        assert_eq!(out.corner_uv(0, c.id), Ok(expected));
        if world(&out, v) == [10., 3., 0.] {
            assert_eq!(*shared.get_or_insert(v), v);
            hits[source as usize] = true;
            let q = std::f32::consts::FRAC_1_SQRT_2;
            assert_eq!(
                out.corner_normal(c.id).unwrap().unwrap(),
                if source == 0 {
                    [0., 0., 1.]
                } else {
                    [0., q, q]
                }
            );
            assert_eq!(
                out.weld_index().unwrap().check_vertices(v, 2),
                Err(WeldBlock::Material)
            );
        }
    }
    assert_eq!(hits, [true, true]);
    assert!(
        clip_box(&out, [10., 1., -1.], [13., 5., 1.])
            .unwrap()
            .0
            .is_none()
    );
}

#[test]
fn equal_intersections_keep_edited_uv_and_normal_islands_after_reopen() {
    let mut m = square();
    // The edited endpoints swap UVs and tilt in opposite directions.
    // Both midpoint values are identical across the diagonal.
    m.set_corner_uv(0, 3, [1., 1.]).unwrap();
    m.set_corner_uv(0, 4, [0., 0.]).unwrap();
    m.set_corner_normal(3, [1., 0., 1.]).unwrap();
    m.set_corner_normal(4, [-1., 0., 1.]).unwrap();
    let out = clip_box(&m, [0., -1., -1.], [2., 3., 1.])
        .unwrap()
        .0
        .unwrap();
    let bytes = write_mesh_obj_bytes(&out).unwrap();
    let decoded = read_mesh_obj_bytes(&bytes, &SourceTransform::identity()).unwrap();
    for mesh in [&out, &decoded] {
        let mut ids = [None; 2];
        for face in mesh.faces().iter().unwrap() {
            for (k, v) in mesh.triangle(face).unwrap().into_iter().enumerate() {
                if world(mesh, v) == [0., 1., 0.] {
                    let c = face * 3 + k as u32;
                    let group = mesh.obj_names(face).unwrap().unwrap().groups.as_ref();
                    ids[usize::from(group == "b")] = Some(mesh.obj_corner_indices(c).unwrap());
                    assert_eq!(mesh.corner_uv(0, c), Ok([0.5, 0.5]));
                    assert_eq!(mesh.corner_normal(c), Ok(Some([0., 0., 1.])));
                }
            }
        }
        let [a, b] = ids.map(Option::unwrap);
        assert_ne!(a.0, b.0);
        assert_ne!(a.1, b.1);
    }
}

#[test]
fn material_edit_and_clip_publish_one_snapshot_with_reversible_locks() {
    let mut m = read_mesh_obj_bytes(OBJ, &nodes().source_transform().unwrap()).unwrap();
    m.bind_nodes(nodes()).unwrap();
    m.bind_materials(library(0), Column::filled(2, 0)).unwrap();
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(m)).unwrap();
    let store = SceneStore::new(scene, 0, usize::MAX, |_| Metadata {
        name: "m1".into(),
        rev: 1,
    })
    .unwrap();
    let plan = [Step::On(id, 1), Step::Action];
    let options = Options {
        if_rev: None,
        reserve_bytes: 0,
        budget_bytes: usize::MAX,
    };
    let mut batch = store.begin(options, &plan).unwrap();
    batch
        .step(|e| {
            e.edit_mesh(|m| {
                let mut next = m.clone();
                next.set_face_material(1, Some(1))?;
                next.mark_seam(2)?;
                Ok((Some(next), ()))
            })
        })
        .unwrap();
    batch
        .step(|e| e.edit_mesh(|m| clip_box(m, [10., 1., -1.], [13., 5., 1.])))
        .unwrap();
    let (_, head) = batch.commit_with_id().unwrap();
    let after = store.snapshot();
    let undo = store.undo(head).unwrap();
    let undone = store.snapshot();
    store.redo(Some(undo.tx_id)).unwrap();
    for (root, changed) in [(&after, true), (&undone, false), (&store.snapshot(), true)] {
        let Object::Mesh(m) = root.state().objects().get(id).unwrap() else {
            unreachable!()
        };
        assert_eq!(m.materials(), Some(&library(0)));
        assert_eq!(m.nodes(), Some(&nodes()));
        assert_eq!(
            m.face_material(if changed { 2 } else { 1 }),
            Ok(Some(u32::from(changed)))
        );
        assert_eq!(diagnose(m).unwrap().area_m2, if changed { 4. } else { 8. });
        assert_eq!(
            (0..m.columns().corner_vertices.len()).any(|i| m.seam_marked(i as u32).unwrap()),
            changed
        );
    }
}

#[test]
fn one_corner_commit_is_rebindable_reversible_and_atomic() {
    let mut m = square();
    m.bind_materials(library(0), Column::from_slice(&[0, 1]))
        .unwrap();
    for (uv, n) in [
        ((0, [0.; 2]), [0.; 3]),
        ((0, [f32::NAN, 1.]), [1., 0., 0.]),
        ((1, [0.; 2]), [1., 0., 0.]),
    ] {
        assert!(m.edited_corner(3, Some(uv), Some(n)).is_err());
    }
    assert!(m.edited_corner(6, None, None).is_err());
    assert!(
        m.edited_corner(3, Some((0, [0.; 2])), None)
            .unwrap()
            .0
            .is_none()
    );
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(m)).unwrap();
    let store = SceneStore::new(scene, 0, usize::MAX, |_| Metadata {
        name: "m1".into(),
        rev: 1,
    })
    .unwrap();
    let before = store.snapshot();
    let selected = SelectionIndex::at(&before, id, Domain::Vertex)
        .unwrap()
        .explicit([0, 2])
        .unwrap();
    let plan = [Step::On(id, 1), Step::Action];
    let options = Options {
        if_rev: None,
        reserve_bytes: 0,
        budget_bytes: usize::MAX,
    };
    let mut batch = store.begin(options, &plan).unwrap();
    batch
        .step(|e| e.edit_mesh(|m| m.edited_corner(3, Some((0, [0.5; 2])), None)))
        .unwrap();
    let failure = batch
        .step(|e| e.edit_mesh(|m| m.edited_corner(3, None, Some([0.; 3]))))
        .unwrap_err();
    assert_eq!(failure.fault, Fault::InvalidField);
    assert!(std::sync::Arc::ptr_eq(&before, &store.snapshot()));
    let mut batch = store.begin(options, &plan[..1]).unwrap();
    batch
        .step(|e| e.edit_mesh(|m| m.edited_corner(3, Some((0, [0.5; 2])), Some([0., 1., 0.]))))
        .unwrap();
    let (_, head) = batch.commit_with_id().unwrap();
    let after = store.snapshot();
    assert_eq!(
        SelectionIndex::at(&after, id, Domain::Vertex)
            .unwrap()
            .rebind(&selected)
            .unwrap()
            .retained,
        2
    );
    let undo = store.undo(head).unwrap();
    let undone = store.snapshot();
    store.redo(Some(undo.tx_id)).unwrap();
    for (root, changed) in [
        (&before, false),
        (&after, true),
        (&undone, false),
        (&store.snapshot(), true),
    ] {
        let Object::Mesh(m) = root.state().objects().get(id).unwrap() else {
            unreachable!()
        };
        assert_eq!(m.triangle(0), Ok([0, 1, 2]));
        assert_eq!(m.triangle(1), Ok([0, 2, 3]));
        assert_eq!(m.position(0), Ok([-1., 0., 0.]));
        assert_eq!(m.obj_corner_indices(0), m.obj_corner_indices(3));
        assert_eq!(m.corner_uv(0, 0), Ok([0.; 2]));
        assert_eq!(m.corner_normal(0), Ok(Some([0., 0., 1.])));
        assert_eq!(
            m.corner_uv(0, 3),
            Ok(if changed { [0.5; 2] } else { [0.; 2] })
        );
        assert_eq!(
            m.corner_normal(3),
            Ok(Some(if changed { [0., 1., 0.] } else { [0., 0., 1.] }))
        );
        assert_eq!(m.materials(), Some(&library(0)));
        assert_eq!(m.face_material(1), Ok(Some(1)));
    }
}
