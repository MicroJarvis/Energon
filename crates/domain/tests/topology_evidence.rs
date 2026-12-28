use energon_domain::{
    Mesh, Object, Scene, SourceTransform,
    mesh_diagnostics::sampling::{
        distance,
        texels::{Texture, compare},
    },
    mesh_repair::{RepairOptions, repair_mesh},
    mesh_simplify::simplify,
    read_mesh_obj_bytes,
    selection::{Domain, Lineage, SelectionError, SelectionIndex},
};

const TEX: Texture = Texture {
    set: 0,
    width: 4096,
    height: 2048,
};
fn obj(text: &str) -> Mesh {
    read_mesh_obj_bytes(text.as_bytes(), &SourceTransform::identity()).unwrap()
}
fn islands(count: u32) -> Mesh {
    let mut text = String::from("vt -1 0\nvt 1 -1\nvt 0 1\n");
    for i in 0..count {
        let x = i * 6;
        let a = i * 3 + 1;
        text.push_str(&format!(
            "v {x} 0 0\nv {} 0 0\nv {x} 4 0\nf {a}/1 {}/2 {}/3\n",
            x + 3,
            a + 1,
            a + 2
        ));
    }
    obj(&text)
}
fn offset(m: &mut Mesh, f: u32, du: f32, dv: f32) {
    for k in 3 * f..3 * f + 3 {
        let [u, v] = m.corner_uv(0, k).unwrap();
        m.set_corner_uv(0, k, [u + du / 4096., v + dv / 2048.])
            .unwrap();
    }
}
#[test]
fn sampled_boundary_aspect_ratio_and_rare_outlier() {
    let a = islands(1);
    for (du, dv, expected) in [(1., 0., 1.), (0., 1., 1.), (0., 1.5, 1.5), (3., 4., 5.)] {
        let mut b = a.clone();
        offset(&mut b, 0, du, dv);
        let result = compare(&a, &b, TEX).unwrap();
        assert_eq!(result, compare(&a, &b, TEX).unwrap());
        println!(
            "control UV {du} {dv} expected={expected} actual={:?}",
            result.symmetric
        );
        for c in [result.a_to_b, result.b_to_a, result.symmetric] {
            let s = c.statistics.as_ref().unwrap();
            for x in [s.maximum.texels, s.p95, s.rms] {
                assert!((x - expected).abs() < 1e-10);
            }
            assert_eq!(c.p95_within(1.), expected <= 1.);
        }
    }
    for n in [19, 20] {
        let a = islands(n);
        let mut b = a.clone();
        offset(&mut b, n - 1, 8., 0.);
        let c = compare(&a, &b, TEX).unwrap().symmetric;
        println!("outlier 1/{n} {c:?}");
        assert_eq!(c.samples, 2 * n as usize);
        assert_eq!(c.p95_within(1.), n == 20);
        let s = c.statistics.unwrap();
        assert!((s.maximum.texels - 8.).abs() < 1e-10);
        assert!((s.rms - 8. / (n as f64).sqrt()).abs() < 1e-10);
    }
}
#[test]
fn no_chart_guess_from_identical_ranges_or_row_numbers() {
    let a = islands(2);
    let mut swapped = a.clone();
    let mut overlap = a.clone();
    for i in 0..6 {
        swapped
            .set_position(i, a.position((i + 3) % 6).unwrap())
            .unwrap();
        overlap.set_position(i, a.position(i % 3).unwrap()).unwrap();
    }
    for (kind, b) in [
        ("unrelated", islands(2)),
        ("swapped", swapped),
        ("overlap", overlap),
    ] {
        let c = compare(&a, &b, TEX).unwrap().symmetric;
        println!("control {kind} {c:?}");
        assert!(!c.p95_within(1.));
        assert_eq!(c.samples + c.missing + c.ambiguous, 4);
        if kind == "overlap" {
            assert!(c.ambiguous > 0);
        } else {
            assert_eq!(c.missing, 4);
            assert!(c.statistics.is_none());
        }
    }
    let mut bad = a.clone();
    bad.set_corner_uv(0, 0, [f32::NAN, 0.]).unwrap();
    let c = compare(&a, &bad, TEX).unwrap().symmetric;
    println!("control NaN {c:?}");
    assert_eq!(c.missing, 2);
    assert!(!c.p95_within(1.));
    assert_eq!(
        compare(&a, &a, Texture { set: 1, ..TEX })
            .unwrap()
            .symmetric
            .missing,
        4
    );
    let m = obj(
        "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nf 1/1 2/2 3/3\nf 1/1 3/3 4/4\n",
    );
    let mut split = m.clone();
    split.mark_seam(2).unwrap();
    assert_eq!(compare(&m, &split, TEX).unwrap().symmetric.ambiguous, 4);
    let mut broken = split.clone();
    offset(&mut broken, 1, 4., 0.);
    let c = compare(&split, &broken, TEX).unwrap().symmetric;
    assert!(!c.p95_within(1.));
    assert_eq!(c.statistics.unwrap().maximum.islands, [1, 1]);
}
#[test]
fn distance_translation_over_limit_and_raw_pool() {
    let a = islands(1);
    let mut b = a.clone();
    for i in 0..3 {
        let [x, y, _] = a.position(i).unwrap();
        b.set_position(i, [x, y, 0.015625]).unwrap();
    }
    let r = distance(&a, &b).unwrap();
    println!("distance D=5 limit=0.0075 expected=0.015625 pct=0.3125 {r:?}");
    for c in [r.a_to_b, r.b_to_a, r.symmetric] {
        let s = c.statistics.unwrap();
        assert_eq!([s.rms_m, s.p95_m, s.maximum.distance_m], [0.015625; 3]);
        assert!(s.p95_m > 0.0015 * 5.);
    }
    // 19 zero observations each way plus one uncovered remote source
    // whose nearest point is on the retained triangle's rim.
    let a = islands(20);
    let mut b = a.clone();
    b.delete_face(19).unwrap();
    let r = distance(&a, &b).unwrap();
    let s = r.symmetric.statistics.unwrap();
    assert_eq!(r.symmetric.samples, 39);
    assert_eq!(s.p95_m, 0.);
    assert!((s.rms_m - s.maximum.distance_m / 39_f64.sqrt()).abs() < 1e-12);
}
#[test]
fn component_split_invalidates_whole_order_but_other_components_survive() {
    let m = obj(
        "v 0 0 0\nv 1 0 0\nv 0 1 0\nv -1 0 0\nv 0 -1 0\nv 2 0 0\nv 3 0 0\nv 2 1 0\nv 4 0 0\nv 5 0 0\nv 4 1 0\nf 1 2 3\nf 1 4 5\nf 6 7 8\nf 9 10 11\n",
    );
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(m.clone())).unwrap();
    let idx = SelectionIndex::new(&scene, id, Domain::Component).unwrap();
    let good = idx.explicit([8, 5]).unwrap();
    let bad = idx.explicit([8, 0]).unwrap();
    let (out, r) = repair_mesh(&m, RepairOptions::default()).unwrap();
    assert_eq!(r.split_vertices, [0]);
    let out = out.unwrap();
    let mut log = Lineage::default();
    log.record(&out);
    idx.with_mesh_draft(&out, |new| {
        assert!(new.rebind(&good)?.selection.members().iter().eq([8, 5]));
        assert!(matches!(
            new.rebind(&bad),
            Err(SelectionError::AmbiguousMapping)
        ));
        let missing = Lineage::default();
        assert!(matches!(
            new.rebind_through(&good, &missing, &missing),
            Err(SelectionError::AmbiguousMapping)
        ));
        assert!(
            new.rebind_through(&good, &missing, &log)?
                .selection
                .members()
                .iter()
                .eq([8, 5])
        );
        Ok(())
    })
    .unwrap();
}
#[test]
fn textured_curved_qem_keeps_affine_chart() {
    let mut text = String::new();
    for i in 0..400 {
        let (x, y) = (i % 20, i / 20);
        text.push_str(&format!(
            "v {x} {y} {}\nvt {} {}\n",
            (x * x + y * y) as f32 / 2048.,
            x as f32 / 20.,
            y as f32 / 20.
        ));
    }
    for a in (1..=379).filter(|i| i % 20 != 0) {
        for [i, j, k] in [[a, a + 1, a + 21], [a, a + 21, a + 20]] {
            text.push_str(&format!("f {i}/{i} {j}/{j} {k}/{k}\n"));
        }
    }
    let a = obj(&text);
    let b = simplify(&a, 300, None).unwrap().0.unwrap();
    let c = compare(&a, &b, TEX).unwrap();
    assert!(c.symmetric.p95_within(1.), "{c:?}");
    assert_eq!(c.symmetric.samples, 1022);
}
#[test]
fn whole_component_weld_cannot_keep_the_surviving_id() {
    let m = obj("v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\nf 4 5 6\n");
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(m.clone())).unwrap();
    let (out, r) = repair_mesh(&m, RepairOptions::default()).unwrap();
    assert_eq!(r.welds.len(), 3);
    let out = out.unwrap();
    for (domain, row) in [
        (Domain::Component, 0),
        (Domain::Component, 3),
        (Domain::Vertex, 0),
        (Domain::Face, 0),
    ] {
        let index = SelectionIndex::new(&scene, id, domain).unwrap();
        let old = index.explicit([row]).unwrap();
        assert!(matches!(
            index.with_mesh_draft(&out, |new| new.rebind(&old)),
            Err(SelectionError::AmbiguousMapping)
        ));
    }
}

#[test]
fn material_change_and_equal_obj_seam_values_remain_distinct() {
    use energon_domain::{Material, MaterialLibrary};
    let mut a = islands(2);
    a.bind_materials(
        MaterialLibrary {
            textures: vec![],
            materials: vec![Material::default(); 2],
        },
        energon_core::Column::from_slice(&[0, 1]),
    )
    .unwrap();
    let mut b = a.clone();
    b.set_face_material(0, Some(1)).unwrap();
    let c = compare(&a, &b, TEX).unwrap().symmetric;
    assert_eq!(c.missing, 2);
    assert!(!c.p95_within(1.));
    println!("material change {c:?}");
    let a = obj(
        "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nvt 0 0\nvt 1 1\nf 1/1 2/2 3/3\nf 1/5 3/6 4/4\n",
    );
    let mut b = a.clone();
    offset(&mut b, 1, 2., 0.);
    let c = compare(&a, &b, TEX).unwrap().symmetric;
    assert_eq!((c.samples, c.missing, c.ambiguous), (4, 0, 0));
    assert_eq!(c.statistics.unwrap().maximum.islands, [1, 1]);
}
