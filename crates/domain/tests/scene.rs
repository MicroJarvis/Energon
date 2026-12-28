use energon_core::{Column, PAGE_LEN, StorageError::*};
use energon_domain::{
    GaussianColumns, Gaussians, LayoutError::*, Mesh, MeshColumns, Object, Scene, SceneSnapshot,
};

fn seam() -> MeshColumns {
    MeshColumns {
        positions: [
            Column::from_slice(&[0., 1., 1., 0.]),
            Column::from_slice(&[0., 0., 1., 1.]),
            Column::filled(4, 0.),
        ],
        vertex_normals: None,
        vertex_rgb: None,
        corner_vertices: Column::from_slice(&[0, 1, 2, 0, 2, 3]),
        uv_sets: vec![
            [
                Column::from_slice(&[0., 1., 1., 0.5, 1., 0.5]),
                Column::filled(6, 0.),
            ],
            [Column::filled(6, 0.25), Column::filled(6, 0.75)],
        ],
        corner_normals: Some(std::array::from_fn(|i| {
            Column::filled(6, if i == 2 { 1. } else { 0. })
        })),
        face_materials: Some(Column::from_slice(&[4, 9])),
        face_groups: Some(Column::from_slice(&[1, 2])),
    }
}

fn splats(n: usize, rest: usize) -> GaussianColumns {
    GaussianColumns {
        centers: std::array::from_fn(|i| Column::filled(n, i as f32)),
        log_scales: std::array::from_fn(|_| Column::filled(n, -2.)),
        rotations_wxyz: std::array::from_fn(|i| Column::filled(n, if i == 0 { 1. } else { 0. })),
        opacity_logits: Column::filled(n, -1.),
        sh_dc: std::array::from_fn(|_| Column::filled(n, 0.)),
        sh_rest: (0..rest).map(|i| Column::filled(n, i as f32)).collect(),
    }
}

#[test]
fn seam_keeps_independent_uv_sets_and_face_attributes_on_shared_position() {
    let mut mesh = Mesh::new(seam()).unwrap();
    assert_eq!(mesh.triangle(0).unwrap()[0], mesh.triangle(1).unwrap()[0]);
    mesh.set_position(0, [2., 3., 4.]).unwrap();
    assert_eq!(mesh.position(0), Ok([2., 3., 4.]));
    assert_eq!(mesh.corner_uv(0, 0), Ok([0., 0.]));
    assert_eq!(mesh.corner_uv(0, 3), Ok([0.5, 0.]));
    mesh.set_corner_uv(0, 3, [0.8, 0.9]).unwrap();
    assert_eq!(mesh.corner_uv(0, 0), Ok([0., 0.]));
    assert_eq!(mesh.corner_uv(0, 3), Ok([0.8, 0.9]));
    assert_eq!(mesh.corner_uv(1, 3), Ok([0.25, 0.75]));
    assert_eq!(
        mesh.columns().face_materials.as_ref().unwrap().get(1),
        Ok(9)
    );
    assert_eq!(mesh.columns().face_groups.as_ref().unwrap().get(0), Ok(1));
    assert_eq!(mesh.set_corner_uv(2, 0, [1.; 2]), Err(OutOfBounds));
    assert_eq!(mesh.set_corner_uv(0, 6, [1.; 2]), Err(OutOfBounds));
    assert_eq!(mesh.set_position(4, [1.; 3]), Err(OutOfBounds));
}

#[test]
fn tombstones_hide_incident_faces_and_corners_without_compacting() {
    let mut mesh = Mesh::new(seam()).unwrap();
    let saved = mesh.clone();
    assert_eq!(mesh.delete_vertex(1), Ok(true));
    assert_eq!(mesh.delete_vertex(1), Ok(false));
    assert_eq!(mesh.position(1), Err(InactiveRow));
    assert_eq!(mesh.set_position(1, [0.; 3]), Err(InactiveRow));
    assert_eq!(
        mesh.vertices().iter().unwrap().collect::<Vec<_>>(),
        [0, 2, 3]
    );
    assert_eq!(mesh.faces().iter().unwrap().collect::<Vec<_>>(), [1]);
    assert_eq!(mesh.triangle(0), Err(InactiveRow));
    assert_eq!(mesh.corner_uv(0, 2), Err(InactiveRow));
    assert_eq!(mesh.set_corner_uv(0, 2, [0.; 2]), Err(InactiveRow));
    assert_eq!(mesh.triangle(1), Ok([0, 2, 3]));
    assert_eq!(mesh.delete_face(1), Ok(true));
    assert_eq!(mesh.faces().iter().unwrap().next(), None);
    assert_eq!(saved.faces().iter().unwrap().count(), 2);
    assert!(
        saved
            .columns()
            .corner_vertices
            .page_ids()
            .eq(mesh.columns().corner_vertices.page_ids())
    );
}

