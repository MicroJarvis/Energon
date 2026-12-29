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
    assert_eq!(energon_core::transaction::HISTORY_SPILL_TRIGGER, 144 << 20);
    assert_eq!(HISTORY_SPILL_LIMIT, 192 << 20);
    assert_eq!(energon_core::SPILL_QUOTA, 2 << 30);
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
        let mut latency = [Vec::new(), Vec::new()];
        for i in 1..=N {
            let head = s.snapshot().tx_id();
            let before = s.history_stats();
            let timer = Instant::now();
            if redo {
                s.redo(head).unwrap();
            } else {
                s.undo(head).unwrap();
            }
            let elapsed = timer.elapsed().as_nanos();
            let after = s.history_stats();
            let cold = after.cold_undo + after.cold_redo > before.cold_undo + before.cold_redo;
            latency[usize::from(cold)].push(elapsed);
            rev += 1;
            check(&s, main, other, if redo { i } else { N - i }, rev);
        }
        s.flush_spills().unwrap();
        let stats = s.spill_stats();
        println!(
            "redo={redo} checked_steps={N} ms={} stats={stats:?}",
            start.elapsed().as_millis()
        );
        let history = s.history_stats();
        for (source, mut times) in ["hot", "cold"].into_iter().zip(latency) {
            times.sort_unstable();
            let n = times.len();
            if n > 0 {
                println!(
                    "latency redo={redo} {source} n={n} p95_ns={} max_ns={}",
                    times[(95 * n).div_ceil(100) - 1],
                    times[n - 1]
                );
            }
        }
        let count = if redo {
            history.hot_redo + history.cold_redo
        } else {
            history.hot_undo + history.cold_undo
        };
        assert_eq!(count, N);
        assert_eq!(history.failed, 0);
        assert_eq!(
            stats.disk.live,
            (stats.writes - stats.restores) * PAGE_BYTES
        );
        assert_eq!(stats.disk.reserved, 0);
        println!("history={history:?} expected={N} actual={count}");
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
    let h = s.history_stats();
    let d = s.spill_stats().disk;
    assert_eq!(
        (h.hot_undo + h.cold_undo, h.hot_redo + h.cold_redo, h.failed),
        (2 * N, N, 0)
    );
    assert_eq!((d.live, d.reserved), (0, 0));
    println!("fork_live={base} redo=0 files=[] history={h:?} disk={d:?}");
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
    assert_eq!(doc.active_count().unwrap(), 1_000_000);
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

fn ballast(pages: usize) -> Gaussians {
    let filler = Column::filled(pages * PAGE_LEN, 0.);
    Gaussians::new(
        0,
        GaussianColumns {
            centers: std::array::from_fn(|_| filler.clone()),
            log_scales: std::array::from_fn(|_| filler.clone()),
            rotations_wxyz: std::array::from_fn(|_| filler.clone()),
            sh_dc: std::array::from_fn(|_| filler.clone()),
            opacity_logits: filler,
            sh_rest: vec![],
        },
    )
    .unwrap()
}

