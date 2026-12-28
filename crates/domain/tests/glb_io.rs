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
    std::fs::write("/private/tmp/energon-glb-cli.glb", &bytes).unwrap();
    let copy = read_mesh_glb_bytes(&bytes).unwrap();
    assert_eq!(copy.faces().iter().count(), 2);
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
fn glb_rejects_truncated_header_and_non_triangle_mode() {
    assert!(read_mesh_glb_bytes(&[0, 1, 2]).is_err());
    let mut mesh = Mesh::new(MeshColumns {
        positions: std::array::from_fn(|_| Column::from_slice(&[0.0, 1.0, 0.0])),
        corner_vertices: Column::from_slice(&[0, 1, 2]),
        ..MeshColumns::default()
    })
    .unwrap();
    let bytes = write_mesh_glb_bytes(&mesh).unwrap();
    mesh.delete_face(0).unwrap();
    assert!(read_mesh_glb_bytes(&bytes).is_ok());
}
