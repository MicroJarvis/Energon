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
type Test<T = ()> = Result<T, String>;

fn error(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}

fn obj(text: &str) -> Test<Mesh> {
    read_mesh_obj_bytes(text.as_bytes(), &SourceTransform::identity()).map_err(error)
}
fn islands(count: u32) -> Test<Mesh> {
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
fn offset(m: &mut Mesh, f: u32, du: f32, dv: f32) -> Test {
    for k in 3 * f..3 * f + 3 {
        let [u, v] = m.corner_uv(0, k).map_err(error)?;
        m.set_corner_uv(0, k, [u + du / 4096., v + dv / 2048.])
            .map_err(error)?;
    }
    Ok(())
}
#[test]
fn sampled_boundary_aspect_ratio_and_rare_outlier() -> Test {
    let a = islands(1)?;
    for (du, dv, expected) in [(1., 0., 1.), (0., 1., 1.), (0., 1.5, 1.5), (3., 4., 5.)] {
        let mut b = a.clone();
        offset(&mut b, 0, du, dv)?;
        let result = compare(&a, &b, TEX).map_err(error)?;
        assert_eq!(result, compare(&a, &b, TEX).map_err(error)?);
        println!(
            "control UV {du} {dv} expected={expected} actual={:?}",
            result.symmetric
        );
        for c in [result.a_to_b, result.b_to_a, result.symmetric] {
            let s = c.statistics.as_ref().ok_or("no samples")?;
            for x in [s.maximum.texels, s.p95, s.rms] {
                assert!((x - expected).abs() < 1e-10);
            }
            assert_eq!(c.p95_within(1.), expected <= 1.);
        }
    }
    for n in [19, 20] {
        let a = islands(n)?;
        let mut b = a.clone();
        offset(&mut b, n - 1, 8., 0.)?;
        let c = compare(&a, &b, TEX).map_err(error)?.symmetric;
        println!("outlier 1/{n} {c:?}");
        assert_eq!(c.samples, 2 * n as usize);
        assert_eq!(c.p95_within(1.), n == 20);
        let s = c.statistics.ok_or("no samples")?;
        assert!((s.maximum.texels - 8.).abs() < 1e-10);
        assert!((s.rms - 8. / (n as f64).sqrt()).abs() < 1e-10);
    }
    Ok(())
}
#[test]
fn no_chart_guess_from_identical_ranges_or_row_numbers() -> Test {
    let a = islands(2)?;
    let mut swapped = a.clone();
    let mut overlap = a.clone();
    for i in 0..6 {
        swapped
            .set_position(i, a.position((i + 3) % 6).map_err(error)?)
            .map_err(error)?;
        overlap
            .set_position(i, a.position(i % 3).map_err(error)?)
            .map_err(error)?;
    }
    for (kind, b) in [
        ("unrelated", islands(2)?),
        ("swapped", swapped),
        ("overlap", overlap),
    ] {
        let c = compare(&a, &b, TEX).map_err(error)?.symmetric;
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
    bad.set_corner_uv(0, 0, [f32::NAN, 0.]).map_err(error)?;
    let c = compare(&a, &bad, TEX).map_err(error)?.symmetric;
    println!("control NaN {c:?}");
    assert_eq!(c.missing, 2);
    assert!(!c.p95_within(1.));
    assert_eq!(
        compare(&a, &a, Texture { set: 1, ..TEX })
            .map_err(error)?
            .symmetric
            .missing,
        4
    );
    let m = obj(
        "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nf 1/1 2/2 3/3\nf 1/1 3/3 4/4\n",
    )?;
    let mut split = m.clone();
    split.mark_seam(2).map_err(error)?;
    assert_eq!(
        compare(&m, &split, TEX).map_err(error)?.symmetric.ambiguous,
        4
    );
    let mut broken = split.clone();
    offset(&mut broken, 1, 4., 0.)?;
    let c = compare(&split, &broken, TEX).map_err(error)?.symmetric;
    assert!(!c.p95_within(1.));
    assert_eq!(c.statistics.ok_or("no samples")?.maximum.islands, [1, 1]);
    Ok(())
}
#[test]
fn distance_translation_over_limit_and_raw_pool() -> Test {
    let a = islands(1)?;
    let mut b = a.clone();
    for i in 0..3 {
        let [x, y, _] = a.position(i).map_err(error)?;
        b.set_position(i, [x, y, 0.015625]).map_err(error)?;
    }
    let r = distance(&a, &b).map_err(error)?;
    println!("distance D=5 limit=0.0075 expected=0.015625 pct=0.3125 {r:?}");
    for c in [r.a_to_b, r.b_to_a, r.symmetric] {
        let s = c.statistics.ok_or("no samples")?;
        assert_eq!([s.rms_m, s.p95_m, s.maximum.distance_m], [0.015625; 3]);
        assert!(s.p95_m > 0.0015 * 5.);
    }
    // 19 zero observations each way plus one uncovered remote source
    // whose nearest point is on the retained triangle's rim.
    let a = islands(20)?;
    let mut b = a.clone();
    b.delete_face(19).map_err(error)?;
    let r = distance(&a, &b).map_err(error)?;
    let s = r.symmetric.statistics.ok_or("no samples")?;
    assert_eq!(r.symmetric.samples, 39);
    assert_eq!(s.p95_m, 0.);
    assert!((s.rms_m - s.maximum.distance_m / 39_f64.sqrt()).abs() < 1e-12);
    Ok(())
}
#[test]
fn component_split_invalidates_whole_order_but_other_components_survive() -> Test {
    let m = obj(
        "v 0 0 0\nv 1 0 0\nv 0 1 0\nv -1 0 0\nv 0 -1 0\nv 2 0 0\nv 3 0 0\nv 2 1 0\nv 4 0 0\nv 5 0 0\nv 4 1 0\nf 1 2 3\nf 1 4 5\nf 6 7 8\nf 9 10 11\n",
    )?;
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(m.clone())).map_err(error)?;
    let idx = SelectionIndex::new(&scene, id, Domain::Component).map_err(error)?;
    let good = idx.explicit([8, 5]).map_err(error)?;
    let bad = idx.explicit([8, 0]).map_err(error)?;
    let (out, r) = repair_mesh(&m, RepairOptions::default()).map_err(error)?;
    assert_eq!(r.split_vertices, [0]);
    let out = out.ok_or("expected repair")?;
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
    .map_err(error)?;
    Ok(())
}
#[test]
fn textured_curved_qem_keeps_affine_chart() -> Test {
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
    let a = obj(&text)?;
    let b = simplify(&a, 300, None)
        .map_err(error)?
        .0
        .ok_or("expected simplification")?;
    let c = compare(&a, &b, TEX).map_err(error)?;
    assert!(c.symmetric.p95_within(1.), "{c:?}");
    assert_eq!(c.symmetric.samples, 1022);
    Ok(())
}
#[test]
fn whole_component_weld_cannot_keep_the_surviving_id() -> Test {
    let m = obj("v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\nf 4 5 6\n")?;
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(m.clone())).map_err(error)?;
    let (out, r) = repair_mesh(&m, RepairOptions::default()).map_err(error)?;
    assert_eq!(r.welds.len(), 3);
    let out = out.ok_or("expected repair")?;
    for (domain, row) in [
        (Domain::Component, 0),
        (Domain::Component, 3),
        (Domain::Vertex, 0),
        (Domain::Face, 0),
    ] {
        let index = SelectionIndex::new(&scene, id, domain).map_err(error)?;
        let old = index.explicit([row]).map_err(error)?;
        assert!(matches!(
            index.with_mesh_draft(&out, |new| new.rebind(&old)),
            Err(SelectionError::AmbiguousMapping)
        ));
    }
    Ok(())
}

