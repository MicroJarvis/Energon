use energon_core::{Column, PAGE_BYTES};
use energon_domain::{
    Axis, Fault, Field, Mesh, MeshColumns, Metadata, Object, Options, Scene, SceneStore,
    SourceTransform, Step,
    mesh_clip::clip_box,
    mesh_diagnostics::{Metric::Measured, diagnose},
    read_mesh_obj_bytes, read_mesh_ply_bytes, write_mesh_obj_bytes, write_mesh_ply_bytes,
};

fn columns(p: &[[f32; 3]], f: &[[u32; 3]]) -> MeshColumns {
    MeshColumns {
        positions: std::array::from_fn(|i| {
            Column::from_slice(&p.iter().map(|v| v[i]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(f.as_flattened()),
        ..Default::default()
    }
}

const LOW: [f64; 3] = [0., -2., -2.];
const HIGH: [f64; 3] = [2.; 3];
const TRI: [[f32; 3]; 3] = [[-1., 0., 0.], [1., 0., 0.], [1., 2., 0.]];

#[test]
fn every_attribute_uses_its_own_domain() {
    let mut c = columns(&TRI, &[[0, 1, 2]]);
    c.face_materials = Some(Column::from_slice(&[10]));
    c.face_groups = Some(Column::from_slice(&[99]));
    c.vertex_rgb = Some(Column::from_slice(&[0xff0000, 0x00ff00, 0x0000ff]));
    c.vertex_normals = Some([
        Column::from_slice(&[1., 0., 0.]),
        Column::from_slice(&[0., 1., 1.]),
        Column::filled(3, 0.),
    ]);
    c.corner_normals = Some([
        Column::filled(3, 0.),
        Column::from_slice(&[1., 0., 0.]),
        Column::from_slice(&[0., 1., 1.]),
    ]);
    c.uv_sets = vec![
        [
            Column::from_slice(&[0., 1., 1.]),
            Column::from_slice(&[0., 0., 1.]),
        ],
        [
            Column::from_slice(&[1., 3., 3.]),
            Column::from_slice(&[0., 0., 2.]),
        ],
    ];
    let mesh = Mesh::new(c).unwrap();
    let (out, r) = clip_box(&mesh, LOW, HIGH).unwrap();
    let out = out.unwrap();
    assert_eq!(r, clip_box(&mesh, LOW, HIGH).unwrap().1);
    assert_eq!(r.face_sources, [0, 0]);
    assert_eq!(r.removed_vertices, [0]);
    assert_eq!(
        (r.new_vertices.len(), r.vertices, r.clipped_faces),
        (2, 4, 1)
    );
    assert_eq!(diagnose(&out).unwrap().area_m2, 1.5);
    let q = std::f32::consts::FRAC_1_SQRT_2;
    for f in out.faces().iter().unwrap() {
        assert_eq!(
            out.columns().face_groups.as_ref().unwrap().get(f as usize),
            Ok(99)
        );
        assert_eq!(
            out.columns()
                .face_materials
                .as_ref()
                .unwrap()
                .get(f as usize),
            Ok(10)
        );
        for (k, id) in out.triangle(f).unwrap().into_iter().enumerate() {
            let i = f * 3 + k as u32;
            let [x, y, _] = out.position(id).unwrap();
            assert_eq!(out.corner_uv(0, i), Ok([(x + 1.) / 2., y / 2.]));
            assert_eq!(out.corner_uv(1, i), Ok([x + 2., y]));
            if x == 0. {
                assert_eq!(
                    out.vertex_rgb(id).unwrap(),
                    Some(if y == 0. {
                        [0, 128, 128]
                    } else {
                        [128, 0, 128]
                    })
                );
                assert_eq!(out.vertex_normal(id).unwrap(), Some([q, q, 0.]));
                assert_eq!(out.corner_normal(i).unwrap(), Some([0., q, q]));
            }
        }
    }
    assert!(clip_box(&out, LOW, HIGH).unwrap().0.is_none());
}

#[test]
fn obj_edge_is_shared_across_seams_and_survives_export() {
    let fixture = "v -1 0 0\nv 1 0 0\nv 1 2 0\nv -1 2 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nvt 0 0\nvt 1 1\nvn 0 0 1\nvn 0 0 -1\ng a\nf 1/1/1 2/2/1 3/3/1\ng b\nf 1/5/2 3/6/2 4/4/2\n";
    for seam in [false, true] {
        let input = if seam {
            fixture.to_string()
        } else {
            fixture.replace("1/5/2 3/6/2 4/4/2", "1/1/1 3/3/1 4/4/1")
        };
        let tx = SourceTransform::identity();
        let mesh = read_mesh_obj_bytes(input.as_bytes(), &tx).unwrap();
        let (out, r) = clip_box(&mesh, LOW, HIGH).unwrap();
        let out = out.unwrap();
        assert_eq!(r.face_sources, [0, 0, 1]);
        assert_eq!(r.new_vertices.len(), 3);
        let bytes = write_mesh_obj_bytes(&out).unwrap();
        let decoded = read_mesh_obj_bytes(&bytes, &tx).unwrap();
        for m in [&out, &decoded] {
            let health = diagnose(m).unwrap();
            assert_eq!(health.boundary_loops, Measured(1));
            assert_eq!(health.area_m2, 2.);
            let mut hits = std::collections::HashMap::new();
            for f in m.faces().iter().unwrap() {
                for (k, id) in m.triangle(f).unwrap().into_iter().enumerate() {
                    if m.position(id).unwrap() != [0., 1., 0.] {
                        continue;
                    }
                    let row = f * 3 + k as u32;
                    let group = m.obj_names(f).unwrap().unwrap().groups.as_ref();
                    assert_eq!(m.corner_uv(0, row), Ok([0.5; 2]));
                    assert_eq!(
                        m.corner_normal(row).unwrap().unwrap()[2],
                        if seam && group == "b" { -1. } else { 1. }
                    );
                    hits.insert(group, (id, m.obj_corner_indices(row).unwrap()));
                }
            }
            assert_eq!(hits["a"].0, hits["b"].0);
            let (_, (a_uv, a_n)) = hits["a"];
            let (_, (b_uv, b_n)) = hits["b"];
            assert_eq!(a_uv != b_uv, seam);
            assert_eq!(a_n != b_n, seam);
        }
    }
}

#[test]
fn huge_crossings_preserve_tiny_offsets_and_order_independent_area() {
    // With f64 linear interpolation, (cut + h)/(2h) rounds to exactly 0.5.
    let h = 2f32.powi(100);
    let pts = [[-h, -h, 0.], [h, h, 0.], [0., 2., 0.]];
    for reverse in [false, true] {
        for k in 0..3 {
            let mut ids = [0, 1, 2];
            if reverse {
                ids.swap(0, 1);
            }
            ids.rotate_left(k);
            let mut c = columns(&pts, &[ids]);
            c.uv_sets.push([
                Column::from_slice(&ids.map(|i| pts[i as usize][1])),
                Column::filled(3, 0.),
            ]);
            let m = Mesh::new(c).unwrap();
            let out = clip_box(&m, [0.25, -5., 0.], [0.75, 5., 0.])
                .unwrap()
                .0
                .unwrap();
            let report = diagnose(&out).unwrap();
            assert_eq!((report.faces, report.area_m2), (2, 1.));
            assert!(report.degenerate_faces.is_empty());
            for f in out.faces().iter().unwrap() {
                let mut points = vec![];
                for (i, v) in out.triangle(f).unwrap().into_iter().enumerate() {
                    let [x, y, _] = out.position(v).unwrap();
                    assert!(x == 0.25 || x == 0.75);
                    assert!(y == x || y == x + 2.);
                    assert_eq!(out.corner_uv(0, f * 3 + i as u32).unwrap()[0], y);
                    points.push([x, y]);
                }
                let [a, b, c] = points[..] else {
                    unreachable!()
                };
                let det = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
                assert_eq!(det < 0., reverse);
            }
        }
    }
}

#[test]
fn box_inside_face_and_coplanar_contact_make_no_caps_or_slivers() {
    let p = [
        [-8., -8., 0.],
        [8., -8., 0.],
        [0., 8., 0.],
        [0., 1., 0.],
        [0., 0., 0.],
        [-1., 0., 0.],
    ];
    let m = Mesh::new(columns(&p, &[[0, 1, 2], [3, 4, 5], [4, 5, 5], [0, 4, 1]])).unwrap();
    let (out, r) = clip_box(&m, [0.; 3], [1., 1., 0.]).unwrap();
    let h = diagnose(&out.unwrap()).unwrap();
    assert_eq!(r.removed_faces, [1, 2, 3]);
    assert_eq!(r.face_sources, [0, 0]);
    assert_eq!((h.area_m2, h.boundary_loops), (1., Measured(1)));
    assert_eq!(h.boundary_edges, 4);
    assert!(h.degenerate_faces.is_empty());
    let flat = Mesh::new(columns(&TRI, &[[0, 0, 0], [0, 1, 2]])).unwrap();
    assert!(clip_box(&flat, [-1.; 3], HIGH).unwrap().0.is_none());
    for (lo, hi, fault) in [
        ([1.; 3], [0.; 3], Fault::InvalidPlan),
        ([f64::NAN; 3], HIGH, Fault::InvalidPlan),
        ([3.; 3], [4.; 3], Fault::EmptySelection),
    ] {
        assert!(matches!(clip_box(&flat,lo,hi),Err(e) if e==fault));
    }
}

#[test]
fn off_grid_box_and_shifted_ply_round_trip_without_reclipping() {
    let mut c = columns(&TRI, &[[0, 1, 2]]);
    c.vertex_rgb = Some(Column::from_slice(&[0x000000, 0x0000ff, 0xffffff]));
    c.vertex_normals = Some([
        Column::filled(3, 0.),
        Column::filled(3, 0.),
        Column::filled(3, 1.),
    ]);
    let bytes = write_mesh_ply_bytes(&Mesh::new(c).unwrap()).unwrap();
    let tx = SourceTransform::identity()
        .with_origin_shift([-1., 0., 0.])
        .unwrap();
    let m = read_mesh_ply_bytes(&bytes, &tx).unwrap();
    let lo = [0.1, -1., -1.];
    let out = clip_box(&m, lo, HIGH).unwrap().0.unwrap();
    assert!(clip_box(&out, lo, HIGH).unwrap().0.is_none());
    let decoded = read_mesh_ply_bytes(&write_mesh_ply_bytes(&out).unwrap(), &tx).unwrap();
    for (a, b) in out
        .vertices()
        .iter()
        .unwrap()
        .zip(decoded.vertices().iter().unwrap())
    {
        assert_eq!(out.position(a), decoded.position(b));
        assert_eq!(out.vertex_rgb(a), decoded.vertex_rgb(b));
        assert_eq!(out.vertex_normal(a), decoded.vertex_normal(b));
        assert!(f64::from(out.position(a).unwrap()[0]) - 1. >= 0.1);
    }
}

#[test]
fn transaction_accounts_for_pages_and_materializes_scalar_edits_on_both_sides() {
    let mut scene = Scene::default();
    let id = scene
        .insert(Object::Mesh(
            Mesh::new(columns(&TRI, &[[0, 1, 2]])).unwrap(),
        ))
        .unwrap();
    let store = SceneStore::new(scene, 0, usize::MAX, |_| Metadata {
        name: "test".into(),
        rev: 1,
    })
    .unwrap();
    let usage = store.usage();
    let plan = [Step::On(id, 1), Step::Action, Step::Action];
    let options = Options {
        if_rev: None,
        reserve_bytes: 0,
        budget_bytes: usize::MAX,
    };
    let mut small = store
        .begin(
            Options {
                budget_bytes: PAGE_BYTES,
                ..options
            },
            &plan,
        )
        .unwrap();
    assert_eq!(
        small
            .step(|e| e.edit_mesh(|m| clip_box(m, LOW, HIGH)))
            .unwrap_err()
            .fault,
        Fault::ResourceLimit
    );
    assert_eq!(store.usage(), usage);
    let mut batch = store.begin(options, &plan).unwrap();
    let x = Field::Position(Axis::X);
    batch.step(|e| e.write(x, 0, -2.)).unwrap();
    let r = batch
        .step(|e| e.edit_mesh(|m| clip_box(m, LOW, HIGH)))
        .unwrap();
    let new = r.new_vertices[0].id;
    assert!((r.new_vertices[0].weights[0] - 1. / 3.).abs() < 1e-12);
    batch
        .step(|e| {
            assert_eq!(e.read(x, new)?, 0.);
            e.write(x, new, 0.125)
        })
        .unwrap();
    let (_, tx) = batch.commit_with_id().unwrap();
    let pin = store.snapshot();
    let Object::Mesh(result) = pin.state().objects().get(id).unwrap() else {
        unreachable!()
    };
    assert_eq!(result.position(new).unwrap()[0], 0.125);
    assert_eq!(store.usage(), (usage.0 + 6 * PAGE_BYTES, 0));
    store.undo(tx).unwrap();
    let mut truncate = store.begin(options, &[Step::On(id, 3)]).unwrap();
    truncate
        .step(|e| {
            e.rename("new");
            Ok(())
        })
        .unwrap();
    truncate.commit().unwrap();
    let column = result.columns().positions[0].clone();
    drop(pin);
    assert_eq!(store.usage(), (usage.0 + PAGE_BYTES, 0));
    drop(column);
    assert_eq!(store.usage(), usage);
}

#[test]
#[ignore = "requires all A3 M03 meshes via ENERGON_M0_CORPUS_DIR"]
fn m03_surface_and_open_cuts() {
    let dir = std::path::PathBuf::from(std::env::var_os("ENERGON_M0_CORPUS_DIR").unwrap());
    for s in 1..=5 {
        let data = std::fs::read(dir.join(format!("M03-{s}.obj"))).unwrap();
        let m = read_mesh_obj_bytes(&data, &SourceTransform::identity()).unwrap();
        let (out, r) = clip_box(&m, [-1., -2., -2.], [1., 2., 2.]).unwrap();
        let out = out.unwrap();
        assert_eq!(r.clipped_faces, 4000);
        assert!(r.removed_faces.is_empty());
        assert_eq!(r.face_sources.len(), 202000);
        let mut parents = r.face_sources.iter().copied().peekable();
        for face in 0..200000 {
            assert_eq!(parents.next(), Some(face));
            if parents.peek() == Some(&face) {
                parents.next();
            }
        }
        assert_eq!(parents.next(), None);
        let mut cuts = [0, 0];
        for v in out.vertices().iter().unwrap() {
            let [x, y, z] = out.position(v).unwrap();
            assert!(x.abs() <= 1. && y.abs() <= 2. && z.abs() <= 2.);
            if x.abs() == 1. {
                cuts[usize::from(x > 0.)] += 1;
            }
        }
        assert_eq!(cuts, [2000; 2]);
        let h = diagnose(&out).unwrap();
        assert_eq!(h.boundary_loops, Measured(2));
        assert_eq!(h.boundary_edges, 4000);
        assert!(h.degenerate_faces.is_empty() && h.non_manifold_vertices.is_empty());
        assert_eq!((h.non_manifold_edges, h.inconsistent_winding_edges), (0, 0));
        let expected = 12. + s as f64;
        assert!((h.area_m2 / expected - 1.).abs() <= 0.002);
    }
}

#[test]
fn shifted_coordinates_keep_sub_ulp_signs_at_the_world_plane() {
    // Two nearby f32 rows straddle x=0. Adding them separately to the
    // origin would erase both offsets before a world-space comparison.
    let tiny = 2f32.powi(-80);
    let pts = [[-tiny, 0., 0.], [tiny, 0., 0.], [tiny, 2., 0.]];
    let shifted = SourceTransform::identity()
        .with_origin_shift([1., 0., 0.])
        .unwrap();
    let mut mesh = read_mesh_obj_bytes(b"v 0 0 0\nv 2 0 0\nv 2 2 0\nf 1 2 3\n", &shifted).unwrap();
    for (i, p) in pts.into_iter().enumerate() {
        mesh.set_position(i as u32, p).unwrap();
    }
    let (out, report) = clip_box(&mesh, [1., 0., 0.], HIGH).unwrap();
    let out = out.unwrap();
    assert_eq!(report.removed_vertices, [0]);
    assert_eq!(report.new_vertices.len(), 2);
    assert_eq!(diagnose(&out).unwrap().area_m2, 1.5 * f64::from(tiny));
}

#[test]
fn rounded_cut_reuses_an_existing_endpoint() {
    let pts = [[-1., 0., 0.], [0., 0., 0.], [1., 1., 0.]];
    let m = Mesh::new(columns(&pts, &[[0, 1, 2]])).unwrap();
    let (out, r) = clip_box(&m, [-1e-50, -1., 0.], HIGH).unwrap();
    let out = out.unwrap();
    assert_eq!(r.new_vertices.len(), 1);
    assert!(out.triangle(0).unwrap().contains(&1));
    assert_eq!(diagnose(&out).unwrap().faces, 1);
}

#[path = "mesh_clip/quantization.rs"]
mod quantization;