// Pin the prefix in a second live store. Exactly 9,215 pages are shared:
// 8,870 zero pages + 278 mask pages of ballast, two 33-page columns
// and the first mask page. Only the distinct tails can be evicted, regardless
// of HashMap order. There are no test hooks in the reader or writer.
#[test]
fn hidden_cold_mask_and_diagnostic_tails_are_fallible() {
    use energon_domain::{
        ContractError, GaussianPlyIoError, PlyShPolicy, SourceTransform,
        gaussian_diagnostics::diagnose,
    };
    let dir = directory("cold-tail");
    let last = 32 * PAGE_LEN;
    let rows = last + 1;
    let zero = Column::filled(rows, 0.);
    let mut columns = GaussianColumns {
        centers: std::array::from_fn(|_| zero.clone()),
        log_scales: std::array::from_fn(|_| zero.clone()),
        rotations_wxyz: [
            Column::filled(rows, 1.),
            zero.clone(),
            zero.clone(),
            zero.clone(),
        ],
        sh_dc: std::array::from_fn(|_| zero.clone()),
        opacity_logits: zero.clone(),
        sh_rest: vec![zero; 9],
    };
    columns.opacity_logits.set(last, 0.5).unwrap();
    columns.sh_rest[0].set(last, 0.75).unwrap();
    let gs = Gaussians::new(1, columns).unwrap();
    let mut prefix = gs.clone();
    prefix.set_sh_rest(last as u32, 0, 1.).unwrap();
    prefix.set_opacity_logit(last as u32, 1.).unwrap();
    prefix.delete(last as u32).unwrap();
    let ballast = ballast(8870);
    let mut shared = Scene::default();
    shared.insert(Object::Gaussians(ballast.clone())).unwrap();
    shared.insert(Object::Gaussians(prefix)).unwrap();
    let pins = SceneStore::new(shared, 1, usize::MAX, metadata).unwrap();
    let mut scene = Scene::default();
    let filler_id = scene.insert(Object::Gaussians(ballast)).unwrap();
    let id = scene.insert(Object::Gaussians(gs)).unwrap();
    let store =
        SceneStore::new_with_spill_dir(scene, 1, usize::MAX, metadata, Some(dir.clone())).unwrap();
    let mut tx = store
        .begin(OPTIONS, &[Step::On(filler_id, 1), Step::On(id, 1)])
        .unwrap();
    for _ in 0..2 {
        tx.step(|edit| {
            edit.set_visible(false);
            Ok(())
        })
        .unwrap();
    }
    tx.commit().unwrap();
    store.flush_spills().unwrap();
    let root = store.snapshot();
    let state = root.state();
    let Object::Gaussians(gs) = state.objects().get(id).unwrap() else {
        unreachable!()
    };
    let before = store.usage();
    assert_eq!(before, (9215 * PAGE_BYTES, 0));
    assert_eq!(store.cold_stats(), (3, 0));
    assert!(!state.is_visible(id).unwrap());
    assert_eq!(gs.active_count(), Ok(rows));
    assert_eq!(gs.active().iter().unwrap().count(), rows);
    assert_eq!(gs.active().iter_page(32).unwrap().next(), Some(last as u32));
    let healthy = diagnose(gs).unwrap();
    assert_eq!(healthy.active_count, rows);
    let files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 3);
    for path in files {
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), PAGE_BYTES);
        let tag = u32::from_ne_bytes(bytes[..4].try_into().unwrap());
        let field = match tag {
            1 => "mask",
            x if x == 0.75f32.to_bits() => "sh_rest",
            x if x == 0.5f32.to_bits() => "opacity",
            _ => panic!("unexpected cold page"),
        };
        for expected in [StorageError::ColdCorrupt, StorageError::ColdIo] {
            if expected == StorageError::ColdIo {
                fs::remove_file(&path).unwrap();
            } else {
                let mut damaged = bytes.clone();
                damaged[PAGE_BYTES - 1] ^= 1;
                fs::write(&path, damaged).unwrap();
            }
            let count = gs.active_count();
            let iter = gs.active().iter().map(Iterator::count);
            let scan = diagnose(gs).map(|report| report.active_count);
            assert_eq!(scan, Err(expected));
            if field == "mask" {
                use energon_domain::weight_field::{
                    Constraints, Error as WeightError, Mode, WeightField,
                };
                assert_eq!(
                    WeightField::gaussians(
                        gs,
                        Constraints {
                            mode: Mode::Euclidean,
                            controls: &[0],
                            fixed: &[],
                            radius_m: 1.
                        }
                    )
                    .err(),
                    Some(WeightError::Storage(expected))
                );
                assert_eq!(gs.active().words().get(0), Ok(u32::MAX));
                assert_eq!(gs.active().words().get(PAGE_LEN), Err(expected));
                assert_eq!(count, Err(expected));
                assert_eq!(iter, Err(expected));
                assert_eq!(
                    gs.active().iter_page(32).map(Iterator::count),
                    Err(expected)
                );
                assert_eq!(state.active_count(id), Err(expected));
                assert_eq!(state.cached_active_count(id), None);
            } else {
                assert_eq!(count, Ok(rows));
                assert_eq!(iter, Ok(rows));
                let col = if field == "sh_rest" {
                    &gs.columns().sh_rest[0]
                } else {
                    &gs.columns().opacity_logits
                };
                assert_eq!(col.get(last - 1), Ok(0.));
                assert_eq!(col.get(last), Err(expected));
                assert_eq!(col.chunks().last(), Some(Err(expected)));
                assert_eq!(col.values().last(), Some(Err(expected)));
                assert_eq!(col.read(last - 1, &mut [0.; 2]), Err(expected));
                let mut cloned = col.clone();
                assert_eq!(cloned.extend_from_slice(&[1.]), Err(expected));
                assert_eq!(cloned.len(), rows);
            }
            let mut output = Vec::new();
            let export = write_gaussian_ply_writer(
                &mut output,
                gs,
                &SourceTransform::identity(),
                &GaussianPlyExportOptions::default().with_sh_policy(PlyShPolicy::CompleteSh0ToSh3),
            );
            assert!(
                matches!(export,Err(GaussianPlyIoError::Contract(ContractError::Storage(e))) if e==expected)
            );
            assert!(output.is_empty());
            assert_eq!(
                store.undo(root.tx_id()).unwrap_err().fault,
                Fault::Storage(expected)
            );
            assert!(Arc::ptr_eq(&root, &store.snapshot()));
            assert_eq!(store.usage(), before);
            assert_eq!(store.cold_stats(), (3, 0));
            println!(
                "cold_tail={field} fault={expected:?} active_count={count:?} iter={iter:?} diagnose={scan:?} export=Storage({expected:?}) output=0 undo=Storage({expected:?}) root=unchanged usage={before:?}"
            );
            fs::write(&path, &bytes).unwrap();
            assert_eq!(gs.active_count(), Ok(rows));
            assert_eq!(gs.active().iter().unwrap().last(), Some(last as u32));
            assert_eq!(diagnose(gs).unwrap(), healthy);
        }
    }
    assert_eq!(state.active_count(id), Ok(Some(rows)));
    assert_eq!(state.cached_active_count(id), Some(rows));
    store.undo(root.tx_id()).unwrap();
    assert_eq!(store.cold_stats(), (3, 3));
    fs::remove_dir(dir).unwrap();
    println!("healthy_and_repaired={rows} writes=3 restores=3 files=0");
    drop(pins);
}

