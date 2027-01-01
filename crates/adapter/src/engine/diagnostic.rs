//! Transport a pinned render snapshot to the hardware sibling. No export
//! contract is implied by the private geometry-only triangle stream.
use super::*;
use energon_domain::{
    GaussianPlyExportOptions, Mesh, PlyShPolicy, StorageError, write_gaussian_ply_bytes,
};

pub(super) const HELP: &str = r#"{"ok":true,"topic":"render","commands":["output"],"kind":"render","tile":384,"views":["front","right","back","left","top","bottom","iso"],"mesh":["flat","wire","shaded"],"shaded":"uses vertex/corner normals or derived smooth normals","gs":"color (framed PLY)","gaussian":["color"],"mixed":["hybrid","flat","shaded"],"mixed_flat_shaded":"front,right,back,left in order","hybrid":"1-4 views from front,right,back,left, flat mesh + full SH, enDZ-v1 in PNG, mesh wins equal distance"}"#;
const BAD: &str = "bad_args";
const STALE: &str = "stale_rev";
const FAILED: &str = "render_failed";

fn storage(e: StorageError) -> &'static str {
    e.code()
}

// OBJ/GLB may carry attributes that cannot be exported to PLY. Flat
// diagnostics only consume live triangle positions and canonical winding.
fn triangles(mesh: &Mesh) -> Result<Vec<u8>, &'static str> {
    let faces = mesh.faces().count().map_err(storage)?;
    if faces == 0 {
        return Err("invalid_mesh");
    }
    if faces > (256 << 20) / 72 {
        return Err("resource_limit");
    }
    let vertices = 3 * faces;
    let mut bytes = format!(
        "ply\nformat binary_little_endian 1.0\nelement vertex {vertices}\n\
         property float x\nproperty float y\nproperty float z\nelement face {faces}\n\
         property list uchar int vertex_indices\nend_header\n"
    )
    .into_bytes();
    bytes
        .try_reserve_exact(49 * faces)
        .map_err(|_| "resource_limit")?;
    let shift = mesh.source_transform().origin_shift();
    for face in mesh.faces().iter().map_err(storage)? {
        for id in mesh.triangle(face).map_err(storage)? {
            for (v, origin) in mesh.position(id).map_err(storage)?.into_iter().zip(shift) {
                let world = (f64::from(v) + origin) as f32;
                if !world.is_finite() {
                    return Err("invalid_mesh");
                }
                bytes.extend(world.to_le_bytes());
            }
        }
    }
    for i in 0..vertices as u32 {
        if i % 3 == 0 {
            bytes.push(3);
        }
        bytes.extend(i.to_le_bytes());
    }
    Ok(bytes)
}

impl Dispatcher {
    pub(super) fn diagnostic(
        &self,
        key: &str,
        scene_rev: Option<u64>,
        at: BTreeMap<String, u64>,
        views: Vec<request::View>,
        mode: &str,
    ) -> String {
        let prepare = || -> Result<_, &'static str> {
            let names = views
                .iter()
                .map(|v| match v {
                    request::View::Preset(s)
                        if matches!(s.as_str(), "front" | "right" | "back" | "left") =>
                    {
                        Ok(s.as_str())
                    }
                    request::View::Camera { .. } => Err("stale_view"),
                    _ => Err(BAD),
                })
                .collect::<Result<Vec<_>, _>>()?;
            let root = self.store.as_ref().ok_or(STALE)?.snapshot();
            let state = root.state();
            if scene_rev.is_some_and(|rev| rev != state.rev()) {
                return Err(STALE);
            }
            let mut mesh = None;
            let mut gaussian = None;
            for (id, &rev) in &at {
                let handle = state.objects().resolve(id.as_str()).map_err(|_| STALE)?;
                if state.metadata(handle).map(|m| m.rev) != Some(rev) {
                    return Err(STALE);
                }
                match state.objects().get(handle).map_err(|_| STALE)? {
                    Object::Mesh(m) => mesh = Some((id, rev, m)),
                    Object::Gaussians(g) => gaussian = Some((id, rev, g)),
                }
            }
            let (gs_id, gs_rev, g) = gaussian.ok_or(BAD)?;
            let gpu = trusted_gpu_sibling().ok_or(FAILED)?;
            let dir = render_directory(key).map_err(|_| FAILED)?;
            let (mesh_id, mesh_rev, file) = match (mode, mesh) {
                ("hybrid", Some((id, rev, m))) => {
                    fs::write(dir.path.join("scene.ply"), triangles(m)?).map_err(|_| FAILED)?;
                    (id.as_str(), rev, "gaussian.ply")
                }
                ("color", None) => ("-", 0, "scene.ply"),
                _ => return Err(BAD),
            };
            let count = g.active_count().map_err(storage)?;
            if count == 0 {
                return Err("invalid_gaussian");
            }
            if count > (256 << 20) / 64 {
                return Err("resource_limit");
            }
            // Preserve the PLY frame and source precision. SPZ is canonical.
            let canonical = SourceTransform::identity();
            let transform = match self.gaussian_docs.get(gs_id) {
                Some(doc) => doc.source_transform().ok_or("invalid_gaussian")?,
                None => &canonical,
            };
            let bytes = write_gaussian_ply_bytes(
                g,
                transform,
                &GaussianPlyExportOptions::default().with_sh_policy(PlyShPolicy::CompleteSh0ToSh3),
            )
            .map_err(|e| match e {
                energon_domain::ContractError::Storage(e) => e.code(),
                _ => "invalid_gaussian",
            })?;
            fs::write(dir.path.join(file), bytes).map_err(|_| FAILED)?;
            let mut command = Command::new(gpu);
            command.arg("--render-diagnostic").arg(&dir.path).args([
                &state.rev().to_string(),
                mode,
                &names.join(","),
                mesh_id,
                &mesh_rev.to_string(),
                gs_id,
                &gs_rev.to_string(),
            ]);
            Ok((command, dir, names, state.rev()))
        };
        match prepare() {
            Ok((command, dir, names, rev)) => finish(command, dir, mode, &names, at, rev),
            Err(code) => error_receipt_scene("unchanged", code, 1),
        }
    }
}

