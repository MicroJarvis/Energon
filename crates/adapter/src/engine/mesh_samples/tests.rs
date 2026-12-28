use super::*;
use energon_domain::{
    MeshColumns, Metadata, Options, Scene, SceneStore, Step,
    selection::{Domain, SelectionIndex},
};
use std::{fs, sync::Arc};

fn ok<T, E: std::fmt::Debug>(r: Result<T, E>) -> Result<T, String> {
    r.map_err(|e| format!("{e:?}"))
}
fn metadata(id: &str) -> Metadata {
    Metadata {
        name: id.into(),
        rev: 1,
    }
}
fn triangle() -> Result<Mesh, String> {
    let mut m = MeshColumns::default();
    for (col, data) in m
        .positions
        .iter_mut()
        .zip([[0., 1., 0.], [0., 0., 1.], [0.; 3]])
    {
        ok(col.extend_from_slice(&data))?;
    }
    ok(m.corner_vertices.extend_from_slice(&[0, 1, 2]))?;
    ok(Mesh::new(m))
}

#[test]
fn failed_draft_preserves_root_stamp_history_and_selection_counter() -> Result<(), String> {
    let mut d = Dispatcher::new("r5");
    let mut scene = Scene::default();
    let mesh = triangle()?;
    d.mesh_baselines.insert("m1".into(), mesh.clone());
    let id = ok(scene.insert(Object::Mesh(mesh)))?;
    d.store = Some(ok(SceneStore::new(scene, 0, usize::MAX, metadata))?);
    let snapshot = |d: &Dispatcher| d.store.as_ref().map(SceneStore::snapshot).ok_or("no store");
    let binding = |r: &SceneRoot| {
        ok(SelectionIndex::new(r.state().objects(), id, Domain::Vertex)).map(|i| i.binding())
    };
    for i in 1..=2 {
        let r = d.dispatch(
            "eval",
            &format!(r#"{{"key":"edit{i}","p":"m1@{i}|move_x(1)"}}"#),
        );
        assert!(r.contains("committed"), "{r}");
    }
    let undo = d.dispatch("tx", r#"{"key":"undo","action":"undo","head":"t2"}"#);
    assert!(undo.contains("t3"), "{undo}");
    let root = snapshot(&d)?;
    let stamp = binding(&root)?;
    assert_eq!(
        (root.state().rev(), root.undo_len(), root.redo_len()),
        (3, 1, 1)
    );
    for (metric, code) in [
        ("wall_min_m", "undefined_metric"),
        ("hausdorff_max", "indeterminate"),
        ("deviation_max", "assert_failed"),
    ] {
        let r=d.dispatch("eval",&format!(r#"{{"key":"{metric}","p":[{{"op":"on","args":["m1",4]}},{{"op":"select","args":["vertex","x>=0m"]}},{{"op":"move_x","args":["selection",3]}},{{"op":"assert","args":["{metric}","<=",0]}}]}}"#));
        assert_eq!(r, super::super::error_receipt_scene("rolled_back", code, 4));
        let after = snapshot(&d)?;
        assert!(Arc::ptr_eq(&root, &after));
        assert_eq!(binding(&after)?, stamp);
        assert_eq!(d.next_selection, 1);
        assert!(d.selections.is_empty());
    }
    let redo = d.dispatch("tx", r#"{"key":"redo","action":"redo","head":"t3"}"#);
    assert!(redo.contains("t4"), "{redo}");
    Ok(())
}

#[test]
#[ignore = "real 144 MiB trigger, both endpoints and transaction guards"]
fn cold_pages_reach_inspect_and_guards() -> Result<(), String> {
    // Pin 3*3040 position pages + 95 mask pages. Only the six pages of
    // the second mesh are eligible for eviction when both are hidden.
    let dir = std::env::temp_dir().join(format!("r5-spill-{}", std::process::id()));
    ok(fs::create_dir(&dir))?;
    let mut ballast = MeshColumns::default();
    for col in &mut ballast.positions {
        ok(col.extend_from_slice(&vec![0.; 3040 * 4096]))?;
    }
    let mut scene = Scene::default();
    let first = ok(scene.insert(Object::Mesh(ok(Mesh::new(ballast))?)))?;
    let pins = ok(SceneStore::new(scene.clone(), 1, usize::MAX, metadata))?;
    let cold = triangle()?;
    let second = ok(scene.insert(Object::Mesh(cold.clone())))?;
    let third = ok(scene.insert(Object::Mesh(triangle()?)))?;
    let store = ok(SceneStore::new_with_spill_dir(
        scene,
        1,
        usize::MAX,
        metadata,
        Some(dir.clone()),
    ))?;
    let mut tx = ok(store.begin(
        Options {
            if_rev: None,
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
        &[Step::On(first, 1), Step::On(second, 1)],
    ))?;
    for _ in 0..2 {
        ok(tx.step(|e| {
            e.set_visible(false);
            Ok(())
        }))?;
    }
    ok(tx.commit())?;
    ok(store.flush_spills())?;
    assert_eq!(store.cold_stats(), (6, 0));
    let root = store.snapshot();
    assert_eq!(ok(root.state().objects().short_id(third))?, "m3");
    let mut d = Dispatcher::new("cold");
    d.store = Some(store);
    d.mesh_baselines.insert("m3".into(), cold.clone());
    d.mesh_baselines.insert("m2".into(), triangle()?);
    let mut cases = 0;
    for entry in ok(fs::read_dir(&dir))? {
        let path = ok(entry)?.path();
        let bytes = ok(fs::read(&path))?;
        for code in ["cold_corrupt", "cold_io"] {
            if code == "cold_io" {
                ok(fs::remove_file(&path))?;
            } else {
                ok(fs::write(&path, &bytes[..bytes.len() - 1]))?;
            }
            cases += 1;
            for args in [
                r#"{"topic":"mesh.wall","id":"m2"}"#,
                r#"{"topic":"mesh.distance","id":"m2","q":{"reference":"m3"}}"#,
                r#"{"topic":"mesh.distance","id":"m3","q":{"reference":"m2"}}"#,
                r#"{"topic":"mesh.distance","id":"m3"}"#,
                r#"{"topic":"mesh.health","id":"m3"}"#,
            ] {
                assert_eq!(d.dispatch("inspect", args), error_receipt(code, 1));
            }
            for (id, rev, name) in [
                ("m2", 2, "wall_min_m"),
                ("m2", 2, "deviation_max"),
                ("m2", 2, "hausdorff_max"),
                ("m3", 1, "hausdorff_max"),
                ("m3", 1, "deviation_max"),
            ] {
                let args = format!(
                    r#"{{"key":"{cases}-{id}-{name}","p":[{{"op":"on","args":["{id}",{rev}]}},{{"op":"assert","args":["{name}","<=",5]}}]}}"#
                );
                assert_eq!(d.dispatch("eval", &args), error_receipt(code, 2));
            }
            for metric in ["deviation_max", "hausdorff_max"] {
                let staged = format!(
                    r#"{{"key":"staged-{cases}-{metric}","p":[{{"op":"on","args":["m3",1]}},{{"op":"move_x","args":[1]}},{{"op":"assert","args":["{metric}","<=",10]}}]}}"#
                );
                assert_eq!(
                    d.dispatch("eval", &staged),
                    super::super::error_receipt_scene("rolled_back", code, 3)
                );
            }
            let after = d.store.as_ref().ok_or("no store")?.snapshot();
            assert!(Arc::ptr_eq(&after, &root));
            ok(fs::write(&path, &bytes))?;
        }
    }
    assert_eq!(cases, 12);
    drop((root, d, cold, pins));
    ok(fs::remove_dir(dir))
}

#[test]
fn absent_baseline_and_different_diagonals_reach_generic_comparison() -> Result<(), String> {
    let read = |faces: &str| {
        ok(energon_domain::read_mesh_obj_bytes(
            format!("v 0 0 0\nv 2 0 0\nv 2 2 2\nv 0 2 0\n{faces}").as_bytes(),
            &energon_domain::SourceTransform::identity(),
        ))
    };
    let mut scene = Scene::default();
    ok(scene.insert(Object::Mesh(read("f 1 2 4\nf 2 3 4\n")?)))?;
    let mut d = Dispatcher::new("diagonals");
    d.store = Some(ok(SceneStore::new(scene, 0, usize::MAX, metadata))?);
    let health = r#"{"topic":"mesh.health","id":"m1"}"#;
    let h = d.dispatch("inspect", health);
    assert!(
        h.contains(
            r#""quality":"unchecked","value":null,"witness":"none","reason":"missing_baseline""#
        ),
        "{h}"
    );
    let request =
        |key| format!(r#"{{"key":"{key}","p":"m1@1|assert(\"deviation_max\",\"<=\",0)"}}"#);
    assert_eq!(
        d.dispatch("eval", &request("absent")),
        error_receipt("unsupported", 2)
    );
    d.mesh_baselines
        .insert("m1".into(), read("f 1 2 3\nf 1 3 4\n")?);
    let h = d.dispatch("inspect", health);
    assert!(
        h.contains(r#""bounds":[0,6],"witness":"axis_extrema_cross_box_l1_v1""#),
        "{h}"
    );
    assert_eq!(
        d.dispatch("eval", &request("changed")),
        error_receipt("indeterminate", 2)
    );
    Ok(())
}
