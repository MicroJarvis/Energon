//! M3-V3 mixed-scene witness. It uses real 1M SH3 rows and a large mesh,
//! then checks that edit, undo, redo and the immediate next frame agree.
use energon_core::{Column, Handle, PAGE_BYTES};
use energon_domain::{
    Axis, Field, GaussianColumns, Gaussians, Mat4, Mesh, MeshColumns, Metadata, Object, Options,
    Root, Scene, SceneStore, Step,
};
use energon_gpu::{Camera, Failure, Headless, HybridRequest, Projection};
use std::time::Instant;

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    })
}

fn frame_hash<T: std::fmt::Debug>(values: &[T]) -> u64 {
    fnv1a(format!("{values:?}").as_bytes())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameSignature {
    pixel: u64,
    owner: u64,
    depth: u64,
}

#[derive(Clone, Copy, Debug)]
struct FrameEvidence {
    revision: u64,
    mesh_rev: u64,
    gaussian_rev: u64,
    mesh_marker: [f32; 3],
    gaussian_marker: [f32; 3],
    signature: FrameSignature,
}

fn frame_signature(frame: &energon_gpu::HybridFrame) -> FrameSignature {
    FrameSignature {
        pixel: fnv1a(&frame.pixels.rgba),
        owner: fnv1a(&frame.owner),
        depth: frame_hash(&frame.depth_m),
    }
}

fn frame_evidence(
    root: &Root<Mesh, Gaussians>,
    mesh: Handle,
    gaussian: Handle,
    request: HybridRequest<'_>,
    frame: &energon_gpu::HybridFrame,
) -> Result<FrameEvidence, String> {
    assert_eq!(
        frame.revision, request.revision,
        "frame revision must match request"
    );
    let state = root.state();
    let mesh_rev = state.metadata(mesh).ok_or("missing mesh metadata")?.rev;
    let gaussian_rev = state
        .metadata(gaussian)
        .ok_or("missing Gaussian metadata")?
        .rev;
    let mesh_marker = match state
        .objects()
        .get(mesh)
        .map_err(|e| format!("mesh: {e:?}"))?
    {
        Object::Mesh(mesh) => mesh
            .position(0)
            .map_err(|e| format!("mesh marker: {e:?}"))?,
        Object::Gaussians(_) => return Err("mesh handle resolved to Gaussian".into()),
    };
    let gaussian_marker = match state
        .objects()
        .get(gaussian)
        .map_err(|e| format!("gaussian: {e:?}"))?
    {
        Object::Gaussians(gaussian) => gaussian
            .center(0)
            .map_err(|e| format!("Gaussian marker: {e:?}"))?,
        Object::Mesh(_) => return Err("Gaussian handle resolved to mesh".into()),
    };
    Ok(FrameEvidence {
        revision: frame.revision,
        mesh_rev,
        gaussian_rev,
        mesh_marker,
        gaussian_marker,
        signature: frame_signature(frame),
    })
}

fn print_frame(label: &str, evidence: FrameEvidence, frame: &energon_gpu::HybridFrame) {
    let breakdown = frame.upload_breakdown;
    assert_eq!(
        breakdown.total(),
        frame.upload_bytes,
        "upload accounting must equal the frame total"
    );
    println!(
        "frame label={label} scene_rev={} mesh_rev={} gaussian_rev={} mesh_marker={:?} gaussian_marker={:?} pixel_hash={:016x} owner_hash={:016x} depth_hash={:016x} upload_bytes={} mesh_vertex_bytes={} mesh_uniform_bytes={} mesh_patch_bytes={} gaussian_input_bytes={} gaussian_parameters_bytes={} gaussian_directory_bytes={} gaussian_reference_bytes={} tile_references={} allocation_exact=true stale=false",
        evidence.revision,
        evidence.mesh_rev,
        evidence.gaussian_rev,
        evidence.mesh_marker,
        evidence.gaussian_marker,
        evidence.signature.pixel,
        evidence.signature.owner,
        evidence.signature.depth,
        frame.upload_bytes,
        breakdown.mesh_vertex_bytes,
        breakdown.mesh_uniform_bytes,
        breakdown.mesh_patch_bytes,
        breakdown.gaussian_input_bytes,
        breakdown.gaussian_parameters_bytes,
        breakdown.gaussian_directory_bytes,
        breakdown.gaussian_reference_bytes,
        frame.tile_references,
    );
}

fn require_changed(
    previous: FrameEvidence,
    current: FrameEvidence,
    label: &str,
) -> Result<(), String> {
    if previous.revision == current.revision {
        return Err(format!("{label}: scene revision did not advance"));
    }
    if previous.mesh_marker == current.mesh_marker
        && previous.gaussian_marker == current.gaussian_marker
        && previous.signature == current.signature
    {
        return Err(format!(
            "{label}: frame payload and marker geometry were reused"
        ));
    }
    if previous.signature == current.signature {
        return Err(format!("{label}: pixel/owner/depth hashes were reused"));
    }
    Ok(())
}

fn require_same_payload(
    expected: FrameEvidence,
    actual: FrameEvidence,
    label: &str,
) -> Result<(), String> {
    if expected.signature != actual.signature {
        return Err(format!("{label}: payload differs from expected state"));
    }
    if expected.mesh_marker != actual.mesh_marker
        || expected.gaussian_marker != actual.gaussian_marker
    {
        return Err(format!(
            "{label}: marker geometry differs from expected state"
        ));
    }
    Ok(())
}

fn mixed_edit(
    store: &SceneStore,
    mesh: Handle,
    gaussian: Handle,
    mesh_rev: u64,
    gaussian_rev: u64,
    mesh_x: f32,
    gaussian_x: f32,
) -> Result<energon_domain::TxId, String> {
    let mut batch = store
        .begin(
            Options {
                if_rev: Some(store.snapshot().state().rev()),
                reserve_bytes: PAGE_BYTES * 2,
                budget_bytes: PAGE_BYTES * 2,
            },
            &[Step::On(mesh, mesh_rev), Step::On(gaussian, gaussian_rev)],
        )
        .map_err(|e| format!("begin mixed edit: {e:?}"))?;
    batch
        .step(|editor| editor.write(Field::Position(Axis::X), 0, mesh_x))
        .map_err(|e| format!("mesh edit: {e:?}"))?;
    batch
        .step(|editor| editor.write(Field::Position(Axis::X), 0, gaussian_x))
        .map_err(|e| format!("Gaussian edit: {e:?}"))?;
    batch
        .commit_with_id()
        .map_err(|e| format!("commit mixed edit: {e:?}"))?
        .1
        .ok_or_else(|| "mixed edit unexpectedly unchanged".into())
}

fn percentile_us(samples: &mut [u128], percentile: usize) -> f64 {
    samples.sort_unstable();
    let index = ((samples.len() * percentile) / 100).min(samples.len() - 1);
    samples[index] as f64 / 1_000.0
}

fn standard_mesh(faces: usize) -> Result<Mesh, String> {
    let vertex_count = faces
        .checked_mul(3)
        .ok_or_else(|| "mesh vertex count overflow".to_owned())?;
    let mut corners = Vec::with_capacity(vertex_count);
    let mut x = Vec::with_capacity(vertex_count);
    let mut y = Vec::with_capacity(vertex_count);
    let mut z = Vec::with_capacity(vertex_count);
    for face in 0..faces {
        let base = u32::try_from(face.checked_mul(3).ok_or("mesh index overflow")?)
            .map_err(|_| "mesh index exceeds u32".to_owned())?;
        corners.extend([base, base + 1, base + 2]);
        if face == 0 {
            x.extend([-0.75, 0.75, 0.0]);
            y.extend([-0.75, -0.75, 0.75]);
            z.extend([-2.0, -2.0, -2.0]);
        } else {
            // Keep every face in the real upload while avoiding a million
            // coplanar rasterization overlaps around the witness triangle.
            x.extend([10.0, 10.5, 10.0]);
            y.extend([10.0, 10.0, 10.5]);
            z.extend([-2.0, -2.0, -2.0]);
        }
    }
    Mesh::new(MeshColumns {
        // The first face is the visible marker in front of the identity
        // camera. The remaining faces retain the full requested face count
        // and upload, but are outside the camera frustum.
        positions: [
            Column::from_slice(&x),
            Column::from_slice(&y),
            Column::from_slice(&z),
        ],
        corner_vertices: Column::from_slice(&corners),
        ..Default::default()
    })
    .map_err(|e| format!("mesh: {e:?}"))
}

fn standard_gaussians(rows: usize) -> Result<Gaussians, String> {
    let mut centers =
        std::array::from_fn(|axis| Column::filled(rows, if axis == 2 { -2.5 } else { 10. }));
    // One visible marker row provides a deterministic frame witness while the
    // remaining 1M rows stay present as the standard SH3 stress population.
    centers[0]
        .set(0, 1.2)
        .map_err(|e| format!("marker x: {e:?}"))?;
    centers[1]
        .set(0, 0.3)
        .map_err(|e| format!("marker y: {e:?}"))?;
    Gaussians::new(
        3,
        GaussianColumns {
            centers,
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
    let mesh = scene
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
    let initial_root = store.snapshot();
    let before = gpu
        .render_hybrid_root(&initial_root, request(0))
        .map_err(|e| format!("before: {e:?}"))?;
    let initial = frame_evidence(&initial_root, mesh, gaussian, request(0), &before)?;
    print_frame("initial", initial, &before);

    // One real transaction edits both asset kinds before the mixed render.
    mixed_edit(&store, mesh, gaussian, 1, 1, -0.25, 1.4)?;
    let first_root = store.snapshot();
    let after = gpu
        .render_hybrid_root(&first_root, request(1))
        .map_err(|e| format!("after: {e:?}"))?;
    let edited = frame_evidence(&first_root, mesh, gaussian, request(1), &after)?;
    print_frame("edited", edited, &after);
    require_changed(initial, edited, "initial->edited")?;

    // Render a second mixed edit before traversing history.
    let second_head = mixed_edit(&store, mesh, gaussian, 2, 2, 0.25, 1.0)?;
    let second_root = store.snapshot();
    let second = gpu
        .render_hybrid_root(&second_root, request(2))
        .map_err(|e| format!("second edit: {e:?}"))?;
    let edited_again = frame_evidence(&second_root, mesh, gaussian, request(2), &second)?;
    print_frame("edited-again", edited_again, &second);
    require_changed(edited, edited_again, "edited->edited-again")?;

    // Injecting the previous readback under the current revision must be
    // rejected by the same transition check used for real frames.
    let stale_control = FrameEvidence {
        revision: edited_again.revision,
        ..edited
    };
    assert!(
        require_changed(edited, stale_control, "stale-control").is_err(),
        "stale frame negative control must be detected"
    );
    println!("stale_negative_control=detected reused_hashes=true");

    let undo_second = store
        .undo(Some(second_head))
        .map_err(|e| format!("undo second: {e:?}"))?;
    let undo_second_root = store.snapshot();
    let undone = gpu
        .render_hybrid_root(&undo_second_root, request(3))
        .map_err(|e| format!("undone: {e:?}"))?;
    let undo_again = frame_evidence(&undo_second_root, mesh, gaussian, request(3), &undone)?;
    print_frame("undo-second", undo_again, &undone);
    require_same_payload(edited, undo_again, "undo-second")?;

    let undo_first = store
        .undo(Some(undo_second.tx_id))
        .map_err(|e| format!("undo first: {e:?}"))?;
    let initial_again_root = store.snapshot();
    let initial_again_frame = gpu
        .render_hybrid_root(&initial_again_root, request(4))
        .map_err(|e| format!("undo first frame: {e:?}"))?;
    let initial_again = frame_evidence(
        &initial_again_root,
        mesh,
        gaussian,
        request(4),
        &initial_again_frame,
    )?;
    print_frame("undo-first", initial_again, &initial_again_frame);
    require_same_payload(initial, initial_again, "undo-first")?;

    let redo_first = store
        .redo(Some(undo_first.tx_id))
        .map_err(|e| format!("redo first: {e:?}"))?;
    let redo_first_root = store.snapshot();
    let redone_first_frame = gpu
        .render_hybrid_root(&redo_first_root, request(5))
        .map_err(|e| format!("redo first frame: {e:?}"))?;
    let redone_first = frame_evidence(
        &redo_first_root,
        mesh,
        gaussian,
        request(5),
        &redone_first_frame,
    )?;
    print_frame("redo-first", redone_first, &redone_first_frame);
    require_same_payload(edited, redone_first, "redo-first")?;

    let redo_second = store
        .redo(Some(redo_first.tx_id))
        .map_err(|e| format!("redo second: {e:?}"))?;
    let redone_root = store.snapshot();
    let redone = gpu
        .render_hybrid_root(&redone_root, request(6))
        .map_err(|e| format!("redone: {e:?}"))?;
    let redone_again = frame_evidence(&redone_root, mesh, gaussian, request(6), &redone)?;
    print_frame("redo-second", redone_again, &redone);
    require_same_payload(edited_again, redone_again, "redo-second")?;
    let repeat = gpu
        .render_hybrid_root(&redone_root, request(6))
        .map_err(|e| format!("repeat: {e:?}"))?;
    let repeat_evidence = frame_evidence(&redone_root, mesh, gaussian, request(6), &repeat)?;
    print_frame("redo-repeat", repeat_evidence, &repeat);
    require_same_payload(redone_again, repeat_evidence, "redo-repeat")?;
    match gpu.render_hybrid_root(&initial_root, request(1)) {
        Err(Failure::StaleRev) => {}
        Err(error) => return Err(format!("stale revision control returned {error:?}")),
        Ok(_) => return Err("stale revision control was not rejected".into()),
    }
    println!("stale_revision_negative_control=detected");
    let all_frames = [
        before.upload_bytes,
        after.upload_bytes,
        second.upload_bytes,
        undone.upload_bytes,
        initial_again_frame.upload_bytes,
        redone_first_frame.upload_bytes,
        redone.upload_bytes,
        repeat.upload_bytes,
    ];
    let peak_upload = all_frames.iter().copied().max().unwrap_or(0);
    let fixed_upload =
        before.upload_breakdown.total() - before.upload_breakdown.gaussian_reference_bytes;
    assert!(
        all_frames.iter().all(|&bytes| bytes >= fixed_upload),
        "dynamic references cannot reduce the fixed upload"
    );
    let peak_reference_bytes = [
        before.upload_breakdown.gaussian_reference_bytes,
        after.upload_breakdown.gaussian_reference_bytes,
        second.upload_breakdown.gaussian_reference_bytes,
        undone.upload_breakdown.gaussian_reference_bytes,
        initial_again_frame
            .upload_breakdown
            .gaussian_reference_bytes,
        redone_first_frame.upload_breakdown.gaussian_reference_bytes,
        redone.upload_breakdown.gaussian_reference_bytes,
        repeat.upload_breakdown.gaussian_reference_bytes,
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    assert_eq!(peak_upload, fixed_upload + peak_reference_bytes);
    println!(
        "standard_faces={faces} gaussian_rows={rows} adapter={} before_upload={} after_upload={} gpu_fixed_upload={} gpu_peak_reference_bytes={} gpu_peak_upload={} zero_stale_frames=8 repeat_equal=true allocation_exact=true sequence=initial,edited,edited-again,undo-second,undo-first,redo-first,redo-second,redo-repeat undo_tx={} redo_tx={} usage={:?}",
        gpu.adapter_name(),
        before.upload_bytes,
        after.upload_bytes,
        fixed_upload,
        peak_reference_bytes,
        peak_upload,
        undo_first.tx_id,
        redo_second.tx_id,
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
