use super::*;
use energon_domain::{
    GaussianPlyDocument, Object, Scene,
    gaussian_ply::WorldCropError,
    selection::{Domain, Predicate, SelectionError, SelectionIndex},
};

const LO: [f64; 3] = [-1.; 3];
const HI: [f64; 3] = [1.; 3];

fn room(count: usize) -> GaussianPlyDocument {
    read_gaussian_ply_bytes(
        &build_standard_gaussian_ply(&m0_g02_1_records(count), 0),
        &GaussianPlyImportOptions::default().with_frame(room_frame()),
    )
    .unwrap()
}

#[test]
fn shifted_preview_and_crop_agree_on_six_faces_corners_and_outside_ellipsoids() {
    let mut doc = room(16);
    assert_eq!(doc.gaussians.origin_shift(), Some([-1., 0., 0.]));
    // Keep physically distinct IDs even if they have identical positions.
    doc.gaussians
        .set_center(15, doc.gaussians.center(0).unwrap())
        .unwrap();
    doc.gaussians.delete(3).unwrap();
    let expected = [0, 1, 2, 4, 5, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut scene = Scene::default();
    let id = scene
        .insert(Object::Gaussians(doc.gaussians.clone()))
        .unwrap();
    let mut index = SelectionIndex::new(&scene, id, Domain::Gaussian).unwrap();
    let query = Predicate::Aabb { min: LO, max: HI };
    for _ in 0..2 {
        let preview = index.preview(&query).unwrap();
        assert!(preview.members().iter().eq(expected));
    }
    assert_eq!(doc.crop_world_box(LO, HI), Ok(2));
    assert!(doc.gaussians.active().iter().unwrap().eq(expected));
    assert_eq!(doc.crop_world_box(LO, HI), Ok(0));
    assert_eq!(doc.crop_world_box([3.; 3], [4.; 3]), Ok(expected.len()));
    assert_eq!(doc.active_count().unwrap(), 0);
    assert_eq!(doc.crop_world_box(LO, HI), Ok(0));
}

#[test]
fn closed_faces_survive_anchor_changes_and_source_roundtrip() {
    for reorder in [false, true] {
        let mut rows = m0_g02_1_records(16);
        let mut frame = room_frame();
        if reorder {
            rows.swap(0, 7);
        } else {
            frame.origin_shift = [-0.99, 0., 0.];
        }
        let mut doc = read_gaussian_ply_reader(
            Cursor::new(build_standard_gaussian_ply(&rows, 0)),
            &GaussianPlyImportOptions::default().with_frame(frame),
        )
        .unwrap();
        let expected: Vec<u32> = (0..16)
            .filter(|&i| i != 6 && i != if reorder { 0 } else { 7 })
            .collect();
        assert_eq!(
            doc.world_center(if reorder { 7 } else { 0 }).unwrap()[0],
            -1.
        );
        assert_eq!(doc.world_center(1).unwrap()[0], 1.);
        let mut scene = Scene::default();
        let id = scene
            .insert(Object::Gaussians(doc.gaussians.clone()))
            .unwrap();
        let mut index = SelectionIndex::new(&scene, id, Domain::Gaussian).unwrap();
        for _ in 0..2 {
            let preview = index
                .preview(&Predicate::Aabb { min: LO, max: HI })
                .unwrap();
            assert!(preview.members().iter().eq(expected.iter().copied()));
        }
        assert_eq!(doc.crop_world_box(LO, HI), Ok(2));
        assert!(
            doc.gaussians
                .active()
                .iter()
                .unwrap()
                .eq(expected.iter().copied())
        );
        let out = write_gaussian_ply_document_bytes(&doc, &Default::default()).unwrap();
        for (row, id) in parse_raw_standard_records(&out, 0).iter().zip(expected) {
            assert_eq!(row.pos, rows[id as usize].pos);
        }
        let mut read = read_gaussian_ply_bytes(&out, &Default::default()).unwrap();
        assert_eq!(read.crop_world_box(LO, HI), Ok(0));
    }
}

#[test]
fn source_rounding_collisions_and_single_axis_edits_across_pages() {
    use energon_core::transaction::Asset;
    let mut rows = vec![m0_g02_1_records(2)[1].clone(); PAGE_LEN + 3];
    // The original x and a point 10 nm outside round to the same local f32.
    for row in &mut rows[..=PAGE_LEN] {
        row.pos[0] = 0.000001;
    }
    let mut frame = room_frame();
    frame.origin_shift = [-0.99, 0., 0.];
    let mut doc = read_gaussian_ply_bytes(
        &build_standard_gaussian_ply(&rows, 0),
        &GaussianPlyImportOptions::default().with_frame(frame),
    )
    .unwrap();
    let mut pages = std::collections::HashSet::new();
    doc.gaussians.collect_pages(&mut pages);
    assert_eq!(pages.len(), (14 + 3) * 2 + 1);
    let inside = PAGE_LEN as u32 + 1;
    let mut p = doc.gaussians.center(inside).unwrap();
    assert_eq!(doc.gaussians.center(0).unwrap(), p);
    assert!(doc.world_center(0).unwrap()[0] > 1.);
    p[1] = 0.25;
    doc.gaussians.set_center(inside, p).unwrap();
    p[0] = p[0].next_up();
    doc.gaussians.set_center(inside + 1, p).unwrap();
    assert!(doc.world_center(inside + 1).unwrap()[0] > 1.);
    let point = [1., 0.25, 0.];
    assert_eq!(doc.world_center(inside).unwrap(), point);
    let mut scene = Scene::default();
    let id = scene
        .insert(Object::Gaussians(doc.gaussians.clone()))
        .unwrap();
    let mut index = SelectionIndex::new(&scene, id, Domain::Gaussian).unwrap();
    for query in [
        Predicate::Aabb { min: LO, max: HI },
        Predicate::Aabb {
            min: point,
            max: point,
        },
        Predicate::Sphere {
            center: point,
            radius: 0.,
        },
    ] {
        assert!(index.preview(&query).unwrap().members().iter().eq([inside]));
    }
    assert_eq!(doc.crop_world_box(LO, HI), Ok(PAGE_LEN + 2));
    assert!(doc.gaussians.active().iter().unwrap().eq([inside]));
    let out = write_gaussian_ply_document_bytes(&doc, &Default::default()).unwrap();
    let read = read_gaussian_ply_bytes(&out, &Default::default()).unwrap();
    assert_eq!(read.world_center(0).unwrap(), point);
}

#[test]
fn shifted_transaction_edits_and_undo_use_the_matching_snapshot() {
    use energon_core::{
        Axis, PAGE_BYTES,
        transaction::{Metadata, Options, Step},
    };
    use energon_domain::{Field, SceneStore};
    let mut frame = room_frame();
    frame.origin_shift = [-0.99, 0., 0.];
    let doc = read_gaussian_ply_bytes(
        &build_standard_gaussian_ply(&m0_g02_1_records(2), 0),
        &GaussianPlyImportOptions::default().with_frame(frame),
    )
    .unwrap();
    let mut scene = Scene::default();
    let id = scene
        .insert(Object::Gaussians(doc.gaussians.clone()))
        .unwrap();
    let store = SceneStore::new(scene, 4, 19 * PAGE_BYTES, |name| Metadata {
        name: name.to_owned(),
        rev: 1,
    })
    .unwrap();
    let before = store.snapshot();
    let mut tx = store
        .begin(
            Options {
                if_rev: None,
                reserve_bytes: PAGE_BYTES,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(id, 1)],
        )
        .unwrap();
    tx.step(|e| e.write(Field::Position(Axis::X), 1, 2.))
        .unwrap();
    tx.commit().unwrap();
    let after = store.snapshot();
    assert_eq!(store.usage().0, 19 * PAGE_BYTES);
    store.undo(after.tx_id()).unwrap();
    let restored = store.snapshot();
    store.redo(restored.tx_id()).unwrap();
    for (root, ids) in [
        (before, vec![0, 1]),
        (after, vec![0]),
        (restored, vec![0, 1]),
        (store.snapshot(), vec![0]),
    ] {
        let mut index = SelectionIndex::at(&root, id, Domain::Gaussian).unwrap();
        let selected = index
            .preview(&Predicate::Aabb { min: LO, max: HI })
            .unwrap();
        assert!(selected.members().iter().eq(ids.iter().copied()));
        let Object::Gaussians(mut g) = root.state().objects().get(id).unwrap().clone() else {
            unreachable!()
        };
        g.crop_world_box(LO, HI).unwrap();
        assert!(g.active().iter().unwrap().eq(ids));
    }
    // A raw export with another target transform must honor that target.
    let out = write_gaussian_ply_bytes(
        &doc.gaussians,
        &SourceTransform::identity(),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        parse_raw_standard_records(&out, 0)[1].pos,
        doc.gaussians.center(1).unwrap()
    );
}

#[test]
fn invalid_or_unresolved_input_never_commits_a_partial_mask() {
    let mut doc = room(16);
    for (lo, hi) in [(HI, LO), ([f64::NAN; 3], HI), (LO, [f64::INFINITY; 3])] {
        assert_eq!(
            doc.crop_world_box(lo, hi),
            Err(WorldCropError::Selection(SelectionError::InvalidPredicate))
        );
    }
    doc.gaussians.set_center(15, [0., 0., f32::NAN]).unwrap();
    assert_eq!(
        doc.crop_world_box(LO, HI),
        Err(WorldCropError::Selection(SelectionError::InvalidValue))
    );
    assert!(doc.gaussians.active().iter().unwrap().eq(0..16));
    doc.gaussians.delete(15).unwrap();
    doc.frame.origin_shift[0] += 1.;
    assert_eq!(
        doc.crop_world_box(LO, HI),
        Err(WorldCropError::InconsistentFrame)
    );
    doc.frame.origin_shift[0] -= 1.;
    assert_eq!(doc.crop_world_box(LO, HI), Ok(2));

    for unit in [None, Some(LengthUnit::Centimeter)] {
        let mut frame = room_frame();
        frame.unit = unit;
        frame.source_to_canonical = None;
        frame.canonical_to_source = None;
        let mut local = read_gaussian_ply_bytes(
            &build_standard_gaussian_ply(&m0_g02_1_records(16), 0),
            &GaussianPlyImportOptions::default()
                .with_frame(frame)
                .with_requirement(FrameRequirement::ImportOnly),
        )
        .unwrap();
        let operation = "world_crop";
        let cause = match unit {
            None => ContractError::UnknownUnits { operation },
            Some(_) => ContractError::MissingTransform { operation },
        };
        assert_eq!(
            local.crop_world_box(LO, HI),
            Err(WorldCropError::Frame(cause))
        );
        assert_eq!(
            local.gaussians.crop_world_box(LO, HI),
            Err(SelectionError::MissingAttribute)
        );
        assert_eq!(local.active_count().unwrap(), 16);
    }
}

#[test]
fn sub_ulp_offsets_survive_the_shift_and_invalidate_only_changed_previews() {
    let mut doc = room(3);
    let tiny = f32::from_bits(1);
    for (i, x) in [-tiny, 0., tiny].into_iter().enumerate() {
        doc.gaussians.set_center(i as u32, [x, 0., 0.]).unwrap();
    }
    // Each rounded sum is -1. Only the middle row lies exactly on the plane.
    let mut scene = Scene::default();
    let id = scene.insert(Object::Gaussians(doc.gaussians)).unwrap();
    let mut index = SelectionIndex::new(&scene, id, Domain::Gaussian).unwrap();
    let point = [-1., 0., 0.];
    let preview = index
        .preview(&Predicate::Aabb {
            min: point,
            max: point,
        })
        .unwrap();
    assert!(preview.members().iter().eq([1]));
    for (min, max, changed) in [([-2.; 3], HI, 0), (point, point, 2)] {
        let Object::Gaussians(g) = scene.get_mut(id).unwrap() else {
            unreachable!()
        };
        assert_eq!(g.crop_world_box(min, max), Ok(changed));
        if changed != 0 {
            assert!(g.active().iter().unwrap().eq([1]));
        }
        let index = SelectionIndex::new(&scene, id, Domain::Gaussian).unwrap();
        if changed == 0 {
            assert!(index.validate(&preview).is_ok());
        } else {
            assert!(matches!(
                index.validate(&preview),
                Err(SelectionError::StaleTopology)
            ));
        }
    }
}

#[test]
fn sh3_payload_and_original_row_order_survive_compaction() {
    let mut rows = m0_sh3_records(1, 5);
    for (i, row) in rows.iter_mut().enumerate() {
        row.pos = [i as f32 - 2., 0., 0.];
        row.rest[i] = 0.875;
    }
    let mut doc = read_gaussian_ply_bytes(
        &build_standard_gaussian_ply(&rows, 45),
        &GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world()),
    )
    .unwrap();
    doc.gaussians.delete(2).unwrap();
    let original = doc.clone();
    assert_eq!(doc.crop_world_box(LO, HI), Ok(2));
    assert!(doc.gaussians.active().iter().unwrap().eq([1, 3]));
    assert!(original.gaussians.active().iter().unwrap().eq([0, 1, 3, 4]));
    let out = write_gaussian_ply_document_bytes(&doc, &Default::default()).unwrap();
    let actual = parse_raw_standard_records(&out, 45);
    let metrics = compare_raw_records(&[rows[1].clone(), rows[3].clone()], &actual);
    assert_eq!(metrics.max_center_abs, 0.);
    assert_eq!(metrics.max_dc_abs, 0.);
    assert_eq!(metrics.max_scale_abs, 0.);
    assert_eq!(metrics.max_opacity_abs, 0.);
    assert_eq!(metrics.max_rest_abs, 0.);
    assert!(metrics.max_quat_deg <= 0.01);
}

