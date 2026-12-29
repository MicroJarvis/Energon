//! Keep the offline CPU check separate from the hardware probe.

mod diagnostic;
use energon_domain::{DisplayColumns, DisplaySnapshot};
use std::{env, fs, path::Path, process::ExitCode};

fn upload_size(snapshot: &DisplaySnapshot<'_>, revision: u64) -> Option<usize> {
    let columns = snapshot.read_at(revision)?;
    size_of_val(columns.mesh_positions).checked_add(size_of_val(columns.gs_centers))
}

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let flag = args.next();
    if matches!(
        flag.as_ref().and_then(|s| s.to_str()),
        Some("--render-mesh" | "--render-gaussians")
    ) {
        let args = args.collect::<Vec<_>>();
        return match render_single(
            &args,
            flag.as_deref() == Some("--render-gaussians".as_ref()),
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err((code, detail)) => {
                println!(r#"{{"ok":false,"code":{code:?},"detail":{detail:?}}}"#);
                ExitCode::FAILURE
            }
        };
    }
    if env::args_os().nth(1).as_deref() == Some("--render-diagnostic".as_ref()) {
        return match diagnostic::run(&env::args_os().skip(2).collect::<Vec<_>>()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(code) => {
                println!(r#"{{"ok":false,"code":{code:?}}}"#);
                ExitCode::FAILURE
            }
        };
    }
    if env::args_os().nth(1).as_deref() == Some("--render-four-view".as_ref()) {
        let args = env::args_os().skip(2).collect::<Vec<_>>();
        return match render_four_view_process(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err((code, detail)) => {
                println!(r#"{{"ok":false,"code":{code:?},"detail":{detail:?}}}"#);
                ExitCode::FAILURE
            }
        };
    }
    if env::args_os().skip(1).eq(["--gpu-check"]) {
        return match gpu_check() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("GPU check failed {e:?}");
                ExitCode::FAILURE
            }
        };
    }
    if !env::args_os().skip(1).eq(["--self-check"]) {
        eprintln!("Usage: energon-gpu --self-check | --gpu-check");
        return ExitCode::FAILURE;
    }

    let columns = DisplayColumns {
        mesh_positions: &[[0.0; 3]; 3],
        gs_centers: &[[1.0; 3]],
    };
    let snapshot = DisplaySnapshot::new(1, columns);
    let Some(bytes) = upload_size(&snapshot, 1) else {
        return ExitCode::FAILURE;
    };
    println!("rev=1 upload_bytes={bytes} device=uninitialized");
    ExitCode::SUCCESS
}

fn mask_stats(mask: impl Iterator<Item = bool>) -> ([usize; 5], [usize; 2]) {
    use energon_gpu::four_view::TILE;
    let mut rect = [TILE, TILE, 0, 0, 0];
    let mut moments = [0, 0];
    for (i, hit) in mask.enumerate() {
        if hit {
            let (x, y) = (i % TILE, i / TILE);
            rect[0] = rect[0].min(x);
            rect[1] = rect[1].min(y);
            rect[2] = rect[2].max(x + 1);
            rect[3] = rect[3].max(y + 1);
            rect[4] += 1;
            moments[0] += x;
            moments[1] += y;
        }
    }
    (rect, moments)
}