#[test]
fn cold_mesh_diagnostics_and_both_exporters_retain_page_errors() -> std::io::Result<()> {
    use energon_domain::{
        ContractError, Mesh, MeshColumns, MeshObjError, MeshPlyError, mesh_diagnostics::diagnose,
        write_mesh_obj_bytes, write_mesh_ply_bytes,
    };
    let dir = directory("cold-mesh");
    let mesh = Mesh::new(MeshColumns {
        positions: [
            [0., 6., 0., 1., 1., 2.],
            [0., 0., 6., 1., 1., 1.],
            [0., 0., 0., -1., 1., 1.],
        ]
        .map(|axis| Column::from_slice(&axis)),
        corner_vertices: Column::from_slice(&[0, 1, 2, 3, 4, 5]),
        ..Default::default()
    })
    .unwrap();
    use energon_domain::weight_field::{Constraints, Error as WeightError, Mode, WeightField};
    let weights = |mode| {
        WeightField::mesh(
            &mesh,
            Constraints {
                mode,
                controls: &[0],
                fixed: &[2],
                radius_m: 10.,
            },
        )
        .and_then(|f| f.sample(1))
    };
    let modes = [Mode::Euclidean, Mode::Geodesic];
    let samples = modes.map(|mode| weights(mode).unwrap());
    let expected = diagnose(&mesh).unwrap();
    assert_eq!(expected.self_intersection_pairs, [[0, 1]]);
    let obj = write_mesh_obj_bytes(&mesh).unwrap();
    let ply = write_mesh_ply_bytes(&mesh).unwrap();
    // 8935 columns pages + 280 mask pages remain shared.
    let mut scene = Scene::default();
    let filler = scene.insert(Object::Gaussians(ballast(8935))).unwrap();
    let pins = SceneStore::new(scene.clone(), 1, usize::MAX, metadata).unwrap();
    let id = scene.insert(Object::Mesh(mesh.clone())).unwrap();
    let store =
        SceneStore::new_with_spill_dir(scene, 1, usize::MAX, metadata, Some(dir.clone())).unwrap();
    let mut tx = store
        .begin(OPTIONS, &[Step::On(filler, 1), Step::On(id, 1)])
        .unwrap();
    for _ in 0..2 {
        tx.step(|e| {
            e.set_visible(false);
            Ok(())
        })
        .unwrap();
    }
    tx.commit().unwrap();
    store.flush_spills().unwrap();
    assert_eq!(store.cold_stats(), (6, 0));
    let files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 6);
    let root = store.snapshot();
    let usage = store.usage();
    for pair in files.as_chunks::<2>().0 {
        let first = fs::read(&pair[0])?;
        let second = fs::read(&pair[1])?;
        fs::write(&pair[0], &first[..12])?;
        fs::remove_file(&pair[1])?;
        for target in [1, 2].into_iter().cycle().take(16) {
            assert!(matches!(
                energon_domain::mesh_simplify::simplify(&mesh, target, None),
                Err(Fault::Storage(StorageError::ColdCorrupt))
            ));
        }
        assert!(Arc::ptr_eq(&root, &store.snapshot()));
        assert_eq!(store.usage(), usage);
        fs::write(&pair[0], first)?;
        fs::write(&pair[1], second)?;
    }
    for file in files {
        let original = fs::read(&file).unwrap();
        for error in [StorageError::ColdCorrupt, StorageError::ColdIo] {
            if error == StorageError::ColdIo {
                fs::remove_file(&file).unwrap()
            } else {
                fs::write(&file, &original[..PAGE_BYTES - 1]).unwrap()
            }
            for mode in modes {
                assert_eq!(weights(mode), Err(WeightError::Storage(error)));
            }
            assert!(Arc::ptr_eq(&root, &store.snapshot()));
            assert_eq!(diagnose(&mesh), Err(ContractError::Storage(error)));
            for target in [1, 2] {
                assert!(
                    matches!(energon_domain::mesh_simplify::simplify(&mesh,target,None),Err(Fault::Storage(e)) if e==error)
                );
            }
            assert!(matches!(
                energon_domain::mesh_repair::repair_mesh(&mesh, Default::default()),
                Err(Fault::Storage(e)) if e == error
            ));
            assert!(matches!(
                energon_domain::mesh_clip::clip_box(&mesh, [-1.; 3], [0.5; 3]),
                Err(Fault::Storage(e)) if e == error
            ));
            assert!(
                matches!(write_mesh_obj_bytes(&mesh),Err(MeshObjError::Storage(e)) if e==error)
            );
            assert!(
                matches!(write_mesh_ply_bytes(&mesh),Err(MeshPlyError::Storage(e)) if e==error)
            );
            #[cfg(unix)]
            {
                use energon_domain::output::{At, Cause, Format, Phase, publish};
                let receipt = publish(
                    &store,
                    At { object: id, rev: 2 },
                    Format::MeshPly,
                    &dir,
                    std::path::Path::new("out.ply"),
                );
                assert!(
                    matches!(receipt.error,Some((Phase::Encode,Cause::Storage(e))) if e==error)
                );
                assert!(!dir.join("out.ply").exists());
            }
            fs::write(&file, &original).unwrap();
        }
    }
    assert_eq!(diagnose(&mesh).unwrap(), expected);
    assert_eq!(write_mesh_obj_bytes(&mesh).unwrap(), obj);
    assert_eq!(write_mesh_ply_bytes(&mesh).unwrap(), ply);
    store.undo(store.snapshot().tx_id()).unwrap();
    assert_eq!(store.cold_stats(), (6, 6));
    assert_eq!(modes.map(|mode| weights(mode).unwrap()), samples);
    fs::remove_dir(dir).unwrap();
    drop(pins);
    println!(
        "mesh pages=6 corrupt=6 missing=6 diagnostics=Storage OBJ=Storage PLY=Storage publish=Encode/Storage restored=6 identical=true files=0"
    );
    Ok(())
}