#[test]
fn reject_misaligned_domains_indices_and_sh_layouts() {
    let mut m = seam();
    m.corner_vertices.set(0, 4).unwrap();
    assert!(matches!(Mesh::new(m), Err(InvalidTriangle)));
    let mut m = seam();
    m.corner_vertices.extend_from_slice(&[0]).unwrap();
    assert!(matches!(Mesh::new(m), Err(InvalidTriangle)));
    let mut m = seam();
    m.uv_sets[0][1] = Column::filled(4, 0.);
    assert!(matches!(Mesh::new(m), Err(LengthMismatch)));
    let mut m = seam();
    m.face_materials = Some(Column::filled(6, 0));
    assert!(matches!(Mesh::new(m), Err(LengthMismatch)));
    let mut g = splats(1, 45);
    g.sh_rest[44] = Column::default();
    assert!(matches!(Gaussians::new(3, g), Err(LengthMismatch)));
    let mut g = splats(1, 0);
    g.rotations_wxyz[2] = Column::default();
    assert!(matches!(Gaussians::new(0, g), Err(LengthMismatch)));
    assert!(matches!(
        Gaussians::new(4, splats(0, 0)),
        Err(InvalidShDegree)
    ));
    for (degree, rest) in [(0, 0), (1, 9), (2, 24), (3, 45)] {
        let gs = Gaussians::new(degree, splats(1, rest)).unwrap();
        assert_eq!(gs.sh_degree(), degree);
        assert_eq!(gs.columns().sh_rest.len(), rest);
        assert!(matches!(
            Gaussians::new(degree, splats(1, rest + 1)),
            Err(InvalidShCount)
        ));
    }
}

#[test]
fn zero_row_assets_are_valid_and_reject_element_access() {
    let mut scene = Scene::default();
    let m = scene
        .insert(Object::Mesh(Mesh::new(MeshColumns::default()).unwrap()))
        .unwrap();
    let g = scene
        .insert(Object::Gaussians(
            Gaussians::new(0, GaussianColumns::default()).unwrap(),
        ))
        .unwrap();
    let Object::Mesh(mesh) = scene.get_mut(m).unwrap() else {
        panic!()
    };
    assert_eq!(mesh.vertices().iter().unwrap().count(), 0);
    assert_eq!(mesh.position(0), Err(OutOfBounds));
    assert_eq!(mesh.set_position(0, [0.; 3]), Err(OutOfBounds));
    assert_eq!(mesh.delete_face(0), Err(OutOfBounds));
    assert_eq!(mesh.triangle(0), Err(OutOfBounds));
    assert_eq!(mesh.corner_uv(0, 0), Err(OutOfBounds));
    let Object::Gaussians(gs) = scene.get_mut("g1").unwrap() else {
        panic!()
    };
    assert_eq!(gs.center(0), Err(OutOfBounds));
    assert_eq!(gs.set_center(0, [0.; 3]), Err(OutOfBounds));
    assert_eq!(gs.delete(0), Err(OutOfBounds));
    assert_eq!(gs.active().words().chunks().len(), 0);
    let snapshot = SceneSnapshot::new(5, scene);
    assert!(snapshot.read_at(4).is_none());
    let Object::Gaussians(gs) = snapshot.read_at(5).unwrap().get(g).unwrap() else {
        panic!()
    };
    assert_eq!(gs.columns().centers[0].chunks().len(), 0);
}