#[test]
fn material_change_and_equal_obj_seam_values_remain_distinct() -> Test {
    use energon_domain::{Material, MaterialLibrary};
    let mut a = islands(2)?;
    a.bind_materials(
        MaterialLibrary {
            textures: vec![],
            materials: vec![Material::default(); 2],
        },
        energon_core::Column::from_slice(&[0, 1]),
    )
    .map_err(error)?;
    let mut b = a.clone();
    b.set_face_material(0, Some(1)).map_err(error)?;
    let c = compare(&a, &b, TEX).map_err(error)?.symmetric;
    assert_eq!(c.missing, 2);
    assert!(!c.p95_within(1.));
    println!("material change {c:?}");
    let a = obj(
        "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nvt 0 0\nvt 1 1\nf 1/1 2/2 3/3\nf 1/5 3/6 4/4\n",
    )?;
    let mut b = a.clone();
    offset(&mut b, 1, 2., 0.)?;
    let c = compare(&a, &b, TEX).map_err(error)?.symmetric;
    assert_eq!((c.samples, c.missing, c.ambiguous), (4, 0, 0));
    assert_eq!(c.statistics.ok_or("no samples")?.maximum.islands, [1, 1]);
    Ok(())
}

const OVERLAP: &str = "v 0 0 0
v 7 0 7
v 0 7 7
v 1 2 3
v 2 2 4
v 1 3 4
vt 0 0
vt 1 0
vt 0 1
f 1/1 2/2 3/3
f 4/1 5/2 6/3
";