#[test]
fn l4_mixed_hidden_validation_and_resident_returns() -> Result<(), String> {
    fn check_result<T>(result: Result<T, impl std::fmt::Debug>) -> Result<T, String> {
        result.map_err(|e| format!("{e:?}"))
    }

    let dir = directory("mixed");
    let mut objects = Scene::default();
    let filler = check_result(objects.insert(Object::Gaussians(ballast(8935))))?;
    let pins = check_result(SceneStore::new(objects.clone(), 1, usize::MAX, metadata))?;
    let gs = splats(PAGE_LEN);
    let id = check_result(objects.insert(Object::Gaussians(gs.clone())))?;
    let s = check_result(SceneStore::new_with_spill_quota(
        objects,
        1,
        usize::MAX,
        metadata,
        Some(dir.clone()),
        4 * PAGE_BYTES,
    ))?;
    assert_eq!(pins.usage().0, 9215 * PAGE_BYTES);
    let mut batch = check_result(s.begin(OPTIONS, &[Step::On(filler, 1), Step::On(id, 1)]))?;
    for _ in 0..2 {
        check_result(batch.step(|e| {
            e.set_visible(false);
            Ok(())
        }))?;
    }
    check_result(batch.commit())?;
    check_result(s.flush_spills())?;
    assert_eq!(s.spill_stats().disk.live, 4 * PAGE_BYTES);
    let mut batch = check_result(s.begin(OPTIONS, &[Step::On(id, 2)]))?;
    check_result(batch.step(|e| {
        e.rename("hidden");
        Ok(())
    }))?;
    check_result(batch.commit())?;
    let shared = s.snapshot();
    let first = check_result(s.undo(shared.tx_id()))?;
    assert_eq!(first.recovery.verified, 4);
    // Changing a cold hidden page would retain the original and require
    // another block. Even with a redo branch it must fail before publication.
    let before = s.snapshot();
    let mut batch = check_result(s.begin(OPTIONS, &[Step::On(id, 4)]))?;
    check_result(batch.step(|e| e.write(Field::OpacityLogit, 0, 2.)))?;
    assert_eq!(
        batch.commit().err().map(|e| e.fault),
        Some(Fault::Storage(StorageError::ColdQuota))
    );
    assert!(Arc::ptr_eq(&before, &s.snapshot()));
    let second = check_result(s.redo(before.tx_id()))?;
    assert_eq!(second.recovery.verified, 4);
    assert_eq!(s.cold_stats(), (4, 0));
    assert_eq!(s.spill_stats().disk.live, 4 * PAGE_BYTES);
    check_result(s.undo(Some(second.tx_id)))?;
    let restored = check_result(s.undo(s.snapshot().tx_id()))?;
    assert_eq!(restored.recovery.verified, 4);
    assert_eq!(s.cold_stats(), (4, 4));
    assert_eq!(check_result(gs.columns().opacity_logits.get(0))?, -1.);
    let hot = check_result(SceneStore::new(
        s.snapshot().state().objects().clone(),
        1,
        usize::MAX,
        metadata,
    ))?;
    assert_eq!(
        check_result(s.redo(s.snapshot().tx_id()))?
            .recovery
            .source(),
        "hot"
    );
    assert_eq!(
        check_result(s.undo(s.snapshot().tx_id()))?
            .recovery
            .source(),
        "hot"
    );
    let h = s.history_stats();
    assert_eq!(
        (h.cold_undo, h.cold_redo, h.hot_undo, h.hot_redo),
        (3, 1, 1, 1)
    );
    let d = s.spill_stats().disk;
    assert_eq!((d.live, d.reserved, d.peak), (0, 0, 4 * PAGE_BYTES));
    check_result(fs::remove_dir(dir))?;
    println!(
        "hidden_verified=4 installed=4 mixed_pages=9219 quota_refused=true history={h:?} disk={d:?} files=[]"
    );
    drop((pins, hot));
    Ok(())
}

