//! M3-V3 mixed-scene witness. It uses real 1M SH3 rows and a large mesh,
//! then checks that edit, undo, redo and the immediate next frame agree.
use energon_core::{Column, PAGE_BYTES};
use energon_domain::{
    Axis, Field, GaussianColumns, Gaussians, Mat4, Mesh, MeshColumns, Metadata, Object, Options,
    Scene, SceneStore, Step,
};
use energon_gpu::{Camera, Headless, HybridRequest, Projection};
use std::time::Instant;

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    })
}

fn frame_hash<T: std::fmt::Debug>(values: &[T]) -> u64 {
    fnv1a(format!("{values:?}").as_bytes())
}

fn print_frame(label: &str, request: HybridRequest<'_>, frame: &energon_gpu::HybridFrame) {
    assert_eq!(
        frame.revision, request.revision,
        "frame revision must match request"
    );
    println!(
        "frame label={label} scene_rev={} pixel_hash={:016x} owner_hash={:016x} depth_hash={:016x} upload_bytes={} stale=false",
        frame.revision,
        fnv1a(&frame.pixels.rgba),
        fnv1a(&frame.owner),
        frame_hash(&frame.depth_m),
        frame.upload_bytes,
    );
}

fn percentile_us(samples: &mut [u128], percentile: usize) -> f64 {
    samples.sort_unstable();
    let index = ((samples.len() * percentile) / 100).min(samples.len() - 1);
    samples[index] as f64 / 1_000.0
}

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
    print_frame("initial", request(0), &before);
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
    print_frame("edited", request(1), &after);
    let undo = store.undo(Some(head)).map_err(|e| format!("undo: {e:?}"))?;
    let undone = gpu
        .render_hybrid_root(&store.snapshot(), request(2))
        .map_err(|e| format!("undone: {e:?}"))?;
    print_frame("undo", request(2), &undone);
    let redo = store
        .redo(Some(undo.tx_id))
        .map_err(|e| format!("redo: {e:?}"))?;
    let redone = gpu
        .render_hybrid_root(&store.snapshot(), request(3))
        .map_err(|e| format!("redone: {e:?}"))?;
    print_frame("redo", request(3), &redone);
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
    let repeat = gpu
        .render_hybrid_root(&store.snapshot(), request(3))
        .map_err(|e| format!("repeat: {e:?}"))?;
    print_frame("redo-repeat", request(3), &repeat);
    if repeat.pixels != redone.pixels
        || repeat.owner != redone.owner
        || repeat.depth_m != redone.depth_m
    {
        return Err("repeat frame differs from redo frame".into());
    }
    let peak_upload = [
        before.upload_bytes,
        after.upload_bytes,
        undone.upload_bytes,
        redone.upload_bytes,
        repeat.upload_bytes,
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    println!(
        "standard_faces={faces} gaussian_rows={rows} adapter={} before_upload={} after_upload={} gpu_peak_upload={} zero_stale_frames=5 repeat_equal=true undo_tx={} redo_tx={} usage={:?}",
        gpu.adapter_name(),
        before.upload_bytes,
        after.upload_bytes,
        peak_upload,
        undo.tx_id,
        redo.tx_id,
        store.usage()
    );

    let r6_samples = std::env::var("M3_R6_SAMPLES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    if r6_samples > 0 {
        let mut r6_scene = Scene::default();
        r6_scene
            .insert(Object::Mesh(standard_mesh(1_024)?))
            .map_err(|e| format!("r6 mesh: {e:?}"))?;
        r6_scene
            .insert(Object::Gaussians(standard_gaussians(4_096)?))
            .map_err(|e| format!("r6 gaussian: {e:?}"))?;
        let r6_store = SceneStore::new(r6_scene, 0, 256 << 20, |name| Metadata {
            name: name.into(),
            rev: 1,
        })
        .map_err(|e| format!("r6 store: {e:?}"))?;
        for (projection_name, projection) in [
            ("orthographic", Projection::Orthographic { height_m: 6. }),
            (
                "perspective",
                Projection::Perspective { fov_y_radians: 1.3 },
            ),
        ] {
            let r6_request = HybridRequest {
                revision: 0,
                mesh: "m1",
                gaussian: "g1",
                camera: Camera {
                    world_to_view: Mat4::IDENTITY,
                    projection,
                    near_m: 0.1,
                    far_m: 100.,
                    width: 384,
                    height: 384,
                },
                upload_budget: 256 << 20,
                max_tile_references: 1 << 20,
            };
            let mut timings = Vec::with_capacity(r6_samples);
            for _ in 0..r6_samples {
                let started = Instant::now();
                gpu.render_hybrid_root(&r6_store.snapshot(), r6_request)
                    .map_err(|e| format!("r6 {projection_name}: {e:?}"))?;
                timings.push(started.elapsed().as_nanos());
            }
            let p50 = percentile_us(&mut timings, 50);
            let p95 = percentile_us(&mut timings, 95);
            let max = timings.iter().copied().max().unwrap_or(0) as f64 / 1_000.;
            println!(
                "r6_projection={projection_name} tile=384 samples={r6_samples} cpu_preprocess_upper_bound_us_p50={p50:.3} cpu_preprocess_upper_bound_us_p95={p95:.3} cpu_preprocess_upper_bound_us_max={max:.3}"
            );
        }
    }
    Ok(())
}
