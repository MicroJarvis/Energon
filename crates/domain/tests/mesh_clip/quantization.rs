use super::*;

fn check_rectangle(mesh: &Mesh, lo: [f64; 3], hi: [f64; 3]) {
    let h = diagnose(mesh).unwrap();
    assert_eq!(
        (h.faces, h.boundary_edges, h.boundary_loops),
        (2, 4, Measured(1))
    );
    assert_eq!((h.non_manifold_edges, h.inconsistent_winding_edges), (0, 0));
    assert!(h.non_manifold_vertices.is_empty() && h.degenerate_faces.is_empty());
    assert!(h.duplicate_faces.is_empty());
    let mut positions = Vec::new();
    let a = mesh.triangle(0).unwrap();
    let b = mesh.triangle(1).unwrap();
    let mut shared = Vec::new();
    for id in mesh.vertices().iter() {
        let p = mesh.position(id).unwrap();
        for i in 0..3 {
            assert!((lo[i]..=hi[i]).contains(&f64::from(p[i])));
        }
        assert!(!positions.contains(&p));
        positions.push(p);
        assert!(a.contains(&id) || b.contains(&id));
        if a.contains(&id) && b.contains(&id) {
            shared.push(p);
        }
    }
    assert_eq!(positions.len(), 4);
    assert_eq!(shared.len(), 2);
    assert!(shared.contains(&lo.map(|x| x as f32)) && shared.contains(&hi.map(|x| x as f32)));
    assert!(clip_box(mesh, lo, hi).unwrap().0.is_none());
}

#[test]
fn coincident_box_and_diagonal_across_corner_orders_axes_and_formats() {
    let tx = SourceTransform::identity();
    for (width, x, y) in [
        (6., 0.3, 0.1),
        (2., 0.1, 0.1000000001),
        (2., 0.1000000001, 0.1),
    ] {
        for axes in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let permute = |p: [f64; 3]| axes.map(|i| p[i]);
            let lo = permute([x, y, 0.]);
            let hi = permute([width, 2., 0.]);
            let points = [[0.; 3], [width, 0., 0.], [width, 2., 0.], [0., 2., 0.]]
                .map(|p| permute(p).map(|x| x as f32));
            for order in 0..18 {
                let mut faces = [[0, 1, 2], [0, 2, 3]];
                if order >= 9 {
                    faces.iter_mut().for_each(|f| f.reverse());
                }
                faces[0].rotate_left(order % 3);
                faces[1].rotate_left(order / 3 % 3);
                let m = Mesh::new(columns(&points, &faces)).unwrap();
                let (out, r) = clip_box(&m, lo, hi).unwrap();
                let out = out.unwrap();
                assert_eq!(r.face_sources, [0, 1]);
                assert!(r.removed_faces.is_empty());
                assert_eq!(r.removed_vertices, [0, 1, 3]);
                assert_eq!((r.vertices, r.clipped_faces), (4, 2));
                assert_eq!(out.vertices().iter().collect::<Vec<_>>(), [2, 4, 5, 6]);
                assert_eq!(r.new_vertices.len(), 3);
                let mut supports = Vec::new();
                for (index, v) in r.new_vertices.iter().enumerate() {
                    assert_eq!(v.id, 4 + index as u32);
                    assert!(faces.contains(&v.source_vertices));
                    assert!((v.weights.iter().sum::<f64>() - 1.).abs() < 1e-14);
                    let mut edge: Vec<_> = v
                        .source_vertices
                        .into_iter()
                        .zip(v.weights)
                        .filter_map(|(id, w)| (w > 0.).then_some(id))
                        .collect();
                    edge.sort_unstable();
                    let p = out.position(v.id).unwrap();
                    assert_eq!(p == lo.map(|x| x as f32), edge == [0, 2]);
                    for (axis, value) in p.into_iter().enumerate() {
                        let exact = v
                            .source_vertices
                            .into_iter()
                            .zip(v.weights)
                            .map(|(id, w)| f64::from(points[id as usize][axis]) * w)
                            .sum::<f64>();
                        assert_eq!(value, exact as f32);
                    }
                    supports.push(edge);
                }
                supports.sort();
                assert_eq!(supports, [[0, 2], [1, 2], [2, 3]]);
                check_rectangle(&out, lo, hi);
                let obj = read_mesh_obj_bytes(&write_mesh_obj_bytes(&out).unwrap(), &tx).unwrap();
                let ply = read_mesh_ply_bytes(&write_mesh_ply_bytes(&out).unwrap(), &tx).unwrap();
                check_rectangle(&obj, lo, hi);
                check_rectangle(&ply, lo, hi);
            }
        }
    }
}