fn render_four_view_process(args: &[std::ffi::OsString]) -> Result<(), (&'static str, String)> {
    if args.len() != 9 {
        return Err((
            "bad_args",
            "expected mesh gaussian scene_rev views start end mode mesh_rev gs_rev".into(),
        ));
    }
    let mesh_path = Path::new(&args[0]);
    let gaussian_path = Path::new(&args[1]);
    let scene_rev = args[2]
        .to_str()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| ("bad_args", "invalid scene revision".into()))?;
    let views = args[3]
        .to_str()
        .ok_or_else(|| ("bad_args", "invalid view list".into()))?
        .split(',')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if views != energon_gpu::four_view::PRESETS {
        return Err(("bad_args", "expected frozen four-view order".into()));
    }
    let mode = args[6].to_str().unwrap_or_default();
    let mesh_mode = mode
        .parse::<energon_gpu::MeshMode>()
        .map_err(|e| (e.code(), format!("{e:?}")))?;
    let revision = |index: usize| {
        args[index]
            .to_str()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .ok_or_else(|| ("bad_args", "invalid pin".to_owned()))
    };
    let mesh_rev = revision(7)?;
    let gs_rev = revision(8)?;
    let start = args[4]
        .to_str()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| ("bad_args", "invalid selection start".into()))?;
    let end = args[5]
        .to_str()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| ("bad_args", "invalid selection end".into()))?;
    let mesh_bytes = fs::read(mesh_path).map_err(|e| ("io_failed", e.to_string()))?;
    let gaussian_bytes = fs::read(gaussian_path).map_err(|e| ("io_failed", e.to_string()))?;
    let mesh = energon_domain::read_mesh_ply_bytes(
        &mesh_bytes,
        &energon_domain::SourceTransform::identity(),
    )
    .map_err(|e| ("bad_args", format!("mesh decode: {e:?}")))?;
    let document = energon_domain::read_gaussian_ply_bytes(
        &gaussian_bytes,
        &energon_domain::GaussianPlyImportOptions::default(),
    )
    .map_err(|e| ("bad_args", format!("gaussian decode: {e:?}")))?;
    let mut scene = energon_domain::Scene::default();
    let mesh_handle = scene
        .insert(energon_domain::Object::Mesh(mesh))
        .map_err(|e| ("bad_args", format!("mesh insert: {e:?}")))?;
    let gaussian_handle = scene
        .insert(energon_domain::Object::Gaussians(document.gaussians))
        .map_err(|e| ("bad_args", format!("gaussian insert: {e:?}")))?;
    let store = energon_domain::SceneStore::new(scene, scene_rev, usize::MAX, |id| {
        energon_domain::Metadata {
            name: id.to_owned(),
            rev: if id == "m1" { mesh_rev } else { gs_rev },
        }
    })
    .map_err(|e| ("bad_args", format!("store: {e:?}")))?;
    let root = store.snapshot();
    let energon_domain::Object::Gaussians(gs) =
        root.state().objects().get(gaussian_handle).unwrap()
    else {
        return Err(("bad_args", "gaussian handle mismatch".into()));
    };
    let end = end.min(gs.columns().opacity_logits.len() as u32);
    if start >= end {
        return Err(("bad_args", "empty gaussian selection".into()));
    }
    let selection = energon_domain::selection::SelectionIndex::at(
        &root,
        gaussian_handle,
        energon_domain::selection::Domain::Gaussian,
    )
    .map_err(|e| ("bad_args", format!("selection: {e:?}")))?
    .explicit(start..end)
    .map_err(|e| ("bad_args", format!("selection: {e:?}")))?;
    let mut gpu = energon_gpu::Headless::open().map_err(|e| (e.code(), format!("{e:?}")))?;
    let cameras = energon_gpu::four_view::x02_cameras();
    let mut views_helper =
        energon_gpu::four_view::Views::new(&store).map_err(|e| (e.code(), format!("{e:?}")))?;
    let frame = views_helper
        .render_mode(
            &mut gpu,
            energon_gpu::four_view::Request {
                scene_rev,
                mesh: mesh_handle,
                mesh_rev,
                selection: &selection,
                cameras,
            },
            energon_gpu::four_view::Limits {
                upload_bytes: 256 * 1024 * 1024,
                tile_references: 16 * 1024 * 1024,
            },
            mesh_mode,
        )
        .map_err(|e| (e.code(), format!("{e:?}")))?;
    let output = Path::new(&args[0]).with_file_name("render.png");
    let encoded_bytes =
        energon_gpu::four_view::write_png(&output, &frame.rgba, &frame.manifest.to_json())
            .map_err(|e| ("io_failed", e.to_string()))?;
    let reopened = fs::read(&output).map_err(|e| ("io_failed", e.to_string()))?;
    if reopened != encoded_bytes {
        return Err((
            "roundtrip_mismatch",
            "PNG reopen differed from published bytes".into(),
        ));
    }
    let mesh_upload: u64 = frame
        .layers
        .iter()
        .map(|layer| layer.mesh.upload_bytes)
        .sum();
    let gaussian_upload: u64 = frame
        .layers
        .iter()
        .map(|layer| layer.gaussians.upload_bytes)
        .sum();
    // A bounding rectangle plus cardinality proves exact coverage of a solid
    // rectangular mask. Leave all label comparisons to the independent client.
    let marker = energon_domain::selection::SelectionIndex::at(
        &root,
        gaussian_handle,
        energon_domain::selection::Domain::Gaussian,
    )
    .and_then(|index| index.explicit([start]))
    .map_err(|e| ("bad_args", format!("marker: {e:?}")))?;
    let mut layers = Vec::new();
    let mut marker_upload = 0;
    for (layer, camera) in frame.layers.iter().zip(cameras) {
        let single = gpu
            .render_gaussians_root(
                &root,
                energon_gpu::GaussianRequest {
                    revision: scene_rev,
                    object: "g1",
                    camera,
                    mode: energon_gpu::GaussianMode::Selection,
                    selection: Some(&marker),
                    heatmap: None,
                    upload_budget: 256 * 1024 * 1024,
                    max_tile_references: 16 * 1024 * 1024,
                },
            )
            .map_err(|e| (e.code(), format!("{e:?}")))?;
        marker_upload += single.upload_bytes;
        let mask = |frame: &energon_gpu::GaussianFrame| {
            frame
                .selection_mask
                .as_ref()
                .map(|v| mask_stats(v.iter().map(|v| *v != 0)))
                .ok_or_else(|| ("render_failed", "missing mask".to_owned()))
        };
        let (mesh, _) = mask_stats(layer.mesh.pixels.depth.iter().map(|d| *d < 1.));
        let (gs, _) = mask(&layer.gaussians)?;
        let (landmark, moments) = mask(&single)?;
        layers.push(format!(
            r#"{{"mesh":{mesh:?},"gaussian":{gs:?},"marker_n":{},"marker_sum_xy":{moments:?}}}"#,
            landmark[4]
        ));
    }
    let layers = layers.join(",");
    let backend = frame.layers[0].mesh.backend;
    let cameras_json = views
        .iter()
        .enumerate()
        .map(|(slot, name)| {
            format!(
                r#"{{"id":{name:?},"view_rev":1,"viewport":[{},{},384,384]}}"#,
                (slot % 2) * 384,
                (slot / 2) * 384
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    println!(
        r#"{{"ok":true,"render":"ready","backend":"{backend:?}","scene_rev":{} ,"mode":"{mode}","views":[{}],"cameras":[{}],"path":{:?},"png_bytes":{},"upload_bytes":{},"mesh_upload_bytes":{},"gaussian_upload_bytes":{},"marker_upload_bytes":{marker_upload},"layers":[{layers}],"staged_readback":"passed","readback":"passed"}}"#,
        scene_rev,
        views
            .iter()
            .map(|v| format!("{v:?}"))
            .collect::<Vec<_>>()
            .join(","),
        cameras_json,
        output.display().to_string(),
        encoded_bytes.len(),
        mesh_upload + gaussian_upload + marker_upload,
        mesh_upload,
        gaussian_upload,
    );
    Ok(())
}

fn single_camera(name: &str) -> Result<energon_gpu::Camera, (&'static str, String)> {
    let cameras = energon_gpu::four_view::x02_cameras();
    if let Some(index) = ["front", "right", "back", "left"]
        .iter()
        .position(|preset| *preset == name)
    {
        return Ok(cameras[index]);
    }
    let mut camera = cameras[0];
    // Keep X02's scale and clipping planes. Columns contain the right,
    // up and eye basis components for each world axis.
    let basis = match name {
        "top" | "bottom" => {
            let y = if name == "top" { 1. } else { -1. };
            [[1., 0., 0., 0.], [0., 0., y, 0.], [0., -y, 0., 0.]]
        }
        "iso" => {
            let a = 1. / 2_f64.sqrt();
            let b = 1. / 6_f64.sqrt();
            let c = 1. / 3_f64.sqrt();
            [[a, -b, c, 0.], [0., 2. * b, c, 0.], [-a, -b, c, 0.]]
        }
        _ => return Err(("bad_args", "unknown view".into())),
    };
    camera.world_to_view.cols[..3].copy_from_slice(&basis);
    Ok(camera)
}

fn render_single(
    args: &[std::ffi::OsString],
    gaussian: bool,
) -> Result<(), (&'static str, String)> {
    if args.len() != 5 {
        return Err((
            "bad_args",
            "expected input output scene_rev mode views".into(),
        ));
    }
    let input = Path::new(&args[0]);
    let output = Path::new(&args[1]);
    let scene_rev = args[2]
        .to_str()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| ("bad_args", "invalid scene revision".into()))?;
    let mode_name = args[3]
        .to_str()
        .ok_or_else(|| ("bad_args", "invalid mode".into()))?;
    let mode = if gaussian {
        if mode_name != "color" {
            return Err(("bad_args", "expected color".into()));
        }
        None
    } else {
        Some(
            mode_name
                .parse::<energon_gpu::MeshMode>()
                .map_err(|e| (e.code(), format!("{e:?}")))?,
        )
    };
    let views = args[4]
        .to_str()
        .ok_or_else(|| ("bad_args", "invalid view list".into()))?
        .split(',')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if views.is_empty() || views.len() > 4 {
        return Err(("bad_args", "expected one to four views".into()));
    }
    let cameras = views
        .iter()
        .map(|name| single_camera(name))
        .collect::<Result<Vec<_>, _>>()?;
    let bytes = fs::read(input).map_err(|e| ("io_failed", e.to_string()))?;
    let object = if gaussian {
        let doc = energon_domain::read_gaussian_ply_bytes(&bytes, &Default::default())
            .map_err(|e| ("bad_args", format!("gaussian decode: {e:?}")))?;
        energon_domain::Object::Gaussians(doc.gaussians)
    } else {
        let mesh = energon_domain::read_mesh_ply_bytes(
            &bytes,
            &energon_domain::SourceTransform::identity(),
        )
        .map_err(|e| ("bad_args", format!("mesh decode: {e:?}")))?;
        energon_domain::Object::Mesh(mesh)
    };
    let mut scene = energon_domain::Scene::default();
    scene
        .insert(object)
        .map_err(|e| ("bad_args", format!("insert: {e:?}")))?;
    let snapshot = energon_domain::SceneSnapshot::new(scene_rev, scene);
    let mut gpu = energon_gpu::Headless::open().map_err(|e| (e.code(), format!("{e:?}")))?;
    let mut rgba = vec![0u8; energon_gpu::four_view::SIDE * energon_gpu::four_view::SIDE * 4];
    let tile = energon_gpu::four_view::TILE;

    let mut backend = None;
    for (slot, camera) in cameras.into_iter().enumerate() {
        let (device, pixels) = if let Some(mode) = mode {
            let frame = gpu
                .render_mesh(
                    &snapshot,
                    energon_gpu::MeshRequest {
                        revision: scene_rev,
                        object: "m1",
                        camera,
                        mode,
                        upload_budget: 256 * 1024 * 1024,
                    },
                )
                .map_err(|e| (e.code(), format!("{e:?}")))?;
            (frame.backend, frame.pixels)
        } else {
            let frame = gpu
                .render_gaussians(
                    &snapshot,
                    energon_gpu::GaussianRequest {
                        revision: scene_rev,
                        object: "g1",
                        camera,
                        mode: energon_gpu::GaussianMode::Color,
                        selection: None,
                        heatmap: None,
                        upload_budget: 256 * 1024 * 1024,
                        max_tile_references: 16 * 1024 * 1024,
                    },
                )
                .map_err(|e| (e.code(), format!("{e:?}")))?;
            (frame.backend, frame.pixels)
        };
        backend = Some(format!("{device:?}"));
        let col = slot % 2;
        let row = slot / 2;
        for y in 0..tile {
            let src = y * tile * 4;
            let dst = ((row * tile + y) * energon_gpu::four_view::SIDE + col * tile) * 4;
            rgba[dst..dst + tile * 4].copy_from_slice(&pixels.rgba[src..src + tile * 4]);
        }
    }
    let backend = backend.unwrap_or_else(|| "unknown".into());
    let camera_manifest = views
        .iter()
        .enumerate()
        .map(|(slot, name)| {
            format!(
                r#"{{"id":{name:?},"view_rev":1,"viewport":[{},{},384,384]}}"#,
                (slot % 2) * 384,
                (slot / 2) * 384
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let manifest = format!(
        r#"{{"format":"energon-adapter-render-1","backend":{backend:?},"scene_rev":{scene_rev},"mode":{mode_name:?},"views":[{}],"cameras":[{}],"size":[768,768]}}"#,
        views
            .iter()
            .map(|v| format!("{v:?}"))
            .collect::<Vec<_>>()
            .join(","),
        camera_manifest
    );
    let encoded = energon_gpu::four_view::write_png(output, &rgba, &manifest)
        .map_err(|e| ("io_failed", e.to_string()))?;
    let reopened = fs::read(output).map_err(|e| ("io_failed", e.to_string()))?;
    if reopened != encoded {
        return Err((
            "roundtrip_mismatch",
            "PNG reopen differed from published bytes".into(),
        ));
    }
    println!(
        r#"{{"ok":true,"render":"ready","backend":{backend:?},"scene_rev":{scene_rev},"mode":{mode_name:?},"views":[{}],"cameras":[{}],"path":{:?},"png_bytes":{},"staged_readback":"passed","readback":"passed"}}"#,
        views
            .iter()
            .map(|v| format!("{v:?}"))
            .collect::<Vec<_>>()
            .join(","),
        camera_manifest,
        output.display().to_string(),
        encoded.len()
    );
    Ok(())
}

fn gpu_check() -> Result<(), energon_gpu::Failure> {
    use energon_core::Column;
    use energon_domain::{
        GaussianColumns, Gaussians, Mesh, MeshColumns, Object, Scene, SceneSnapshot,
    };
    use energon_gpu::{Failure, Headless, SIDE};

    let mut scene = Scene::default();
    // Pixel centres at (16, 31), (48, 31) and the deleted point at (32, 31).
    let half = 1. / SIDE as f32;
    let mesh = Mesh::new(MeshColumns {
        positions: [
            Column::filled(1, -0.5 + half),
            Column::filled(1, half),
            Column::filled(1, 0.5),
        ],
        ..Default::default()
    })
    .unwrap();
    let pair = |value| Column::filled(2, value);
    let mut cloud = Gaussians::new(
        0,
        GaussianColumns {
            centers: [
                Column::from_slice(&[0.5 + half, half]),
                pair(half),
                pair(0.5),
            ],
            log_scales: std::array::from_fn(|_| pair(-2.)),
            rotations_wxyz: [pair(1.), pair(0.), pair(0.), pair(0.)],
            opacity_logits: pair(1.),
            sh_dc: std::array::from_fn(|_| pair(0.)),
            ..Default::default()
        },
    )
    .unwrap();
    cloud.delete(1).unwrap();
    scene.insert(Object::Mesh(mesh)).unwrap();
    scene.insert(Object::Gaussians(cloud)).unwrap();
    let snapshot = SceneSnapshot::new(9, scene);
    let mut gpu = Headless::open()?;
    let frame = gpu.render(&snapshot, 9, 44)?;
    if frame.rgba.len() != (SIDE * SIDE * 4) as usize {
        return Err(Failure::Readback);
    }
    for (i, pixel) in frame.rgba.as_chunks::<4>().0.iter().copied().enumerate() {
        let expected = match (i % 64, i / 64) {
            (16, 31) => [255, 0, 0, 255],
            (48, 31) => [0, 255, 0, 255],
            _ => [0, 0, 0, 255],
        };
        if pixel != expected {
            return Err(Failure::Readback);
        }
    }
    println!(
        "backend={:?} rev={} upload_bytes={} rgba={}x{} active_points=2 masked_points=1",
        frame.backend, frame.revision, frame.upload_bytes, SIDE, SIDE
    );
    mesh_check(&mut gpu)
}

fn mesh_check(gpu: &mut energon_gpu::Headless) -> Result<(), energon_gpu::Failure> {
    use energon_core::Column;
    use energon_domain::{Mat4, Mesh, MeshColumns, Object, Scene, SceneSnapshot};
    use energon_gpu::{Camera, Failure, MeshMode, MeshRequest, Projection};
    let mesh = Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[-0.75, 0.75, -0.75]),
            Column::from_slice(&[-0.75, -0.75, 0.75]),
            Column::filled(3, -2.),
        ],
        vertex_normals: Some([1., 0., 0.].map(|n| Column::filled(3, n))),
        corner_vertices: Column::from_slice(&[0, 1, 2]),
        ..Default::default()
    })
    .unwrap();
    let mut scene = Scene::default();
    scene.insert(Object::Mesh(mesh)).unwrap();
    let snapshot = SceneSnapshot::new(10, scene);
    let camera = Camera {
        width: 64,
        height: 64,
        near_m: 1.,
        far_m: 5.,
        projection: Projection::Orthographic { height_m: 2. },
        world_to_view: Mat4::IDENTITY,
    };
    for (mode, expected) in [
        (MeshMode::Flat, [188, 188, 255, 255]),
        (MeshMode::Shaded, [255, 188, 188, 255]),
        (MeshMode::Wire, [99, 99, 99, 255]),
    ] {
        let frame = gpu.render_mesh(
            &snapshot,
            MeshRequest {
                revision: 10,
                object: "m1",
                camera,
                mode,
                upload_budget: 136,
            },
        )?;
        let pixels = frame.pixels.rgba.as_chunks::<4>().0;
        let i = 40 * 64 + 24;
        if pixels[i]
            .iter()
            .zip(expected)
            .any(|(a, b)| a.abs_diff(b) > 1)
            || frame.pixels.depth[i] != 0.25
            || frame.pixels.depth[0] != 1.
            || (mode == MeshMode::Wire && !pixels.contains(&[255; 4]))
        {
            return Err(Failure::Readback);
        }
        println!(
            "mesh={mode:?} rgba={:?} depth={}",
            pixels[i], frame.pixels.depth[i]
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_revision_is_distinct_from_empty_upload() {
        let snapshot = DisplaySnapshot::new(2, DisplayColumns::default());
        assert_eq!(upload_size(&snapshot, 1), None);
        assert_eq!(upload_size(&snapshot, 2), Some(0));
    }

    #[test]
    fn upload_includes_both_position_columns() {
        let columns = DisplayColumns {
            mesh_positions: &[[0.0; 3]; 3],
            gs_centers: &[[1.0; 3]],
        };
        assert_eq!(upload_size(&DisplaySnapshot::new(1, columns), 1), Some(48));
    }
}
