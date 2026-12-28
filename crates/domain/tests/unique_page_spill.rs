//! Production SceneStore, real Gaussian attributes and independent bit checks.
use energon_core::{
    Column, Handle, PAGE_BYTES, PAGE_LEN, StorageError,
    transaction::{Asset, Fault, HISTORY_SPILL_LIMIT, Metadata, Options, Step},
};
use energon_domain::{
    Field, FrameMetadata, GaussianColumns, GaussianPlyExportOptions, GaussianPlyImportOptions,
    Gaussians, Object, Scene, SceneStore, read_gaussian_ply_path, write_gaussian_ply_writer,
};
use std::{collections::HashSet, fs, path::PathBuf, sync::Arc, time::Instant};

const N: usize = 1000;
const PAGES: usize = 10;
const OPTIONS: Options = Options {
    if_rev: None,
    reserve_bytes: 0,
    budget_bytes: PAGES * PAGE_BYTES,
};
fn metadata(id: &str) -> Metadata {
    Metadata {
        name: id.into(),
        rev: 1,
    }
}
fn directory(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("energon-{name}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    dir
}

fn splats(rows: usize) -> Gaussians {
    let zero = Column::filled(rows, 0.);
    Gaussians::new(
        0,
        GaussianColumns {
            centers: std::array::from_fn(|_| zero.clone()),
            log_scales: std::array::from_fn(|_| zero.clone()),
            rotations_wxyz: [
                Column::filled(rows, 1.),
                zero.clone(),
                zero.clone(),
                zero.clone(),
            ],
            sh_dc: std::array::from_fn(|_| zero.clone()),
            opacity_logits: Column::filled(rows, -1.),
            sh_rest: vec![],
        },
    )
    .unwrap()
}
fn check(s: &SceneStore, main: Handle, other: Handle, cursor: usize, rev: u64) {
    let root = s.snapshot();
    assert_eq!(
        (root.undo_len(), root.redo_len()),
        (cursor, if rev <= 1001 { 0 } else { N - cursor })
    );
    let state = root.state();
    assert_eq!(state.rev(), rev);
    assert_eq!(state.metadata(main).unwrap().rev, rev);
    assert!(state.is_visible(main).unwrap());
    assert_eq!(state.is_visible(other).unwrap(), cursor % 10 < 5);
    let Object::Gaussians(g) = state.objects().get(main).unwrap() else {
        unreachable!()
    };
    // Every edited page is independently reconstructed, including untouched
    // bits and all words of the mask. No saved snapshot serves as oracle.
    for (p, chunk) in g.columns().opacity_logits.chunks().enumerate() {
        let values = chunk.unwrap();
        let expected = if cursor == 0 {
            -1.
        } else {
            (cursor * PAGES + p) as f32
        };
        assert_eq!(values[0].to_bits(), expected.to_bits());
        assert!(values[1..].iter().all(|v| v.to_bits() == (-1f32).to_bits()));
    }
    assert!(
        g.active()
            .words()
            .chunks()
            .flat_map(Result::unwrap)
            .all(|w| w == u32::MAX)
    );
    let stats = s.spill_stats();
    assert!(stats.peak_with_reservations <= HISTORY_SPILL_LIMIT);
    assert!(stats.peak_retained_bytes <= HISTORY_SPILL_LIMIT);
    assert_eq!(stats.error, None);
}

#[test]
#[ignore = "1000 real commits across the production 144 MiB trigger"]
fn async_thousand_gaussian_edits_with_visibility_undo_redo() {
    let dir = directory("history");
    let mut objects = Scene::default();
    let main = objects
        .insert(Object::Gaussians(splats(PAGES * PAGE_LEN)))
        .unwrap();
    let other = objects.insert(Object::Gaussians(splats(PAGE_LEN))).unwrap();
    let s = SceneStore::new_with_spill_dir(objects, 1, usize::MAX, metadata, Some(dir.clone()))
        .unwrap();
    let base = s.usage().0;
    assert_eq!(base, (3 * PAGES + 1 + 4) * PAGE_BYTES);
    let mut hidden = 0;
    let mut shown = 0;
    for n in 1..=N {
        let plan = [
            Step::On(main, n as u64),
            Step::On(other, ((n - 1) / 5 + 1) as u64),
        ];
        let mut batch = s.begin(OPTIONS, &plan).unwrap();
        batch
            .step(|e| {
                for p in 0..PAGES {
                    e.write(
                        Field::OpacityLogit,
                        (p * PAGE_LEN) as u32,
                        (n * PAGES + p) as f32,
                    )?;
                }
                Ok(())
            })
            .unwrap();
        batch
            .step(|e| {
                if n % 10 == 5 {
                    hidden += 1;
                    e.set_visible(false);
                }
                if n % 10 == 0 {
                    shown += 1;
                    e.set_visible(true);
                }
                Ok(())
            })
            .unwrap();
        batch.commit().unwrap();
        check(&s, main, other, n, n as u64 + 1);
        if n == 5 {
            assert_eq!(s.spill_stats().hidden_bytes, 4 * PAGE_BYTES);
        }
        if n == 10 {
            assert_eq!(s.spill_stats().hidden_bytes, 0);
        }
    }
    assert_eq!((hidden, shown), (100, 100));
    s.flush_spills().unwrap();
    let stats = s.spill_stats();
    assert!(stats.writes > 0);
    let files = fs::read_dir(&dir).unwrap().count();
    assert_eq!(files, stats.writes);
    assert_eq!(
        stats.retained_bytes + files * PAGE_BYTES,
        10_000 * PAGE_BYTES
    );
    println!(
        "commits={N} hide={hidden} show={shown} base_bytes={base} unique_history_pages=10000 unique_history_bytes={} cold_files={files} stats={stats:?}",
        10_000 * PAGE_BYTES
    );
    let mut rev = 1001;
    for redo in [false, true] {
        let start = Instant::now();
        for i in 1..=N {
            let head = s.snapshot().tx_id();
            if redo {
                s.redo(head).unwrap();
            } else {
                s.undo(head).unwrap();
            }
            rev += 1;
            check(&s, main, other, if redo { i } else { N - i }, rev);
        }
        s.flush_spills().unwrap();
        let stats = s.spill_stats();
        println!(
            "redo={redo} checked_steps={N} ms={} stats={stats:?}",
            start.elapsed().as_millis()
        );
        assert!(stats.restores > 0);
        assert_eq!(
            stats.writes - stats.restores,
            fs::read_dir(&dir).unwrap().count()
        );
    }
    for _ in 0..N {
        s.undo(s.snapshot().tx_id()).unwrap();
    }
    let mut fork = s.begin(OPTIONS, &[Step::On(main, 4001)]).unwrap();
    fork.step(|e| {
        e.rename("fork");
        Ok(())
    })
    .unwrap();
    fork.commit().unwrap();
    s.flush_spills().unwrap();
    assert_eq!(s.snapshot().redo_len(), 0);
    assert_eq!(s.usage(), (base, 0));
    fs::remove_dir(&dir).unwrap();
    println!("fork_live={base} redo=0 files=0");
}

#[test]
fn shared_active_hidden_and_history_are_disjoint() {
    let mut objects = Scene::default();
    let g = splats(PAGE_LEN);
    let a = objects.insert(Object::Gaussians(g.clone())).unwrap();
    let b = objects.insert(Object::Gaussians(g)).unwrap();
    let s = SceneStore::new(objects, 1, 4 * PAGE_BYTES, metadata).unwrap();
    for (id, rev, visible, hidden) in [
        (a, 1, false, 0),
        (b, 1, false, 4),
        (a, 2, true, 0),
        (b, 2, true, 0),
    ] {
        let mut edit = s.begin(OPTIONS, &[Step::On(id, rev)]).unwrap();
        edit.step(|e| {
            e.set_visible(visible);
            Ok(())
        })
        .unwrap();
        edit.commit().unwrap();
        assert_eq!(s.usage(), (4 * PAGE_BYTES, 0));
        assert_eq!(s.spill_stats().hidden_bytes, hidden * PAGE_BYTES);
    }
    for hidden in [0, 4, 0, 0] {
        s.undo(s.snapshot().tx_id()).unwrap();
        assert_eq!(s.spill_stats().retained_bytes, hidden * PAGE_BYTES);
    }
    for hidden in [0, 4, 0, 0] {
        s.redo(s.snapshot().tx_id()).unwrap();
        assert_eq!(s.spill_stats().retained_bytes, hidden * PAGE_BYTES);
    }
}

#[test]
#[ignore = "requires the real G01-1 million-row SH3 corpus"]
fn async_g01_base_is_separate_and_oversize_hide_is_atomic() {
    let input = PathBuf::from(std::env::var_os("ENERGON_M0_CORPUS_DIR").unwrap()).join("G01-1.ply");
    let opts = GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world());
    let doc = read_gaussian_ply_path(&input, &opts).unwrap();
    assert_eq!(doc.active_count(), 1_000_000);
    assert_eq!(doc.gaussians.sh_degree(), 3);
    let mut pages = HashSet::new();
    doc.gaussians.collect_pages(&mut pages);
    let budget = pages.len() * PAGE_BYTES;
    assert!(budget > HISTORY_SPILL_LIMIT);
    let mut objects = Scene::default();
    let id = objects.insert(Object::Gaussians(doc.gaussians)).unwrap();
    let s = SceneStore::new(objects, 1, budget, metadata).unwrap();
    assert_eq!(s.usage(), (budget, 0));
    let before = s.snapshot();
    let mut b = s.begin(OPTIONS, &[Step::On(id, 1)]).unwrap();
    b.step(|e| {
        e.set_visible(false);
        Ok(())
    })
    .unwrap();
    assert_eq!(b.commit().unwrap_err().fault, Fault::ResourceLimit);
    assert!(Arc::ptr_eq(&before, &s.snapshot()));
    assert_eq!(s.spill_stats().retained_bytes, 0);
    println!(
        "G01-1 SH3 rows=1000000 pages={} hide=ResourceLimit stats={:?}",
        budget / PAGE_BYTES,
        s.spill_stats()
    );
}

