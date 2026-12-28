use energon_core::Column;
use energon_domain::{
    Mat4, Material, MaterialLibrary, Mesh, MeshColumns, MeshNode, MeshNodes, NO_MATERIAL,
    read_mesh_glb_bytes, write_mesh_glb_bytes,
};

#[test]
fn glb_roundtrip_preserves_corner_uv_and_material_partition() {
    let mut mesh = Mesh::new(MeshColumns {
        positions: std::array::from_fn(|axis| {
            Column::from_slice(&[
                0.0,
                if axis == 0 { 1.0 } else { 0.0 },
                if axis == 1 { 1.0 } else { 0.0 },
                if axis == 2 { 1.0 } else { 0.0 },
            ])
        }),
        corner_vertices: Column::from_slice(&[0, 1, 2, 0, 2, 3]),
        uv_sets: vec![[
            Column::from_slice(&[0.0, 1.0, 1.0, 0.0, 1.0, 0.0]),
            Column::from_slice(&[0.0, 0.0, 1.0, 0.0, 1.0, 1.0]),
        ]],
        face_materials: Some(Column::from_slice(&[0, NO_MATERIAL])),
        ..MeshColumns::default()
    })
    .unwrap();
    mesh.bind_materials(
        MaterialLibrary {
            textures: vec![],
            materials: vec![Material {
                name: Some("mat".into()),
                base_color: None,
            }],
        },
        Column::from_slice(&[0, NO_MATERIAL]),
    )
    .unwrap();
    let bytes = write_mesh_glb_bytes(&mesh).unwrap();
    let copy = read_mesh_glb_bytes(&bytes).unwrap();
    assert_eq!(copy.faces().iter().unwrap().count(), 2);
    assert_eq!(copy.corner_uv(0, 4).unwrap(), [1.0, 1.0]);
    assert_eq!(copy.face_material(0).unwrap(), Some(0));
    assert_eq!(copy.face_material(1).unwrap(), None);
    assert_eq!(
        copy.materials().unwrap().materials[0].name.as_deref(),
        Some("mat")
    );
    mesh.bind_nodes(MeshNodes {
        nodes: vec![
            MeshNode {
                name: Some("root".into()),
                parent: None,
                local: Mat4::IDENTITY,
            },
            MeshNode {
                name: Some("child".into()),
                parent: Some(0),
                local: Mat4::IDENTITY,
            },
        ],
        mesh_node: 0,
    })
    .unwrap();
    let nodes_copy = read_mesh_glb_bytes(&write_mesh_glb_bytes(&mesh).unwrap()).unwrap();
    assert_eq!(nodes_copy.nodes(), mesh.nodes());
}

#[test]
fn glb_rejects_truncated_header_and_empty_export() {
    assert!(read_mesh_glb_bytes(&[0, 1, 2]).is_err());
    let mut mesh = Mesh::new(MeshColumns {
        positions: std::array::from_fn(|_| Column::from_slice(&[0.0, 1.0, 0.0])),
        corner_vertices: Column::from_slice(&[0, 1, 2]),
        ..MeshColumns::default()
    })
    .unwrap();
    let bytes = write_mesh_glb_bytes(&mesh).unwrap();
    mesh.delete_face(0).unwrap();
    assert!(write_mesh_glb_bytes(&mesh).is_err());
    assert!(read_mesh_glb_bytes(&bytes).is_ok());
}

#[path = "support/glb.rs"]
mod samples;