#[test]
fn orientation_cold_faults_poison_the_entire_batch_including_late_corner_swaps()
-> Result<(), String> {
    fn error(e: impl std::fmt::Debug) -> String {
        format!("{e:?}")
    }

    use energon_domain::{
        Mesh, MeshColumns,
        mesh_repair::{OrientationScope, orient_mesh},
    };
    let dir = directory("cold-orient");
    let mut mesh = Mesh::new(MeshColumns {
        positions: [[0., 1., 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 1.]]
            .map(|axis| Column::from_slice(&axis)),
        corner_vertices: Column::from_slice(&[0, 1, 2, 0, 3, 1, 0, 2, 3, 1, 3, 2]),
        uv_sets: (0..2)
            .map(|_| std::array::from_fn(|_| Column::filled(12, 0.5)))
            .collect(),
        corner_normals: Some([0., 1., 0.].map(|x| Column::filled(12, x))),
        ..Default::default()
    })
    .map_err(error)?;
    mesh.mark_seam(0).map_err(error)?;
    let mut scene = Scene::default();
    let filler = scene
        .insert(Object::Gaussians(ballast(8935)))
        .map_err(error)?;
    let pins = SceneStore::new(scene.clone(), 1, usize::MAX, metadata).map_err(error)?;
    let id = scene.insert(Object::Mesh(mesh.clone())).map_err(error)?;
    let store = SceneStore::new_with_spill_dir(scene, 1, usize::MAX, metadata, Some(dir.clone()))
        .map_err(error)?;
    let mut tx = store
        .begin(OPTIONS, &[Step::On(filler, 1), Step::On(id, 1)])
        .map_err(error)?;
    for _ in 0..2 {
        tx.step(|e| {
            e.set_visible(false);
            Ok(())
        })
        .map_err(error)?;
    }
    tx.commit().map_err(error)?;
    store.flush_spills().map_err(error)?;
    let root = store.snapshot();
    let usage = store.usage();
    let files: Vec<_> = fs::read_dir(&dir)
        .map_err(error)?
        .map(|e| e.map(|file| file.path()))
        .collect::<Result<_, _>>()
        .map_err(error)?;
    // Two masks, XYZ, topology, four UV axes, three normal axes and one seam.
    assert_eq!(files.len(), 14);
    for path in files {
        let bytes = fs::read(&path).map_err(error)?;
        for expected in [StorageError::ColdCorrupt, StorageError::ColdIo] {
            if expected == StorageError::ColdCorrupt {
                fs::write(&path, &bytes[..PAGE_BYTES - 1]).map_err(error)?;
            } else {
                fs::remove_file(&path).map_err(error)?;
            }
            let mut tx = store
                .begin(OPTIONS, &[Step::On(id, 2), Step::Action])
                .map_err(error)?;
            tx.step(|e| {
                e.rename("discard");
                Ok(())
            })
            .map_err(error)?;
            let failure = tx
                .step(|e| e.edit_mesh(|m| orient_mesh(m, OrientationScope::Whole)))
                .err()
                .ok_or("expected storage failure")?;
            assert_eq!(failure.fault, Fault::Storage(expected));
            assert_eq!(failure.step, 2);
            assert_eq!(
                failure.disposition,
                energon_core::transaction::Disposition::RolledBack
            );
            assert_eq!(tx.commit().err(), Some(failure));
            assert!(Arc::ptr_eq(&root, &store.snapshot()));
            assert_eq!(store.usage(), usage);
            fs::write(&path, &bytes).map_err(error)?;
        }
    }
    assert_eq!(mesh.triangle(0).map_err(error)?, [0, 1, 2]);
    assert!(mesh.seam_marked(0).map_err(error)?);
    let (next, report) = orient_mesh(&mesh, OrientationScope::Whole).map_err(error)?;
    assert_eq!(report.flipped_faces, [0, 1, 2, 3]);
    assert!(
        next.ok_or("missing oriented mesh")?
            .seam_marked(2)
            .map_err(error)?
    );
    store.undo(root.tx_id()).map_err(error)?;
    fs::remove_dir(dir).map_err(error)?;
    drop(pins);
    Ok(())
}