#[test]
#[ignore = "real hidden cold pages and export failure before first output byte"]
fn async_cold_gaussian_export_returns_error_without_output() {
    let dir = directory("export");
    let g = splats(3042 * PAGE_LEN);
    let mut scene = Scene::default();
    let id = scene.insert(Object::Gaussians(g.clone())).unwrap();
    let s =
        SceneStore::new_with_spill_dir(scene, 1, usize::MAX, metadata, Some(dir.clone())).unwrap();
    let mut b = s.begin(OPTIONS, &[Step::On(id, 1)]).unwrap();
    b.step(|e| {
        e.set_visible(false);
        Ok(())
    })
    .unwrap();
    b.commit().unwrap();
    s.flush_spills().unwrap();
    let file = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    fs::write(file, [0]).unwrap();
    assert_eq!(g.verify_pages(), Err(StorageError::ColdCorrupt));
    let mut out = Vec::new();
    let result = write_gaussian_ply_writer(
        &mut out,
        &g,
        &energon_domain::SourceTransform::identity(),
        &GaussianPlyExportOptions::default(),
    );
    assert!(result.is_err());
    assert!(out.is_empty());
    drop(s);
    drop(g);
    fs::remove_dir(dir).unwrap();
    println!("damaged=ColdCorrupt export_bytes=0 files=0");
}