pub(super) fn finish(
    mut command: Command,
    mut dir: RenderDirectory,
    mode: &str,
    names: &[&str],
    at: BTreeMap<String, u64>,
    scene_rev: u64,
) -> String {
    let png = dir.path.join("render.png");
    let child = match command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            let deadline = Instant::now() + Duration::from_secs(30);
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Ok(None) | Err(_) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return error_receipt_scene("unchanged", "render_failed", 1);
                    }
                }
            };
            let mut body = String::new();
            if let Some(mut stdout) = child.stdout.take()
                && std::io::Read::read_to_string(&mut stdout, &mut body).is_err()
            {
                return error_receipt_scene("unchanged", "render_failed", 1);
            }
            (status, body)
        }
        Err(_) => return error_receipt_scene("unchanged", "render_failed", 1),
    };
    let (status, body) = child;
    let Ok(Value::Object(mut result)) = parse_value(body.trim()) else {
        return error_receipt_scene("unchanged", "render_failed", 1);
    };
    if !status.success()
        || !matches!(
            result.get("backend").and_then(|v| v.text().ok()),
            Some("Metal" | "Vulkan")
        )
        || result
            .get("cameras")
            .and_then(|v| v.array().ok())
            .is_none_or(|c| c.len() != names.len())
        || result.get("mode").and_then(|v| v.text().ok()) != Some(mode)
        || result.get("views")
            != Some(&Value::Array(
                names.iter().map(|v| Value::String((*v).into())).collect(),
            ))
        || result.get("scene_rev") != Some(&Value::Number(scene_rev.to_string()))
        || (mode == "hybrid"
            && result.get("diagnostics").and_then(|v| v.text().ok()) != Some("enDZ-v1"))
        || result.get("ok") != Some(&Value::Bool(true))
        || result.get("render") != Some(&Value::String("ready".into()))
        || result.get("staged_readback") != Some(&Value::String("passed".into()))
        || result.get("readback") != Some(&Value::String("passed".into()))
    {
        let code = result
            .get("code")
            .and_then(|value| value.text().ok())
            .unwrap_or("render_failed");
        return error_receipt_scene("unchanged", code, 1);
    }
    if at.len() == 2 && fs::remove_file(dir.path.join("gaussian.ply")).is_err() {
        return error_receipt_scene("unchanged", "render_failed", 1);
    }
    result.insert("scene".into(), Value::String("unchanged".into()));
    result.insert("changed".into(), Value::Number("0".into()));
    result.insert(
        "at".into(),
        Value::Object(
            at.into_iter()
                .map(|(id, rev)| (id, Value::Number(rev.to_string())))
                .collect(),
        ),
    );
    result.insert("scene_rev".into(), Value::Number(scene_rev.to_string()));
    if result.get("path").and_then(|v| v.text().ok()) != png.to_str() {
        return error_receipt_scene("unchanged", "render_failed", 1);
    }
    let bytes = result.get("png_bytes").and_then(|v| v.positive().ok());
    let body = value_json(&Value::Object(result));
    if dir.deliver(&png, bytes).is_err() {
        return error_receipt_scene("unchanged", "render_failed", 1);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_transport_excludes_deleted_faces_from_obj() -> Result<(), String> {
        let mut mesh = energon_domain::read_mesh_obj_bytes(
            b"v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\nf 1 2 4\n",
            &SourceTransform::identity(),
        )
        .map_err(|e| format!("{e:?}"))?;
        mesh.delete_face(0).map_err(storage)?;
        let bytes = triangles(&mesh)?;
        let active = energon_domain::read_mesh_ply_bytes(&bytes, &SourceTransform::identity())
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(active.faces().count(), Ok(1));
        assert_eq!(active.position(2), Ok([0., 0., 1.]));
        mesh.delete_vertex(3).map_err(storage)?;
        assert_eq!(triangles(&mesh), Err("invalid_mesh"));
        Ok(())
    }

    #[test]
    fn hybrid_rejects_bad_pins_and_nonfinite_tile_before_launch() {
        let mut dispatcher = Dispatcher::new("diagnostic");
        for (n, (at, tile, code)) in [
            (r#"{"m1":1,"g1":1}"#, "384", "stale_rev"),
            (r#"{"m1":1,"m2":1}"#, "384", "bad_args"),
            (r#"{"m1":1,"g1":1}"#, "1e999", "bad_args"),
            (r#"{"m1":1,"g1":1}"#, "NaN", "bad_args"),
            (r#"{"m1":1,"g1":1}"#, "Infinity", "bad_args"),
        ]
        .into_iter()
        .enumerate()
        {
            let args = format!(
                r#"{{"kind":"render","key":"r{n}","at":{at},"q":{{"views":["front"],"mode":"hybrid","tile":{tile}}}}}"#
            );
            let result = dispatcher.dispatch("output", &args);
            assert!(result.contains(code), "{result}");
            assert!(dispatcher.store.is_none());
        }
    }
}
