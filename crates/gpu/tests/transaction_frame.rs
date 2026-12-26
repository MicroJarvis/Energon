//! M0.1 kernel fixture: the GPU must only observe published mixed-asset roots.
use energon_core::{
    Axis, Column, PAGE_BYTES,
    idempotency::{CanonicalPlan, Interrupt, Status},
    transaction::{
        Direction::{Redo, Undo},
        Fault, Metadata, Options, Step,
    },
};
use energon_domain::{
    Field, GaussianColumns, Gaussians, Mesh, MeshColumns, Object, Scene, SceneStore,
};
use energon_gpu::{Failure, Headless};
use std::sync::Arc;

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn mixed_asset_rollback_retry_and_history_are_frame_consistent() {
    // Place each point 0.00625 units before a pixel boundary.
    let one = |x| Column::filled(1, x);
    let mesh = Mesh::new(MeshColumns {
        positions: [one(-0.475), one(1. / 64.), one(0.5)],
        ..Default::default()
    })
    .unwrap();
    let cloud = Gaussians::new(
        0,
        GaussianColumns {
            centers: [one(0.525), one(1. / 64.), one(0.5)],
            log_scales: std::array::from_fn(|_| one(-2.)),
            rotations_wxyz: [one(1.), one(0.), one(0.), one(0.)],
            opacity_logits: one(1.),
            sh_dc: std::array::from_fn(|_| one(0.)),
            ..Default::default()
        },
    )
    .unwrap();
    let mut scene = Scene::default();
    let m = scene.insert(Object::Mesh(mesh)).unwrap();
    let g = scene.insert(Object::Gaussians(cloud)).unwrap();
    let store = SceneStore::new(scene, 9, 32 * PAGE_BYTES, |name| Metadata {
        name: name.into(),
        rev: 0,
    })
    .unwrap();
    let mut gpu = Headless::open().unwrap();
    let initial = store.snapshot();
    let before = gpu.render_root(&initial, 9, 32).unwrap();
    let usage = store.usage();
    let delta = 0.01_f32;
    let plan = |limit: f32| CanonicalPlan {
        tool: "eval".into(),
        parameters: format!("move_x({delta}),assert_displacement({limit})").into_bytes(),
        steps: vec![Step::On(m, 0), Step::On(g, 0), Step::Action],
        options: Options {
            if_rev: Some(9),
            reserve_bytes: 2 * PAGE_BYTES,
            budget_bytes: 2 * PAGE_BYTES,
        },
    };
    let stage = |key: &str, limit: f32| {
        let mut batch = store.begin_request("u", key, plan(limit)).unwrap();
        for _ in 0..2 {
            batch = batch
                .step(|e| {
                    let field = Field::Position(Axis::X);
                    let x = e.read(field, 0)?;
                    e.write(field, 0, x + delta)
                })
                .unwrap();
        }
        batch.step(|_| {
            if delta > limit {
                Err(Fault::AssertFailed)
            } else {
                Ok(())
            }
        })
    };
    assert_eq!(
        stage("fail", 0.005).err().unwrap().fault,
        Fault::AssertFailed
    );
    assert_eq!(
        store.receipt("u", "fail").unwrap().scene(),
        Some("rolled_back")
    );
    assert_eq!(store.usage(), usage);
    assert!(Arc::ptr_eq(&initial, &store.snapshot()));
    let staged = stage("move", 0.02).unwrap();
    assert_eq!(
        gpu.render_root(&store.snapshot(), 9, 32).unwrap().rgba,
        before.rgba
    );
    let committed = staged.commit(2);
    let head = committed.committed().unwrap().tx_id;
    let after = store.snapshot();
    assert_eq!(after.tx_id(), Some(head));
    assert_eq!(
        gpu.render_root(&after, 9, 32).unwrap_err(),
        Failure::StaleRev
    );
    let moved = gpu.render_root(&after, 10, 32).unwrap();
    for (x, rgb) in [(16, [255, 0, 0, 255]), (48, [0, 255, 0, 255])] {
        let index = (31 * 64 + x) * 4;
        assert_eq!(before.rgba[index..index + 4], rgb);
        assert_eq!(moved.rgba[index..index + 4], [0, 0, 0, 255]);
        assert_eq!(moved.rgba[index + 4..index + 8], rgb);
    }
    let timeout = store.interrupt("u", "move", Interrupt::Timeout).unwrap();
    assert!(matches!(timeout, Status::TimedOutAfterCommit(_)));
    let undo = store.tx_request("u", "undo", Undo, head);
    assert_eq!(
        store.begin_request("u", "move", plan(0.02)).err(),
        Some(timeout)
    );
    assert_eq!(
        gpu.render_root(&store.snapshot(), 11, 32).unwrap().rgba,
        before.rgba
    );
    let redo = store.tx_request("u", "redo", Redo, undo.committed().unwrap().tx_id);
    assert_eq!(redo.committed().unwrap().rev, 12);
    assert_eq!(
        gpu.render_root(&store.snapshot(), 12, 32).unwrap().rgba,
        moved.rgba
    );
    assert_eq!(gpu.render_root(&initial, 9, 32).unwrap().rgba, before.rgba);
    assert_eq!(
        (store.snapshot().undo_len(), store.snapshot().redo_len()),
        (1, 0)
    );
}