#[test]
#[ignore = "Requires all five frozen G02 inputs via ENERGON_M0_CORPUS_DIR"]
fn frozen_g02_members_and_independent_readback() {
    let dir = PathBuf::from(std::env::var_os("ENERGON_M0_CORPUS_DIR").unwrap());
    // Frozen half-open grid ranges and explicit probe IDs from A3 manifest v1.
    for (i, xs) in [15..82, 12..79, 10..77, 8..75, 5..72]
        .into_iter()
        .enumerate()
    {
        let case = format!("G02-{}", i + 1);
        let mut doc = read_gaussian_ply_path(
            &dir.join(format!("{case}.ply")),
            &GaussianPlyImportOptions::default().with_frame(room_frame()),
        )
        .unwrap();
        assert_eq!(doc.active_count().unwrap(), 1_000_000);
        let original = doc.gaussians.clone();
        let start = std::time::Instant::now();
        assert_eq!(doc.crop_world_box(LO, HI), Ok(699_223));
        eprintln!("{case} crop {:?}", start.elapsed());
        let expected = (0u32..6).chain(8..16).chain((16..1_000_000).filter(|id| {
            let n = id - 16;
            xs.contains(&(n % 100))
                && (17..84).contains(&(n / 100 % 100))
                && (17..84).contains(&(n / 10_000))
        }));
        assert!(
            doc.gaussians.active().iter().unwrap().eq(expected),
            "{case}"
        );
        let bytes = write_gaussian_ply_document_bytes(&doc, &Default::default()).unwrap();
        let mut read = read_gaussian_ply_bytes(&bytes, &Default::default()).unwrap();
        assert_eq!(read.frame, doc.frame);
        assert_eq!(read.sh_degree(), ShDegree::Sh0);
        assert_eq!(read.active_count().unwrap(), 300_777);
        assert_eq!(read.crop_world_box(LO, HI), Ok(0));
        for (new, old) in read
            .gaussians
            .active()
            .iter()
            .unwrap()
            .zip(doc.gaussians.active().iter().unwrap())
        {
            let a = original.center(old).unwrap().map(f64::from);
            let b = read.gaussians.center(new).unwrap().map(f64::from);
            assert!(vec3_dist(a, b) <= 1e-6);
            assert_eq!(original.sh_dc(old), read.gaussians.sh_dc(new));
            assert_eq!(
                original.opacity_logit(old),
                read.gaussians.opacity_logit(new)
            );
            let lhs = original.log_scale(old).unwrap();
            let rhs = read.gaussians.log_scale(new).unwrap();
            for (a, b) in lhs.into_iter().zip(rhs) {
                assert!((a - b).abs() <= 1e-5 * a.abs().max(1.));
            }
            let rotation = |g: &Gaussians, row| {
                QuaternionWxyz::from_raw(g.rotation_wxyz(row).unwrap().map(f64::from)).unwrap()
            };
            assert!(
                rotation(&original, old).angular_error_deg(rotation(&read.gaussians, new)) <= 0.01
            );
        }
    }
}