#[test]
fn interleaved_attributes_and_shared_references_survive_edits() {
    let mut mesh = read_mesh_glb_bytes(&samples::fixture("", "")).unwrap();
    assert_eq!(mesh.vertices().iter().unwrap().count(), 3);
    assert_eq!(mesh.nodes().unwrap().nodes[2].parent, Some(1));
    let lib = mesh.materials().unwrap();
    assert_eq!(lib.materials[0].name.as_deref(), Some("材质🎨"));
    assert_eq!(lib.textures.len(), 3);
    assert_eq!(
        lib.materials
            .iter()
            .map(|m| m.base_color.unwrap().texture)
            .collect::<Vec<_>>(),
        [1, 0, 1]
    );
    assert_eq!(mesh.texture_bytes().unwrap(), [samples::PNG, samples::JPEG]);
    let world = |m: &Mesh, i| {
        let p = m.position(m.corner_vertex(i).unwrap()).unwrap();
        let shift = m.source_transform().origin_shift();
        std::array::from_fn::<_, 3, _>(|j| shift[j] + f64::from(p[j]))
    };
    for (i, p) in [[4., 22., 42.], [4., 24., 42.], [1., 22., 42.]]
        .iter()
        .enumerate()
    {
        for (a, b) in world(&mesh, i as u32).iter().zip(p) {
            assert!((a - b).abs() < 1e-6)
        }
    }
    assert_eq!(mesh.corner_uv(0, 0).unwrap(), [0., 1.]);
    assert_eq!(mesh.corner_uv(0, 3).unwrap(), [1., 0.]);
    assert_eq!(mesh.corner_normal(0).unwrap().unwrap(), [0., 0., 1.]);
    assert!((mesh.corner_normal(3).unwrap().unwrap()[1] - 1.).abs() < 1e-6);
    mesh.set_corner_uv(0, 0, [0.25, 0.75]).unwrap();
    mesh.set_corner_normal(0, [1., 0., 0.]).unwrap();
    mesh.set_face_material(2, Some(2)).unwrap();
    mesh.set_position(0, [1., 0., 0.]).unwrap();
    let copy = read_mesh_glb_bytes(&write_mesh_glb_bytes(&mesh).unwrap()).unwrap();
    assert_eq!(copy.nodes(), mesh.nodes());
    assert_eq!(copy.materials(), mesh.materials());
    assert_eq!(copy.texture_bytes(), mesh.texture_bytes());
    for i in 0..9 {
        assert_eq!(copy.face_material(i / 3), mesh.face_material(i / 3));
        assert_eq!(copy.corner_uv(0, i), mesh.corner_uv(0, i));
        for (a, b) in world(&copy, i).into_iter().zip(world(&mesh, i)) {
            assert!((a - b).abs() < 1e-6)
        }
        for (a, b) in copy
            .corner_normal(i)
            .unwrap()
            .unwrap()
            .into_iter()
            .zip(mesh.corner_normal(i).unwrap().unwrap())
        {
            assert!((a - b).abs() < 1e-6)
        }
    }
}
#[test]
fn repair_and_clip_retain_embedded_glb_resources() -> Result<(), energon_domain::Fault> {
    use energon_domain::{mesh_clip::clip_box, mesh_repair::repair_mesh};

    let mesh = read_mesh_glb_bytes(&samples::fixture("", "")).unwrap();
    let (repaired, report) = repair_mesh(&mesh, Default::default())?;
    assert_eq!(report.removed_duplicate_faces.len(), 2);
    let repaired = repaired.expect("duplicate triangles must be removed");
    let (clipped, _) = clip_box(&repaired, [2., 20., 40.], [5., 25., 44.])?;
    let clipped = clipped.expect("box must cut the triangle");
    for edited in [&repaired, &clipped] {
        assert_eq!(edited.texture_bytes(), mesh.texture_bytes());
        assert_eq!(edited.materials(), mesh.materials());
        assert_eq!(edited.nodes(), mesh.nodes());
    }
    Ok(())
}

#[test]
fn reflected_node_swaps_whole_corners_once() {
    let input = samples::fixture("[2,3,4]", "[-2,3,4]");
    let mesh = read_mesh_glb_bytes(&input).unwrap();
    assert_eq!(mesh.triangle(0).unwrap(), [0, 2, 1]);
    let copy = read_mesh_glb_bytes(&write_mesh_glb_bytes(&mesh).unwrap()).unwrap();
    for i in 0..9 {
        assert_eq!(mesh.corner_uv(0, i), copy.corner_uv(0, i));
        assert_eq!(
            mesh.position(mesh.corner_vertex(i).unwrap()),
            copy.position(copy.corner_vertex(i).unwrap())
        );
    }
}
#[test]
fn invalid_profiles_and_corrupt_references_are_rejected() {
    for (i, (expected, bytes)) in samples::invalid().into_iter().enumerate() {
        let err = read_mesh_glb_bytes(&bytes)
            .err()
            .unwrap_or_else(|| panic!("accepted case {i}"));
        assert_eq!(
            matches!(err, energon_domain::GlbIoError::Unsupported(_)),
            expected == "unsupported",
            "case {i} {err}"
        );
    }
}
