//! Trusted sibling protocol for color and hybrid output. The private input
//! directory contains only the live snapshot, in dense physical row order.
use energon_domain::{
    GaussianPlyImportOptions, Metadata, Object, PlyShPolicy, Scene, SceneStore, SourceTransform,
    read_gaussian_ply_path, read_mesh_ply_bytes,
};
use energon_gpu::{
    Failure, GaussianMode, GaussianRequest, Headless, HybridRequest,
    four_view::{PRESETS, TILE, write_grid, x02_cameras},
};
use std::{ffi::OsString, fs, path::Path};

const BAD: &str = "bad_args";
const IO: &str = "io_failed";
fn code(e: Failure) -> &'static str {
    e.code()
}

fn pin(id: &str, prefix: char) -> bool {
    id.strip_prefix(prefix)
        .is_some_and(|n| n.parse::<u64>().is_ok_and(|i| i > 0 && i.to_string() == n))
}

pub(super) fn run(args: &[OsString]) -> Result<(), &'static str> {
    let [dir, revision, mode, views, m, m_rev, g, g_rev] = args else {
        return Err(BAD);
    };
    let dir = Path::new(dir);
    let number = |s: &OsString| s.to_str().and_then(|s| s.parse::<u64>().ok()).ok_or(BAD);
    let rev = number(revision)?;
    let mesh_rev = number(m_rev)?;
    let gs_rev = number(g_rev)?;
    let mode = mode.to_str().ok_or(BAD)?;
    let hybrid = mode == "hybrid";
    let m = m.to_str().ok_or(BAD)?;
    let g = g.to_str().ok_or(BAD)?;
    if !pin(g, 'g')
        || gs_rev == 0
        || match mode {
            "hybrid" => !pin(m, 'm') || mesh_rev == 0,
            "color" => m != "-" || mesh_rev != 0,
            _ => true,
        }
    {
        return Err(BAD);
    }
    let views = views.to_str().ok_or(BAD)?.split(',').collect::<Vec<_>>();
    if !(1..=4).contains(&views.len()) || views.iter().any(|v| !PRESETS.contains(v)) {
        return Err(BAD);
    }
    let mut scene = Scene::default();
    if hybrid {
        let bytes = fs::read(dir.join("scene.ply")).map_err(|_| IO)?;
        let mesh = read_mesh_ply_bytes(&bytes, &SourceTransform::identity())
            .map_err(|_| "invalid_mesh")?;
        scene.insert(Object::Mesh(mesh)).map_err(|_| BAD)?;
    }
    let doc = read_gaussian_ply_path(
        &dir.join(if hybrid { "gaussian.ply" } else { "scene.ply" }),
        &GaussianPlyImportOptions::default().with_sh_policy(PlyShPolicy::CompleteSh0ToSh3),
    )
    .map_err(|_| "invalid_gaussian")?;
    let degree = doc.gaussians.sh_degree();
    scene
        .insert(Object::Gaussians(doc.gaussians))
        .map_err(|_| BAD)?;
    let store = SceneStore::new(scene, rev, usize::MAX, |id| Metadata {
        name: id.into(),
        rev: if id == "m1" { mesh_rev } else { gs_rev },
    })
    .map_err(|_| BAD)?;
    let root = store.snapshot();
    let width = TILE * views.len().min(2);
    let height = TILE * views.len().div_ceil(2);
    let mut rgba = vec![0; width * height * 4];
    let mut diagnostics = hybrid.then(|| vec![0; width * height * 5]);
    let mut cameras = Vec::new();
    let mut gpu = Headless::open().map_err(code)?;
    let mut backend = None;
    let mut uploaded = 0;
    for (slot, &name) in views.iter().enumerate() {
        let index = PRESETS.iter().position(|v| *v == name).ok_or(BAD)?;
        let camera = x02_cameras()[index];
        let x = slot % 2 * TILE;
        let y = slot / 2 * TILE;
        let upload_budget = 256 << 20;
        let max_tile_references = 16 << 20;
        let pixels = if let Some(data) = &mut diagnostics {
            let f = gpu
                .render_hybrid_root(
                    &root,
                    HybridRequest {
                        revision: rev,
                        mesh: "m1",
                        gaussian: "g1",
                        camera,
                        upload_budget,
                        max_tile_references,
                    },
                )
                .map_err(code)?;
            backend = Some(f.backend);
            uploaded += f.upload_bytes;
            for (i, (&owner, d)) in f.owner.iter().zip(&f.depth_m).enumerate() {
                let start = 5 * ((y + i / TILE) * width + x + i % TILE);
                data[start] = owner;
                data[start + 1..start + 5].copy_from_slice(&d.to_le_bytes());
            }
            f.pixels
        } else {
            let f = gpu
                .render_gaussians_root(
                    &root,
                    GaussianRequest {
                        revision: rev,
                        object: "g1",
                        camera,
                        mode: GaussianMode::Color,
                        selection: None,
                        heatmap: None,
                        upload_budget,
                        max_tile_references,
                    },
                )
                .map_err(code)?;
            backend = Some(f.backend);
            uploaded += f.upload_bytes;
            f.pixels
        };
        for (row, line) in pixels.rgba.as_chunks::<{ 4 * TILE }>().0.iter().enumerate() {
            let start = ((y + row) * width + x) * 4;
            rgba[start..start + line.len()].copy_from_slice(line);
        }
        cameras.push(format!(
            r#"{{"id":"{name}","view_rev":1,"viewport":[{x},{y},384,384],"world_to_view":{:?}}}"#,
            camera.world_to_view.cols
        ));
    }
    let backend = backend.ok_or(BAD)?;
    let cameras = cameras.join(",");
    let at = if hybrid {
        format!(r#"{{"{m}":{mesh_rev},"{g}":{gs_rev}}}"#)
    } else {
        format!(r#"{{"{g}":{gs_rev}}}"#)
    };
    let policy = if hybrid { "enDZ-v1" } else { "none" };
    let sh = if hybrid { degree } else { 0 };
    let manifest = format!(
        r#"{{"format":"energon-diagnostic-1","mode":"{mode}","at":{at},"scene_rev":{rev},"backend":"{backend:?}","wgpu":"30.0.2","views":{views:?},"cameras":[{cameras}],"size":[{width},{height}],"projection":"orthographic","height_m":6,"near_m":1,"far_m":17,"view_to_clip":{:?},"coordinates":"RH +Y -Z column-major","ndc_depth":[0,1],"pixel_center":[0.5,0.5],"background_linear":0.125,"exposure_ev":0,"color_space":"sRGB","samples":1,"source_sh":{degree},"rendered_sh":{sh},"diagnostics":"{policy}"}}"#,
        x02_cameras()[0].view_to_clip().map_err(code)?.cols
    );
    let output = dir.join("render.png");
    let bytes = write_grid(
        &output,
        &rgba,
        &manifest,
        width,
        height,
        diagnostics.as_deref(),
    )
    .map_err(|_| IO)?;
    if fs::read(&output).map_err(|_| IO)? != bytes {
        return Err("roundtrip_mismatch");
    }
    println!(
        r#"{{"ok":true,"render":"ready","mode":"{mode}","scene_rev":{rev},"backend":"{backend:?}","views":{views:?},"cameras":[{cameras}],"path":{:?},"png_bytes":{},"diagnostics":"{policy}","upload_bytes":{uploaded},"staged_readback":"passed","readback":"passed"}}"#,
        output.display().to_string(),
        bytes.len()
    );
    Ok(())
}