#[test]
fn coincident_surfaces_keep_separate_diagonals_and_obj_seams() {
    let sheet = "v 0 0 0\nv 6 0 0\nv 6 2 0\nv 0 2 0\n";
    let input = format!(
        "{sheet}{sheet}vt 0 0\nvt 1 1\nvn 0 0 1\nvn 0 0 -1\n\
        f 1/1/1 2/1/1 3/1/1\nf 1/2/2 3/2/2 4/2/2\n\
        f 5/1/1 6/1/1 7/1/1\nf 5/2/2 7/2/2 8/2/2\n"
    );
    let tx = SourceTransform::identity();
    let mesh = read_mesh_obj_bytes(input.as_bytes(), &tx).unwrap();
    let (out, r) = clip_box(&mesh, [0.3, 0.1, 0.], [6., 2., 0.]).unwrap();
    assert_eq!(r.face_sources, [0, 1, 2, 3]);
    assert_eq!(r.vertices, 8);
    let out = out.unwrap();
    let decoded = read_mesh_obj_bytes(&write_mesh_obj_bytes(&out).unwrap(), &tx).unwrap();
    for m in [&out, &decoded] {
        let h = diagnose(m).unwrap();
        assert_eq!(h.boundary_loops, Measured(2));
        assert!(h.non_manifold_vertices.is_empty());
        let mut ids = Vec::new();
        for f in m.faces().iter() {
            let (k, id) = m
                .triangle(f)
                .unwrap()
                .into_iter()
                .enumerate()
                .find(|(_, v)| m.position(*v).unwrap() == [0.3, 0.1, 0.])
                .unwrap();
            ids.push(id);
            let row = 3 * f + k as u32;
            assert_eq!(m.corner_uv(0, row).unwrap(), [(f % 2) as f32; 2]);
            assert_eq!(
                m.corner_normal(row).unwrap().unwrap()[2],
                if f % 2 == 0 { 1. } else { -1. }
            );
        }
        assert_eq!(ids[0], ids[1]);
        assert_eq!(ids[2], ids[3]);
        assert_ne!(ids[0], ids[2]);
    }
}

#[test]
fn ply_rgb_rounds_exact_half_and_both_sub_ulp_neighbors() {
    let mut c = columns(&TRI, &[[0, 1, 2]]);
    c.vertex_rgb = Some(Column::from_slice(&[0xff0100, 0x00ff01, 0x00ff01]));
    c.vertex_normals = Some(std::array::from_fn(|i| {
        Column::from_slice(&[0, 1, 2].map(|j| if i == j { 1. } else { 0. }))
    }));
    let tx = SourceTransform::identity();
    let input = write_mesh_ply_bytes(&Mesh::new(c).unwrap()).unwrap();
    let mesh = read_mesh_ply_bytes(&input, &tx).unwrap();
    let tiny = 2f64.powi(-60);
    for (x, rgb) in [
        (-tiny, [0, 128, 128]),
        (0., [1, 128, 128]),
        (tiny, [1, 128, 127]),
    ] {
        let (out, r) = clip_box(&mesh, [x, 0., 0.], [1., 2., 0.]).unwrap();
        let out = out.unwrap();
        assert_eq!(r.new_vertices.len(), 2);
        let decoded = read_mesh_ply_bytes(&write_mesh_ply_bytes(&out).unwrap(), &tx).unwrap();
        for m in [&out, &decoded] {
            let mut count = 0;
            for v in m.vertices().iter() {
                let [px, y, _] = m.position(v).unwrap();
                if px == x as f32 {
                    let q = std::f32::consts::FRAC_1_SQRT_2;
                    assert_eq!(
                        m.vertex_normal(v).unwrap(),
                        Some(if y == 0. { [q, q, 0.] } else { [q, 0., q] })
                    );
                    assert_eq!(m.vertex_rgb(v).unwrap(), Some(rgb));
                    count += 1;
                }
            }
            assert_eq!(count, 2);
        }
    }
}
