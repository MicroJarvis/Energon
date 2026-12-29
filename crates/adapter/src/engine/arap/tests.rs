use super::super::{Dispatcher, error_receipt_scene};
use energon_domain::{
    CanonicalPlan, Mesh, MeshColumns, Metadata, Object, Options, Scene, SceneStore, Step,
};
use std::{fs, sync::Arc};

fn square() -> Mesh {
    let mut m = MeshColumns::default();
    for (col, data) in m
        .positions
        .iter_mut()
        .zip([[0., 1., 0., 1.], [0., 0., 1., 1.], [0.; 4]])
    {
        col.extend_from_slice(&data).unwrap();
    }
    m.corner_vertices
        .extend_from_slice(&[0, 1, 2, 1, 3, 2])
        .unwrap();
    Mesh::new(m).unwrap()
}

fn metadata(name: &str) -> Metadata {
    Metadata {
        name: name.into(),
        rev: 1,
    }
}

#[test]
fn arap_rejected_batch_keeps_root_history_cache_and_redo() {
    let mut scene = Scene::default();
    scene.insert(Object::Mesh(square())).unwrap();
    let mut d = Dispatcher::new("arap");
    d.store = Some(SceneStore::new(scene, 0, usize::MAX, metadata).unwrap());
    let move_handle = r#"mesh.arap(\"geodesic\",4,[3],[0,1],[[0.01,0,0]],128)"#;
    let edit = d.dispatch(
        "eval",
        &format!(r#"{{"key":"ok","p":"m1@1|{move_handle}"}}"#),
    );
    assert!(edit.contains("committed"), "{edit}");
    let undo = d.dispatch("tx", r#"{"key":"undo","action":"undo","head":"t1"}"#);
    assert!(undo.contains("t2"), "{undo}");
    let root = d.store.as_ref().unwrap().snapshot();
    let stats = d.arap.stats();
    assert_eq!((root.undo_len(), root.redo_len()), (0, 1));
    let failure=d.dispatch("eval",&format!(r#"{{"key":"fail","p":"m1@3|rename(\"draft\")|{move_handle}|mesh.arap(\"geodesic\",4,[3],[0,1],[[0.02,0,0]],1)"}}"#));
    assert!(
        failure.contains("rolled_back") && failure.contains("not_converged"),
        "{failure}"
    );
    assert!(Arc::ptr_eq(&root, &d.store.as_ref().unwrap().snapshot()));
    assert_eq!(stats, d.arap.stats());
    assert!(
        d.dispatch("tx", r#"{"key":"redo","action":"redo","head":"t2"}"#)
            .contains("t3")
    );
}

#[test]
#[ignore = "real 144 MiB L3 eviction, L4 failed undo and recovery"]
fn arap_cold_hit_checks_every_page_and_recovers() {
    // Keep the 9215 ballast pages pinned. Only the square's six pages
    // can spill. A separate hot object supplies a successful write prefix.
    let dir = std::env::temp_dir().join(format!("arap-spill-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut ballast = MeshColumns::default();
    for col in &mut ballast.positions {
        col.extend_from_slice(&vec![0.; 3040 * 4096]).unwrap();
    }
    let mut scene = Scene::default();
    let first = scene
        .insert(Object::Mesh(Mesh::new(ballast).unwrap()))
        .unwrap();
    let pins = SceneStore::new(scene.clone(), 1, usize::MAX, metadata).unwrap();
    let second = scene.insert(Object::Mesh(square())).unwrap();
    scene.insert(Object::Mesh(square())).unwrap();
    let store =
        SceneStore::new_with_spill_dir(scene, 1, usize::MAX, metadata, Some(dir.clone())).unwrap();
    let plan = CanonicalPlan {
        tool: "eval".into(),
        parameters: b"hide ballast and square".to_vec(),
        steps: vec![Step::On(first, 1), Step::On(second, 1)],
        options: Options {
            if_rev: Some(1),
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
    };
    let mut tx = store.begin_request("cold", "hide", plan).unwrap();
    for _ in 0..2 {
        tx = tx
            .step(|e| {
                e.set_visible(false);
                Ok(())
            })
            .unwrap();
    }
    assert!(tx.commit(2).committed().is_some());
    store.flush_spills().unwrap();
    assert_eq!(store.cold_stats(), (6, 0));
    let root = store.snapshot();
    let mut d = Dispatcher::new("cold");
    d.store = Some(store);
    let warm = r#"mesh.arap(\"geodesic\",4,[3],[0,1],[[0,0,0]],0)"#;
    let solve = r#"mesh.arap(\"geodesic\",4,[3],[0,1],[[0.01,0,0]],128)"#;
    let initial = d.dispatch("eval", &format!(r#"{{"key":"warm","p":"m2@2|{warm}"}}"#));
    assert!(initial.contains("unchanged"), "{initial}");
    let mut n = 0;
    for file in fs::read_dir(&dir).unwrap() {
        let path = file.unwrap().path();
        let bytes = fs::read(&path).unwrap();
        for code in ["cold_corrupt", "cold_io"] {
            n += 1;
            let stats = d.arap.stats();
            if code == "cold_io" {
                fs::remove_file(&path).unwrap();
            } else {
                fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
            }
            let request = format!(r#"{{"key":"fault{n}","p":"m3@1|move_x(1)|m2@2|{solve}"}}"#);
            let reply = d.dispatch("eval", &request);
            assert_eq!(reply, error_receipt_scene("rolled_back", code, 4));
            let undo = d.dispatch(
                "tx",
                &format!(r#"{{"key":"undo{n}","action":"undo","head":"t2"}}"#),
            );
            assert!(
                undo.contains(code) && undo.contains(r#""source":"cold""#),
                "{undo}"
            );
            assert!(Arc::ptr_eq(&root, &d.store.as_ref().unwrap().snapshot()));
            assert_eq!(d.arap.stats(), stats);
            fs::write(&path, &bytes).unwrap();
            assert_eq!(reply, d.dispatch("eval", &request));
            let retry = d.dispatch(
                "eval",
                &format!(r#"{{"key":"retry{n}","p":"m2@2|{warm}"}}"#),
            );
            assert!(retry.contains(r#""cache_hit":true"#), "{retry}");
        }
    }
    assert_eq!(n, 12);
    let undo = d.dispatch("tx", r#"{"key":"restore","action":"undo","head":"t2"}"#);
    assert!(undo.contains(r#""verified_pages":6"#), "{undo}");
    let retry = d.dispatch("eval", &format!(r#"{{"key":"after","p":"m2@3|{solve}"}}"#));
    assert!(
        retry.contains("committed") && retry.contains(r#""cache_hit":false"#),
        "{retry}"
    );
    println!("L3/L4 6 truncated + 6 missing, undo={undo} next={retry}");
    drop((root, d, pins));
    fs::remove_dir(dir).unwrap();
}