#[test]
fn gaussian_writes_preserve_raw_parameters_and_stable_deleted_rows() {
    let mut gs = Gaussians::new(3, splats(3, 45)).unwrap();
    gs.set_center(1, [1., 2., 3.]).unwrap();
    gs.set_log_scale(1, [-3., -4., -5.]).unwrap();
    gs.set_rotation_wxyz(1, [0., 1., 0., 0.]).unwrap();
    gs.set_opacity_logit(1, -9.).unwrap();
    gs.set_sh_dc(1, [0.1, 0.2, 0.3]).unwrap();
    gs.set_sh_rest(1, 44, -0.8).unwrap();
    assert_eq!(gs.set_sh_rest(1, 45, 1.), Err(OutOfBounds));
    assert_eq!(gs.center(1), Ok([1., 2., 3.]));
    let c = gs.columns();
    assert_eq!(c.log_scales[2].get(1), Ok(-5.));
    assert_eq!(c.rotations_wxyz[0].get(1), Ok(0.));
    assert_eq!(c.rotations_wxyz[1].get(1), Ok(1.));
    assert_eq!(c.opacity_logits.get(1), Ok(-9.));
    assert_eq!(c.sh_dc[2].get(1), Ok(0.3));
    assert_eq!(c.sh_rest[44].get(1), Ok(-0.8));
    assert_eq!(gs.delete(1), Ok(true));
    assert_eq!(gs.active().iter().unwrap().collect::<Vec<_>>(), [0, 2]);
    assert_eq!(gs.active().words().get(0), Ok(5));
    assert_eq!(gs.center(1), Err(InactiveRow));
    assert_eq!(gs.set_opacity_logit(1, 0.), Err(InactiveRow));
    assert_eq!(gs.columns().opacity_logits.get(1), Ok(-9.));
    assert_eq!(gs.columns().sh_rest[44].get(2), Ok(44.));
}

#[test]
fn versioned_upload_borrows_exact_slices_and_reuses_clean_pages() {
    let mut scene = Scene::default();
    scene
        .insert(Object::Mesh(Mesh::new(seam()).unwrap()))
        .unwrap();
    let g = scene
        .insert(Object::Gaussians(
            Gaussians::new(0, splats(PAGE_LEN + 2, 0)).unwrap(),
        ))
        .unwrap();
    let before = SceneSnapshot::new(7, scene.clone());
    let Object::Mesh(mesh) = scene.get_mut("m1").unwrap() else {
        panic!()
    };
    mesh.set_position(0, [2.; 3]).unwrap();
    let Object::Gaussians(gs) = scene.get_mut(g).unwrap() else {
        panic!()
    };
    gs.set_center(PAGE_LEN as u32, [3., 4., 5.]).unwrap();
    let after = SceneSnapshot::new(8, scene);
    assert!(after.read_at(7).is_none());
    assert!(before.read_at(8).is_none());
    let a = before.read_at(7).unwrap();
    let b = after.read_at(8).unwrap();
    let Object::Mesh(old_mesh) = a.get("m1").unwrap() else {
        panic!()
    };
    let Object::Mesh(new_mesh) = b.get("m1").unwrap() else {
        panic!()
    };
    assert_eq!(old_mesh.position(0), Ok([0.; 3]));
    assert_eq!(
        new_mesh.columns().positions[0]
            .chunks()
            .next()
            .unwrap()
            .unwrap(),
        &[2., 1., 1., 0.]
    );
    let Object::Gaussians(old) = a.get(g).unwrap() else {
        panic!()
    };
    let Object::Gaussians(new) = b.get("g1").unwrap() else {
        panic!()
    };
    assert_eq!(old.center(PAGE_LEN as u32), Ok([0., 1., 2.]));
    let mut xs = new.columns().centers[0].chunks();
    let first = xs.next().unwrap().unwrap();
    assert_eq!(first.len(), PAGE_LEN);
    assert_eq!(
        first,
        old.columns().centers[0].chunks().next().unwrap().unwrap()
    );
    assert_eq!(xs.next(), Some(Ok(vec![3., 0.])));
    assert_eq!(xs.next(), None);
    assert!(
        old.columns()
            .opacity_logits
            .page_ids()
            .eq(new.columns().opacity_logits.page_ids())
    );
}
