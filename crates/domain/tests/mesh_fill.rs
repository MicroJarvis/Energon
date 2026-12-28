use energon_core::Column;
use energon_domain::{
    Material, MaterialLibrary, Mesh, MeshColumns, SourceTransform,
    mesh_diagnostics::{Metric, diagnose},
    mesh_repair::{FillReport, FillScope, FillStatus, fill_holes},
    read_mesh_glb_bytes, read_mesh_obj_bytes, write_mesh_glb_bytes, write_mesh_obj_bytes,
};
use std::collections::BTreeSet;

fn columns(p: &[[f32; 3]], faces: &[[u32; 3]]) -> MeshColumns {
    MeshColumns {
        positions: std::array::from_fn(|axis| {
            Column::from_slice(&p.iter().map(|v| v[axis]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(faces.as_flattened()),
        ..Default::default()
    }
}

fn all(m: &Mesh) -> FillScope {
    FillScope::Vertices(m.vertices().iter().unwrap().collect())
}

fn inventory(mesh: &Mesh) -> FillReport {
    let (out, report) = fill_holes(mesh, FillScope::List).unwrap();
    assert!(out.is_none());
    report
}

fn annulus(variant: usize) -> (Mesh, FillScope) {
    let mut points = [
        [1., 1., 0.],
        [2., 1., 0.],
        [2., 2., 0.25],
        [1., 2., 0.],
        [0., 0., 0.],
        [3., 0., 0.],
        [3., 3., 0.],
        [0., 3., 0.],
    ];
    let mut faces = vec![];
    let remap = |i: u32| (i * (1 + 2 * (variant as u32 % 4)) + variant as u32 / 4) % 8;
    let mut ordered = points;
    for (i, p) in points.iter_mut().enumerate() {
        if variant % 2 == 1 {
            *p = p.map(|x| if x == 0. { -0. } else { x });
        }
        ordered[remap(i as u32) as usize] = *p;
    }
    for i in 0..4 {
        let j = (i + 1) % 4;
        for face in [[4 + i, 4 + j, j], [4 + i, j, i]] {
            let mut face = face.map(remap);
            face.rotate_left((faces.len() + variant) % 3);
            faces.push(face);
        }
    }
    if variant % 3 == 1 {
        faces.reverse();
    }
    faces.rotate_left(variant % 8);
    let mut cols = columns(&ordered, &faces);
    for scale in [1., 2.] {
        cols.uv_sets.push(std::array::from_fn(|axis| {
            Column::from_slice(
                &faces
                    .iter()
                    .flatten()
                    .map(|&v| ordered[v as usize][axis] * scale)
                    .collect::<Vec<_>>(),
            )
        }));
    }
    cols.corner_normals = Some([0., 0., 1.].map(|v| Column::filled(24, v)));
    cols.face_materials = Some(Column::filled(8, 4));
    cols.face_groups = Some(Column::filled(8, 7));
    (
        Mesh::new(cols).unwrap(),
        FillScope::Vertices((0..4).map(remap).collect()),
    )
}

#[test]
fn curved_cap_all_permutations_and_corner_provenance() {
    let mut reference = None;
    for variant in 0..96 {
        let (mesh, scope) = annulus(variant);
        let (out, report) = fill_holes(&mesh, scope).unwrap();
        assert_eq!(report.added_faces, 2, "{report:?}");
        let out = out.unwrap();
        let mut signature = Vec::new();
        for b in &report.boundaries {
            let mut triangles = Vec::new();
            if let FillStatus::Closed {
                first_face,
                corner_sources,
            } = &b.status
            {
                assert_eq!(*first_face, 8);
                for (k, &src) in corner_sources.iter().flatten().enumerate() {
                    let c = 24 + k as u32;
                    assert_eq!(
                        mesh.corner_vertex(src).unwrap(),
                        out.corner_vertex(c).unwrap()
                    );
                    let p = out.position(out.corner_vertex(c).unwrap()).unwrap();
                    let uv = [0, 1].map(|set| out.corner_uv(set, c).unwrap());
                    assert_eq!(uv, [[p[0], p[1]], [2. * p[0], 2. * p[1]]]);
                    assert_eq!(out.corner_normal(c).unwrap(), Some([0., 0., 1.]));
                    assert_eq!(out.face_material(c / 3).unwrap(), Some(4));
                    assert_eq!(
                        out.columns()
                            .face_groups
                            .as_ref()
                            .unwrap()
                            .get((c / 3) as usize)
                            .unwrap(),
                        7
                    );
                    triangles.push((p, uv));
                }
            } else {
                assert_eq!(b.status, FillStatus::Preserved);
            }
            signature.push((b.id.clone(), b.bounds, triangles));
        }
        assert_eq!(
            reference.get_or_insert_with(|| signature.clone()),
            &signature
        );
        let diag = diagnose(&out).unwrap();
        assert_eq!(diag.boundary_loops, Metric::Measured(1));
        assert_eq!(diag.inconsistent_winding_edges, 0);
        assert!(
            diag.non_manifold_vertices.is_empty()
                && diag.duplicate_faces.is_empty()
                && diag.degenerate_faces.is_empty()
        );
        assert_eq!(diag.self_intersections, Metric::Measured(0));
    }
}

fn blocked(mesh: &Mesh, scope: FillScope, reason: &'static str) {
    let before = inventory(mesh);
    let (out, report) = fill_holes(mesh, scope).unwrap();
    assert!(out.is_none() && report.added_faces == 0, "{report:?}");
    assert!(
        report
            .boundaries
            .iter()
            .any(|b| b.status == FillStatus::Unrepaired(reason)),
        "{report:?}"
    );
    assert_eq!(before, inventory(mesh));
}

#[test]
fn all_fans_material_second_uv_seam_zero_uv_and_normals_are_gates() {
    for variant in 0..6 {
        let (mesh, scope) = annulus(0);
        let mut cols = mesh.columns().clone();
        let reason = match variant {
            0 => {
                cols.face_materials.as_mut().unwrap().set(0, 6).unwrap();
                "material_conflict"
            }
            1 => {
                cols.uv_sets[1][1].set(2, 8.).unwrap();
                "uv_seam"
            }
            2 => {
                cols.uv_sets[1][1] = Column::filled(24, 0.);
                "uv_orientation_or_overlap"
            }
            3 => {
                cols.corner_normals.as_mut().unwrap()[2] = Column::filled(24, -1.);
                "normal_conflict"
            }
            4 => {
                cols.uv_sets[0][0].set(0, 99.).unwrap();
                "uv_orientation_or_overlap"
            }
            _ => "uv_seam",
        };
        let mut mesh = Mesh::new(cols).unwrap();
        if variant == 5 {
            mesh.mark_seam(2).unwrap();
        }
        blocked(&mesh, scope, reason);
    }
}

#[test]
fn pinch_overfull_winding_duplicate_and_intersection_never_publish() {
    let points = [
        [0., 0., 0.],
        [2., 0., 0.],
        [0., 2., 0.],
        [0., 0., -1.],
        [0.25, 0.25, -0.1],
        [0.25, 0.25, 0.2],
        [0.5, 0.5, 0.2],
    ];
    let sides = [[0, 1, 3], [1, 2, 3], [2, 0, 3]];
    for (faces, reason) in [
        (vec![[0, 1, 2], [0, 4, 5]], "non_manifold"),
        (vec![[0, 1, 2], [0, 1, 3], [1, 0, 4]], "non_manifold"),
        (vec![sides[0], sides[1], [0, 2, 3]], "winding_conflict"),
        (vec![[0, 1, 2]], "intersection"),
    ] {
        let mesh = Mesh::new(columns(&points, &faces)).unwrap();
        blocked(&mesh, all(&mesh), reason);
    }
    let mut faces = sides.to_vec();
    faces.push([4, 5, 6]);
    let mut mesh = Mesh::new(columns(&points, &faces)).unwrap();
    let scope = || FillScope::Faces([0, 1, 2].into());
    blocked(&mesh, scope(), "intersection");
    mesh.delete_face(3).unwrap();
    let (out, report) = fill_holes(&mesh, scope()).unwrap();
    assert_eq!(report.added_faces, 1);
    let out = out.unwrap();
    assert!(!out.faces().is_active(3).unwrap());
    assert!(out.faces().is_active(4).unwrap());
    assert!(inventory(&out).boundaries.is_empty());
}

#[test]
fn obj_ids_survive_and_equal_valued_separate_declarations_block() {
    let input = "v 1 1 0\nv 2 1 0\nv 2 2 0\nv 1 2 0\nv 0 0 0\nv 3 0 0\nv 3 3 0\nv 0 3 0\nvt 1 1\nvt 2 1\nvt 2 2\nvt 1 2\nvt 0 0\nvt 3 0\nvt 3 3\nvt 0 3\nvt 1 1\nvn 0 0 1\ng rim\nf 5/5/1 6/6/1 2/2/1\nf 5/5/1 2/2/1 1/1/1\nf 6/6/1 7/7/1 3/3/1\nf 6/6/1 3/3/1 2/2/1\nf 7/7/1 8/8/1 4/4/1\nf 7/7/1 4/4/1 3/3/1\nf 8/8/1 5/5/1 1/1/1\nf 8/8/1 1/1/1 4/4/1\n";
    let read = |data: &[u8]| read_mesh_obj_bytes(data, &SourceTransform::identity()).unwrap();
    let scope = || FillScope::Vertices((0..4).collect());
    blocked(
        &read(input.replacen("1/1/1", "1/9/1", 1).as_bytes()),
        scope(),
        "uv_seam",
    );
    let mesh = read(input.as_bytes());
    let out = fill_holes(&mesh, scope()).unwrap().0.unwrap();
    let fresh = read(&write_mesh_obj_bytes(&out).unwrap());
    for c in 0..30 {
        let v = out.corner_vertex(c).unwrap();
        for m in [&out, &fresh] {
            assert_eq!(m.obj_corner_indices(c).unwrap(), (Some(v), Some(0)));
            assert_eq!(m.obj_names(c / 3).unwrap(), mesh.obj_names(0).unwrap());
        }
    }
}

fn panels(w: u32, h: u32) -> (Mesh, FillScope) {
    let mut points = Vec::new();
    let mut faces = Vec::new();
    let mut materials = Vec::new();
    let mut selected = BTreeSet::new();
    for panel in 0..3 {
        let base = points.len() as u32;
        for y in 0..=h {
            for x in 0..=w {
                points.push([(x + panel * (w + 10)) as f32, y as f32, 0.]);
            }
        }
        for y in 0..h {
            for x in 0..w {
                let a = base + y * (w + 1) + x;
                let [b, c, d] = [a + 1, a + w + 2, a + w + 1];
                if (x, y) == (w / 2, h / 2) {
                    selected.extend([a, b, c, d]);
                } else {
                    faces.extend([[a, b, c], [a, c, d]]);
                    materials.extend([panel; 2]);
                }
            }
        }
    }
    let mut cols = columns(&points, &faces);
    cols.uv_sets.push(std::array::from_fn(|axis| {
        Column::from_slice(
            &faces
                .iter()
                .flatten()
                .map(|&v| points[v as usize][axis] / 1024.)
                .collect::<Vec<_>>(),
        )
    }));
    cols.corner_normals = Some([0., 0., 1.].map(|v| Column::filled(faces.len() * 3, v)));
    let mut mesh = Mesh::new(cols).unwrap();
    mesh.bind_materials(
        MaterialLibrary {
            materials: (0..3)
                .map(|i| Material {
                    name: Some(format!("panel{i}")),
                    base_color: None,
                })
                .collect(),
            textures: vec![],
        },
        Column::from_slice(&materials),
    )
    .unwrap();
    (mesh, FillScope::Vertices(selected))
}

#[test]
fn explicit_target_partial_selection_and_long_loops() {
    let (mesh, _) = panels(128, 4);
    let before = inventory(&mesh);
    let id = before
        .boundaries
        .iter()
        .find(|b| b.edges == 4)
        .unwrap()
        .id
        .clone();
    assert!(
        fill_holes(&mesh, FillScope::Vertices([0, 1].into()))
            .unwrap()
            .0
            .is_none()
    );
    let out = fill_holes(&mesh, FillScope::Id(id.clone()))
        .unwrap()
        .0
        .unwrap();
    assert!(fill_holes(&out, FillScope::Id(id)).is_err());
    let (next, report) = fill_holes(&out, all(&out)).unwrap();
    assert_eq!(report.added_faces, 4);
    assert_eq!(
        report
            .boundaries
            .iter()
            .filter(|b| b.status == FillStatus::Unrepaired("too_long"))
            .count(),
        3
    );
    assert_eq!(inventory(&next.unwrap()).boundaries.len(), 3);
}

#[test]
#[cfg(unix)]
fn m01_three_materials_three_design_rims_and_independent_glb_obj_reopen() {
    use energon_domain::{
        Metadata, Object, Scene, SceneStore,
        obj::{ObjBundle, read_obj_bundle},
        output::{At, Format, Readback, publish},
    };
    let (mesh, scope) = panels(250, 200);
    let start = std::time::Instant::now();
    let (out, report) = fill_holes(&mesh, scope).unwrap();
    println!("M01 299994 input, fill {:?} {report:?}", start.elapsed());
    let out = out.unwrap();
    assert_eq!(report.added_faces, 6);
    assert_eq!(report.boundaries.len(), 6);
    let keep: Vec<_> = report
        .boundaries
        .iter()
        .filter(|b| b.status == FillStatus::Preserved)
        .cloned()
        .collect();
    assert_eq!(keep.len(), 3);
    assert!(keep.iter().all(|b| b.edges == 900));
    for f in mesh.faces().iter().unwrap() {
        assert_eq!(mesh.triangle(f).unwrap(), out.triangle(f).unwrap());
        assert_eq!(
            mesh.face_material(f).unwrap(),
            out.face_material(f).unwrap()
        );
    }
    let check = |fresh: &Mesh| {
        assert_eq!(fresh.faces().count().unwrap(), 300_000);
        assert_eq!(inventory(fresh).boundaries, keep);
        for f in 299994..300000 {
            assert_eq!(fresh.face_material(f).unwrap(), Some((f - 299994) / 2));
            for c in 3 * f..3 * f + 3 {
                let p = fresh.position(fresh.corner_vertex(c).unwrap()).unwrap();
                assert_eq!(fresh.corner_uv(0, c).unwrap(), [p[0] / 1024., p[1] / 1024.]);
                assert_eq!(fresh.corner_normal(c).unwrap(), Some([0., 0., 1.]));
            }
        }
    };
    check(&out);
    check(&read_mesh_glb_bytes(&write_mesh_glb_bytes(&out).unwrap()).unwrap());
    let dir = std::env::temp_dir().join(format!("m01-fill-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let bundle = ObjBundle::from_materials(&out, &dir).unwrap();
    let mut scene = Scene::default();
    let object = scene.insert(Object::Mesh(out)).unwrap();
    let store = SceneStore::new(scene, 0, usize::MAX, |id| Metadata {
        name: id.into(),
        rev: 1,
    })
    .unwrap();
    let receipt = publish(
        &store,
        At { object, rev: 1 },
        Format::ObjBundle(&bundle),
        &dir,
        std::path::Path::new("bundle"),
    );
    assert_eq!(receipt.readback, Readback::Passed, "{receipt:?}");
    check(
        &read_obj_bundle(&dir.join("bundle/model.obj"), &SourceTransform::identity())
            .unwrap()
            .0,
    );
    std::fs::remove_dir_all(dir).unwrap();
    println!("M01 GLB and OBJ independently reopened, 300000 faces, 3 x 900 original edges");
}

#[test]
fn exact_subnormal_uv_and_threshold_area() {
    let (mesh, scope) = annulus(0);
    let mut cols = mesh.columns().clone();
    let tiny = f32::from_bits(1);
    for col in &mut cols.uv_sets[0] {
        for i in 0..24 {
            col.set(i, col.get(i).unwrap() * tiny).unwrap();
        }
    }
    let mesh = Mesh::new(cols).unwrap();
    assert_eq!(fill_holes(&mesh, scope).unwrap().1.added_faces, 2);
    // For a base of unit length and D² just above two the cutoff is
    // just above height 4e-12. Adjacent binary32 heights straddle it.
    let low = 4e-12f32;
    let high = f32::from_bits(low.to_bits() + 1);
    for (height, expected) in [(low, 0), (high, 1)] {
        let points = [[0., 0., 0.], [1., 0., 0.], [0., height, 0.], [0., 0., 1.]];
        let m = Mesh::new(columns(&points, &[[0, 1, 3], [1, 2, 3], [2, 0, 3]])).unwrap();
        let (out, r) = fill_holes(&m, all(&m)).unwrap();
        assert_eq!(r.added_faces, expected, "{r:?}");
        if let Some(out) = out {
            assert!(!diagnose(&out).unwrap().degenerate_faces.contains(&3));
        } else {
            assert_eq!(r.boundaries[0].status, FillStatus::Unrepaired("degenerate"));
        }
    }
}

#[test]
fn rejected_rim_is_stable_under_permutations() {
    let mut reference = None;
    for variant in 0..96 {
        let (mesh, scope) = annulus(variant);
        let mut cols = mesh.columns().clone();
        let c = mesh
            .columns()
            .corner_vertices
            .values()
            .position(|id| {
                let p = mesh.position(id.unwrap()).unwrap();
                p == [1., 1., 0.]
            })
            .unwrap();
        cols.uv_sets[1][0].set(c, 123.).unwrap();
        let m = Mesh::new(cols).unwrap();
        let (out, report) = fill_holes(&m, scope).unwrap();
        assert!(out.is_none());
        assert!(
            report
                .boundaries
                .iter()
                .any(|b| b.status == FillStatus::Unrepaired("uv_seam"))
        );
        assert_eq!(reference.get_or_insert_with(|| report.clone()), &report);
    }
}

#[test]
fn non_simple_cycle_and_uv_fold_are_not_capped() {
    let (mut mesh, scope) = annulus(0);
    mesh.set_position(0, mesh.position(2).unwrap()).unwrap();
    blocked(&mesh, scope, "non_simple");
    let (mesh, scope) = annulus(0);
    let mut cols = mesh.columns().clone();
    // Keep one value per vertex while moving the UV of one inner corner
    // across a boundary edge in set one. Set zero is still valid.
    for c in 0..24 {
        if mesh.corner_vertex(c).unwrap() == 0 {
            cols.uv_sets[1][1].set(c as usize, -1.).unwrap();
        }
    }
    blocked(
        &Mesh::new(cols).unwrap(),
        scope,
        "uv_orientation_or_overlap",
    );
}