#[test]
fn mixed_cold_page_priority_across_processes() -> std::io::Result<()> {
    for _ in 0..3 {
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "cold_mesh_diagnostics_and_both_exporters_retain_page_errors",
                "--nocapture",
            ])
            .output()?;
        let log = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && log.contains("mesh pages=6"),
            "{log} {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

#[test]
fn fill_holes_cold_pages_and_mixed_faults_are_atomic() {
    use energon_domain::{
        Mesh, MeshColumns,
        mesh_repair::{FillScope, fill_holes},
    };
    let dir = directory("cold-fill");
    let points = [
        [1., 2., 2., 1., 0., 3., 3., 0.],
        [1., 1., 2., 2., 0., 0., 3., 3.],
        [0.; 8],
    ];
    let corners = [
        4, 5, 1, 4, 1, 0, 5, 6, 2, 5, 2, 1, 6, 7, 3, 6, 3, 2, 7, 4, 0, 7, 0, 3,
    ];
    let mesh = Mesh::new(MeshColumns {
        positions: points.map(|p| Column::from_slice(&p)),
        corner_vertices: Column::from_slice(&corners),
        uv_sets: (1..=2)
            .map(|scale| {
                std::array::from_fn(|axis| {
                    Column::from_slice(&corners.map(|i| points[axis][i as usize] * scale as f32))
                })
            })
            .collect(),
        corner_normals: Some([0., 0., 1.].map(|v| Column::filled(24, v))),
        face_groups: Some(Column::filled(8, 74)),
        face_materials: Some(Column::filled(8, 65)),
        ..Default::default()
    })
    .unwrap();
    let mut scene = Scene::default();
    let filler = scene.insert(Object::Gaussians(ballast(8935))).unwrap();
    let pins = SceneStore::new(scene.clone(), 1, usize::MAX, metadata).unwrap();
    let id = scene.insert(Object::Mesh(mesh.clone())).unwrap();
    let store =
        SceneStore::new_with_spill_dir(scene, 1, usize::MAX, metadata, Some(dir.clone())).unwrap();
    let mut tx = store
        .begin(OPTIONS, &[Step::On(filler, 1), Step::On(id, 1)])
        .unwrap();
    for _ in 0..2 {
        tx.step(|e| {
            e.set_visible(false);
            Ok(())
        })
        .unwrap();
    }
    tx.commit().unwrap();
    store.flush_spills().unwrap();
    let root = store.snapshot();
    let usage = store.usage();
    let pages: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    assert_eq!(pages.len(), 15);
    let fill = |m: &Mesh| fill_holes(m, FillScope::Vertices((0..4).collect()));
    let check = |expected| {
        let mut tx = store
            .begin(OPTIONS, &[Step::On(id, 2), Step::Action])
            .unwrap();
        tx.step(|e| {
            e.rename("discard");
            Ok(())
        })
        .unwrap();
        let failure = tx.step(|e| e.edit_mesh(fill)).unwrap_err();
        assert_eq!(failure.fault, Fault::Storage(expected));
        assert_eq!(
            failure.disposition,
            energon_core::transaction::Disposition::RolledBack
        );
        assert_eq!(tx.commit().err(), Some(failure));
        assert!(Arc::ptr_eq(&root, &store.snapshot()));
        assert_eq!(store.usage(), usage);
        assert_eq!(store.cold_stats(), (15, 0));
    };
    for (path, bytes) in &pages {
        fs::write(path, &bytes[..PAGE_BYTES - 1]).unwrap();
        check(StorageError::ColdCorrupt);
        fs::remove_file(path).unwrap();
        check(StorageError::ColdIo);
        fs::write(path, bytes).unwrap();
    }
    let page = |tag: u32| {
        pages
            .iter()
            .find(|(_, bytes)| bytes[..4] == tag.to_ne_bytes())
            .unwrap()
    };
    let (group, groups) = page(74);
    let (mat, mats) = page(65);
    for swap in [false, true] {
        let (first, second) = if swap { (mat, group) } else { (group, mat) };
        fs::remove_file(first).unwrap();
        fs::write(second, [0]).unwrap();
        for _ in 0..8 {
            check(if swap {
                StorageError::ColdIo
            } else {
                StorageError::ColdCorrupt
            });
        }
        fs::write(group, groups).unwrap();
        fs::write(mat, mats).unwrap();
    }
    assert_eq!(fill(&mesh).unwrap().1.added_faces, 2);
    store.undo(root.tx_id()).unwrap();
    fs::remove_dir(dir).unwrap();
    drop(pins);
    println!("15 cold pages x 2 failures + 16 mixed, root and usage unchanged");
}