#[test]
fn inclined_overlap_is_ambiguous_across_charts_and_bvh_leaves() -> Test {
    use energon_domain::{Material, MaterialLibrary};
    // The small centroid is inside the larger triangle with exact weights
    // (10,4,7)/21. Rounding the two projections used to lose one candidate.
    for (reverse, rotate, scale, padded) in [
        (false, false, 1., false),
        (true, false, 1., false),
        (false, true, 1., false),
        (true, true, 1., false),
        (false, false, 2_f32.powi(-60), false),
        (true, false, 2_f32.powi(60), false),
        (true, true, 1., true),
    ] {
        let (vertices, _) = OVERLAP.split_once("f 1/1").ok_or("missing face")?;
        let mut text = vertices.to_owned();
        let mut pair = if rotate {
            ["f 2/2 3/3 1/1", "f 5/2 6/3 4/1"]
        } else {
            ["f 1/1 2/2 3/3", "f 4/1 5/2 6/3"]
        };
        if reverse {
            pair.reverse();
        }
        for f in pair {
            text.push_str(f);
            text.push('\n');
        }
        if !rotate && !reverse {
            assert_eq!(text, OVERLAP);
        }
        if padded {
            // x is longest. Three boxes on each side put the two test
            // faces at ranks 3 and 4 in different four-face BVH leaves.
            for (i, x) in [-30, -22, -14, 14, 22, 30].into_iter().enumerate() {
                let k = 7 + i * 3;
                text.push_str(&format!(
                    "v {x} 0 0
v {x} 1 0
v {x} 0 1
f {k}/1 {}/2 {}/3
",
                    k + 1,
                    k + 2
                ));
            }
        }
        let mut a = obj(&text)?;
        if scale != 1. {
            for v in 0..6 {
                let p = a.position(v).map_err(error)?;
                a.set_position(v, p.map(|x| x * scale)).map_err(error)?;
            }
        }
        let n = if padded { 8 } else { 2 };
        for explicit in [false, true] {
            if explicit {
                a.bind_materials(
                    MaterialLibrary {
                        textures: vec![],
                        materials: vec![Material::default()],
                    },
                    energon_core::Column::from_slice(&vec![0; n]),
                )
                .map_err(error)?;
            }
            let mut b = a.clone();
            if explicit {
                for f in 0..n {
                    offset(&mut b, f as u32, 0., 0.5)?;
                }
            }
            let r = compare(&a, &b, TEX).map_err(error)?;
            println!(
                "inclined reverse={reverse} rotate={rotate} scale={scale} padded={padded} explicit={explicit} {:?}",
                r.symmetric
            );
            for (c, k) in [(&r.a_to_b, 1), (&r.b_to_a, 1), (&r.symmetric, 2)] {
                assert_eq!(
                    (c.live, c.samples, c.missing, c.ambiguous),
                    (n * k, (n - 1) * k, 0, k)
                );
                assert!(!c.p95_within(1.));
                let s = c.statistics.as_ref().ok_or("missing outer centroid")?;
                assert_eq!(s.p95, if explicit { 0.5 } else { 0. });
                if !padded {
                    let row = u32::from(reverse);
                    assert_eq!(s.maximum.islands, [row, row]);
                    assert_eq!(
                        (
                            s.maximum.geometry.source_face,
                            s.maximum.geometry.target_face
                        ),
                        (row, row)
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn separated_charts_have_unique_witnesses() -> Test {
    let mut a = obj(OVERLAP)?;
    for i in 0..6 {
        let [x, y, _] = a.position(i % 3).map_err(error)?;
        a.set_position(i, [x, y, if i < 3 { 0. } else { 1e-6 }])
            .map_err(error)?;
    }
    for row in [0, 1] {
        let mut b = a.clone();
        offset(&mut b, row, 0., 0.5)?;
        let r = compare(&a, &b, TEX).map_err(error)?;
        println!("one micron row={row} {:?}", r.symmetric);
        for c in [r.a_to_b, r.b_to_a, r.symmetric] {
            assert!(c.p95_within(1.));
            assert_eq!(
                (c.samples, c.ambiguous, c.missing, c.tied),
                (c.live, 0, 0, 0)
            );
            let s = c.statistics.ok_or("missing unique witness")?;
            assert_eq!(s.p95, 0.5);
            assert_eq!(s.maximum.islands, [row, row]);
            assert_eq!(
                (
                    s.maximum.geometry.source_face,
                    s.maximum.geometry.target_face
                ),
                (row, row)
            );
        }
    }
    Ok(())
}

#[test]
fn nonzero_ties_on_face_edge_and_vertex() -> Test {
    // Source 0 has centroid (0,0,0). In B both triangles are at unit
    // distance. Their nearest features vary, but neither island may win.
    let mut a = islands(2)?;
    for (i, p) in [[-1., -1., 0.], [1., -1., 0.], [0., 2., 0.]]
        .into_iter()
        .enumerate()
    {
        a.set_position(i as u32, p).map_err(error)?;
    }
    for yz in [
        [[-1., -1.], [1., -1.], [0., 2.]],
        [[-1., 0.], [1., 0.], [0., 2.]],
        [[0., 0.], [1., 0.], [0., 2.]],
    ] {
        let mut b = a.clone();
        for i in 0..6 {
            let [y, z] = yz[i % 3];
            b.set_position(i as u32, [if i < 3 { -1. } else { 1. }, y, z])
                .map_err(error)?;
        }
        let c = compare(&a, &b, TEX).map_err(error)?.a_to_b;
        assert_eq!((c.live, c.samples, c.ambiguous, c.missing), (2, 1, 1, 0));
        assert!(!c.p95_within(1.));
        let mut separated = b.clone();
        for i in 3..6 {
            let [_, y, z] = b.position(i).map_err(error)?;
            separated
                .set_position(i, [1_f32.next_up(), y, z])
                .map_err(error)?;
        }
        let c = compare(&a, &separated, TEX).map_err(error)?.a_to_b;
        assert_eq!((c.samples, c.ambiguous, c.missing), (2, 0, 0));
    }
    Ok(())
}

#[test]
fn equidistant_fold_keeps_worst_same_chart_site() -> Test {
    let b = obj("v -4 0 0
v 4 0 0
v 0 4 0
v 0 0 4
vt 0 0
vt 1 0
vt 0.5 1
vt 0.5 -1
f 1/1 2/2 3/3
f 2/2 1/1 4/4
")?;
    // The first centroid (0,1,1) projects to (0,1,0) and (0,0,1).
    // V changes from 1/3 to 1/4 or -1/4; retain the larger displacement.
    let mut a = b.clone();
    a.set_position(2, [0., 3., 3.]).map_err(error)?;
    let c = compare(&a, &b, TEX).map_err(error)?.a_to_b;
    assert_eq!((c.samples, c.tied, c.ambiguous, c.missing), (2, 1, 0, 0));
    let hit = c.statistics.ok_or("missing fold")?.maximum;
    assert_eq!(hit.geometry.target_face, 1);
    assert_eq!(hit.geometry.distance_m, 1.);
    assert_eq!(hit.islands, [0, 0]);
    assert!((hit.texels - 2048. * 7. / 12.).abs() < 1e-10);
    let d = distance(&a, &b).map_err(error)?.a_to_b;
    assert_eq!(
        d.statistics.ok_or("missing distance")?.maximum.distance_m,
        1.
    );
    Ok(())
}
