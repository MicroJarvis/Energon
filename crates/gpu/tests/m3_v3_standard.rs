//! M3-V3 mixed-scene witness. It uses real 1M SH3 rows and a large mesh,
//! then checks that edit, undo, redo and the immediate next frame agree.
use energon_core::{Column, PAGE_BYTES};
use energon_domain::{
    Axis, Field, GaussianColumns, Gaussians, Mat4, Mesh, MeshColumns, Metadata, Object, Options,
    Scene, SceneStore, Step,
};
use energon_gpu::{Camera, Headless, HybridRequest, Projection};

fn standard_mesh(faces: usize) -> Result<Mesh, String> {
    let corners: Vec<u32> = (0..faces).flat_map(|_| [0, 1, 2]).collect();
    Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[0., 0., 0., 1.]),
            Column::from_slice(&[0., 1., 0., 0.]),
            Column::from_slice(&[0., 0., 1., 0.]),
        ],
        corner_vertices: Column::from_slice(&corners),
        ..Default::default()
    })
    .map_err(|e| format!("mesh: {e:?}"))
}

fn standard_gaussians(rows: usize) -> Result<Gaussians, String> {
    Gaussians::new(
        3,
        GaussianColumns {
            centers: std::array::from_fn(|_| Column::filled(rows, 0.)),
            log_scales: std::array::from_fn(|_| Column::filled(rows, -3.)),
            rotations_wxyz: std::array::from_fn(|i| Column::filled(rows, (i == 0) as u8 as f32)),
            opacity_logits: Column::filled(rows, -2.),
            sh_dc: std::array::from_fn(|_| Column::filled(rows, 0.)),
            sh_rest: (0..45).map(|_| Column::filled(rows, 0.)).collect(),
        },
    )
    .map_err(|e| format!("gaussian: {e:?}"))
}

#[test]
#[ignore = "requires Apple Metal or Vulkan hardware"]
fn standard_mixed_scene_memory_and_frame_consistency() -> Result<(), String> {
    let faces = std::env::var("M3_STANDARD_FACES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(500_000);
    let rows = std::env::var("M3_STANDARD_GAUSSIANS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000_000);
    let mut scene = Scene::default();
    scene
        .insert(Object::Mesh(standard_mesh(faces)?))
        .map_err(|e| format!("{e:?}"))?;
    let gaussian = scene
        .insert(Object::Gaussians(standard_gaussians(rows)?))
        .map_err(|e| format!("{e:?}"))?;
    let store = SceneStore::new(scene, 0, 2 << 30, |name| Metadata {
        name: name.into(),
        rev: 1,
    })
    .map_err(|e| format!("store: {e:?}"))?;
    let mut gpu = Headless::open().map_err(|e| format!("gpu: {e:?}"))?;
    let camera = Camera {
        world_to_view: Mat4::IDENTITY,
        projection: Projection::Orthographic { height_m: 4. },
        near_m: 0.1,
        far_m: 100.,
        width: 384,
        height: 384,
    };
    let request = |revision| HybridRequest {
        revision,
        mesh: "m1",
        gaussian: "g1",
        camera,
        upload_budget: 2 << 30,
        max_tile_references: 8 << 20,
    };
    let before = gpu
        .render_hybrid_root(&store.snapshot(), request(0))
        .map_err(|e| format!("before: {e:?}"))?;
    let mut batch = store
        .begin(
            Options {
                if_rev: Some(0),
                reserve_bytes: PAGE_BYTES,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(gaussian, 1)],
        )
        .map_err(|e| format!("begin: {e:?}"))?;
    batch
        .step(|editor| {
            let x = editor.read(Field::Position(Axis::X), 0)?;
            editor.write(Field::Position(Axis::X), 0, x + 0.01)
        })
        .map_err(|e| format!("step: {e:?}"))?;
    let committed = batch
        .commit_with_id()
        .map_err(|e| format!("commit: {e:?}"))?;
    let head = committed.1.ok_or("missing commit head")?;
    let after = gpu
        .render_hybrid_root(&store.snapshot(), request(1))
        .map_err(|e| format!("after: {e:?}"))?;
    let undo = store.undo(Some(head)).map_err(|e| format!("undo: {e:?}"))?;
    let undone = gpu
        .render_hybrid_root(&store.snapshot(), request(2))
        .map_err(|e| format!("undone: {e:?}"))?;
    let redo = store
        .redo(Some(undo.tx_id))
        .map_err(|e| format!("redo: {e:?}"))?;
    let redone = gpu
        .render_hybrid_root(&store.snapshot(), request(3))
        .map_err(|e| format!("redone: {e:?}"))?;
    if before.pixels != undone.pixels
        || before.owner != undone.owner
        || before.depth_m != undone.depth_m
    {
        return Err("undo frame differs from initial frame".into());
    }
    if after.pixels != redone.pixels
        || after.owner != redone.owner
        || after.depth_m != redone.depth_m
    {
        return Err("redo frame differs from edited frame".into());
    }
    println!(
        "standard_faces={faces} gaussian_rows={rows} adapter={} before_upload={} after_upload={} undo_tx={} redo_tx={} usage={:?}",
        gpu.adapter_name(),
        before.upload_bytes,
        after.upload_bytes,
        undo.tx_id,
        redo.tx_id,
        store.usage()
    );
    Ok(())
}
