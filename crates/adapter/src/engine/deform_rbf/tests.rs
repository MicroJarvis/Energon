use super::super::{Dispatcher, error_receipt_scene};
use energon_domain::{
    GaussianColumns, Gaussians, Mesh, MeshColumns, Metadata, Object, Options, Scene, SceneStore,
    Step,
};
use std::{fs, sync::Arc};

fn checked<T>(result: Result<T, impl std::fmt::Debug>) -> Result<T, String> {
    result.map_err(|e| format!("{e:?}"))
}

#[test]
#[ignore = "real 144 MiB spill threshold and ten-block session quota"]
fn rbf_cold_faults_refund_the_batch_and_recover() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!("n3-cold-{}", std::process::id()));
    checked(fs::create_dir(&dir))?;
    let meta = |id: &str| Metadata {
        name: id.into(),
        rev: 1,
    };
    // Pin 9120 position pages and 95 active mask pages in another store.
    // Hide a triangle and a splat with ten unique pages between them.
    let mut ballast = MeshColumns::default();
    for col in &mut ballast.positions {
        checked(col.extend_from_slice(&vec![0.; 3040 * 4096]))?;
    }
    let mut scene = Scene::default();
    let first = checked(scene.insert(Object::Mesh(checked(Mesh::new(ballast))?)))?;
    let pins = checked(SceneStore::new(scene.clone(), 1, usize::MAX, meta))?;
    let triangle = || {
        let mut m = MeshColumns::default();
        for (col, data) in m
            .positions
            .iter_mut()
            .zip([[0., 1., 0.], [0., 0., 1.], [0.; 3]])
        {
            checked(col.extend_from_slice(&data))?;
        }
        checked(m.corner_vertices.extend_from_slice(&[0, 1, 2]))?;
        checked(Mesh::new(m))
    };
    let second = checked(scene.insert(Object::Mesh(triangle()?)))?;
    checked(scene.insert(Object::Mesh(triangle()?)))?;
    let mut data = GaussianColumns::default();
    for (column, v) in data.centers.iter_mut().zip([0., 1., 2.]) {
        checked(column.extend_from_slice(&[v]))?;
    }
    // Share all non-position values with the zero and one columns.
    let [zero, one, _] = data.centers.clone();
    data.rotations_wxyz = [one, zero.clone(), zero.clone(), zero.clone()];
    data.log_scales = std::array::from_fn(|_| zero.clone());
    data.sh_dc = std::array::from_fn(|_| zero.clone());
    data.opacity_logits = zero;
    let gs = checked(scene.insert(Object::Gaussians(checked(Gaussians::new(0, data))?)))?;
    let store = checked(SceneStore::new_with_spill_quota(
        scene,
        1,
        usize::MAX,
        meta,
        Some(dir.clone()),
        10 * 16384,
    ))?;
    let mut tx = checked(store.begin(
        Options {
            if_rev: None,
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
        &[Step::On(first, 1), Step::On(second, 1), Step::On(gs, 1)],
    ))?;
    for _ in 0..3 {
        checked(tx.step(|e| {
            e.set_visible(false);
            Ok(())
        }))?;
    }
    checked(tx.commit())?;
    checked(store.flush_spills())?;
    assert_eq!(store.cold_stats(), (10, 0));
    let root = store.snapshot();
    let usage = store.usage();
    let mut d = Dispatcher::new("cold");
    d.store = Some(store);
    let history = |d: &mut Dispatcher| d.dispatch("inspect", r#"{"topic":"history"}"#);
    let before = history(&mut d);
    let unchanged = |d: &mut Dispatcher| -> Result<(), String> {
        assert_eq!(history(d), before);
        let s = d.store.as_ref().ok_or("missing store")?;
        assert!(Arc::ptr_eq(&root, &s.snapshot()));
        assert_eq!(s.usage(), usage);
        Ok(())
    };
    let op = r#"deform.rbf(\"positions\",\"euclidean\",1,[[0,0.01,0,0]],[],[0])"#;
    let mut n = 0;
    let mut splats = 0;
    for entry in checked(fs::read_dir(&dir))? {
        let path = checked(entry)?.path();
        let bytes = checked(fs::read(&path))?;
        for code in ["cold_corrupt", "cold_io"] {
            if code == "cold_io" {
                checked(fs::remove_file(&path))?;
            } else {
                checked(fs::write(&path, &bytes[..1024]))?;
            }
            n += 1;
            let request = format!(r#"{{"key":"bad{n}","p":"m3@1|move_x(1)|m2@2|{op}|g1@2|{op}"}}"#);
            let failure = d.dispatch("eval", &request);
            if failure == error_receipt_scene("rolled_back", code, 6) {
                splats += 1;
            } else {
                assert_eq!(failure, error_receipt_scene("rolled_back", code, 4));
            }
            unchanged(&mut d)?;
            assert_eq!(d.dispatch("eval", &request), failure);
            unchanged(&mut d)?;
            checked(fs::write(&path, &bytes))?;
        }
    }
    assert_eq!((n, splats), (20, 8));
    let request = |key| format!(r#"{{"key":"{key}","p":"m3@1|{op}"}}"#);
    let rejected = d.dispatch("eval", &request("full"));
    assert!(
        rejected.contains(r#""code":"cold_quota""#) && rejected.contains(r#""changed":0"#),
        "{rejected}"
    );
    unchanged(&mut d)?;
    let s = d.store.as_ref().ok_or("missing store")?;
    checked(s.undo(root.tx_id()))?;
    assert_eq!(s.cold_stats(), (10, 10));
    let recovered = d.dispatch("eval", &request("retry"));
    assert!(recovered.contains(r#""scene":"committed""#), "{recovered}");
    println!("N3 cold read errors={n} quota={rejected} restored=10 retry=committed");
    drop((d, root, pins));
    checked(fs::remove_dir(dir))
}
