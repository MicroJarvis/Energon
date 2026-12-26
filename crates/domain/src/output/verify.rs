//! Keep the expected representation AND the immutable source rows. An exact
//! byte comparison catches even sub-tolerance changes on disk. Comparing the
//! decoded values with the snapshot also detects losses in the encoder.
use super::{Cause, Format};
use crate::{
    GaussianPlyDocument, Gaussians, Mat3, Mesh, Object, QuaternionWxyz,
    coord::{dot3, normalize3},
    mesh::frame::{affine_difference, length},
    parse_ply_header, read_gaussian_ply_bytes, read_mesh_obj_bytes, read_mesh_ply_bytes,
    write_gaussian_ply_document_bytes, write_mesh_obj_bytes, write_mesh_ply_bytes,
};
use energon_core::{Handle, transaction::Root};
use std::collections::HashMap;

enum Expected<'a> {
    MeshPly(&'a Mesh),
    MeshObj(&'a Mesh),
    GaussianPly(&'a Gaussians, &'a GaussianPlyDocument),
}

pub(super) struct Manifest<'a> {
    pub bytes: Vec<u8>,
    expected: Expected<'a>,
}

fn unsupported(e: impl ToString) -> Cause {
    Cause::Unsupported(e.to_string())
}

impl<'a> Manifest<'a> {
    pub fn encode(
        root: &'a Root<Mesh, Gaussians>,
        id: Handle,
        format: Format<'a>,
    ) -> Result<Self, Cause> {
        let object = root
            .state()
            .objects()
            .get(id)
            .map_err(|_| Cause::StaleRev)?;
        let (bytes, expected) = match (object, format) {
            (Object::Mesh(m), Format::MeshPly) => (
                write_mesh_ply_bytes(m).map_err(unsupported)?,
                Expected::MeshPly(m),
            ),
            (Object::Mesh(m), Format::MeshObj) => (
                write_mesh_obj_bytes(m).map_err(unsupported)?,
                Expected::MeshObj(m),
            ),
            (Object::Gaussians(g), Format::GaussianPly(source)) => {
                // C4 keeps frame/cache on the document, outside the scene table.
                // Never borrow them from an unrelated (even same-sized) import.
                if source.gaussians.stamp != g.stamp {
                    let history = root.history();
                    let initial = history.first().and_then(|s| s.objects().get(id).ok());
                    if !matches!(initial, Some(Object::Gaussians(base)) if base.stamp == source.gaussians.stamp)
                    {
                        return Err(Cause::BadArgs);
                    }
                }
                let tx = source.source_transform().ok_or(Cause::BadArgs)?;
                if source.frame.require_source_transform("export").as_ref() != Ok(tx) {
                    return Err(Cause::BadArgs);
                }
                let mut doc = source.clone();
                doc.gaussians = g.clone();
                let bytes = write_gaussian_ply_document_bytes(&doc, &Default::default())
                    .map_err(unsupported)?;
                // C4 can read additional scalar properties that the column
                // store does not retain. Refuse to silently drop any of them.
                let output = parse_ply_header(&bytes).map_err(unsupported)?;
                let fields = &output.element("vertex").ok_or(Cause::BadArgs)?.properties;
                let original = source.header.element("vertex").ok_or(Cause::BadArgs)?;
                if let Some(missing) = original.properties.iter().find(|p| !fields.contains(p)) {
                    return Err(unsupported(format!(
                        "cannot preserve Gaussian property {}",
                        missing.name()
                    )));
                }
                (bytes, Expected::GaussianPly(g, source))
            }
            _ => return Err(Cause::BadArgs),
        };
        Ok(Self { bytes, expected })
    }

    pub fn verify(&self, actual: &[u8]) -> Result<(), Cause> {
        use Cause::Mismatch;
        if actual.len() != self.bytes.len() {
            return Err(Mismatch("length"));
        }
        match self.expected {
            Expected::MeshPly(mesh) => {
                let live = read_mesh_ply_bytes(actual, mesh.source_transform())
                    .map_err(|_| Mismatch("mesh PLY"))?;
                check_mesh(mesh, &live)?;
            }
            Expected::MeshObj(mesh) => {
                let live = read_mesh_obj_bytes(actual, mesh.source_transform())
                    .map_err(|_| Mismatch("OBJ"))?;
                check_mesh(mesh, &live)?;
            }
            Expected::GaussianPly(g, source) => {
                // No frame override: require the exported header to stand on its own.
                let doc = read_gaussian_ply_bytes(actual, &Default::default())
                    .map_err(|_| Mismatch("Gaussian PLY"))?;
                if doc.source_transform() != source.source_transform() {
                    return Err(Mismatch("Gaussian frame"));
                }
                check_gaussians(g, &doc.gaussians, &source.gaussians)?;
            }
        }
        if actual != self.bytes {
            return Err(Mismatch("encoded bytes"));
        }
        Ok(())
    }
}

fn normal_matches(a: Option<[f32; 3]>, b: Option<[f32; 3]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let unit = |n: [f32; 3]| normalize3(n.map(f64::from));
            matches!((unit(a), unit(b)), (Ok(a), Ok(b)) if dot3(a,b) >= 0.1_f64.to_radians().cos())
        }
        _ => false,
    }
}

fn check_mesh(src: &Mesh, live: &Mesh) -> Result<(), Cause> {
    use Cause::Mismatch;
    let a = src.columns();
    let b = live.columns();
    if src.vertices().iter().count() != b.positions[0].len()
        || src.faces().iter().count() * 3 != b.corner_vertices.len()
        || a.vertex_rgb.is_some() != b.vertex_rgb.is_some()
        || a.vertex_normals.is_some() != b.vertex_normals.is_some()
        || a.uv_sets.len() != b.uv_sets.len()
        || a.corner_normals.is_some() != b.corner_normals.is_some()
    {
        return Err(Mismatch("mesh layout"));
    }
    let mut remap = vec![u32::MAX; a.positions[0].len()];
    let diagonal = if src.source.obj.is_some() || src.source.ply_layout.is_some() {
        src.source.diagonal_m
    } else {
        live.source.diagonal_m
    };
    for (old, new) in src.vertices().iter().zip(live.vertices().iter()) {
        remap[old as usize] = new;
        let delta = affine_difference(
            Mat3::IDENTITY,
            src.position(old).unwrap().map(f64::from),
            live.position(new).unwrap().map(f64::from),
            src.source_transform().origin_shift(),
            live.source_transform().origin_shift(),
        );
        let distance = length(delta);
        if !distance.is_finite() || distance > 1e-6 * diagonal {
            return Err(Mismatch("position"));
        }
        if src.vertex_rgb(old) != live.vertex_rgb(new) {
            return Err(Mismatch("RGB"));
        }
        if !normal_matches(
            src.vertex_normal(old).unwrap(),
            live.vertex_normal(new).unwrap(),
        ) {
            return Err(Mismatch("vertex normal"));
        }
    }
    // A shared vt may split on edit. Prove a one-to-one mapping of the
    // surviving (original index, edited value) pairs to decoded UV indices.
    let mut forward = HashMap::new();
    let mut reverse = HashMap::new();
    for (old, new) in src.faces().iter().zip(live.faces().iter()) {
        if src.triangle(old).unwrap().map(|v| remap[v as usize]) != live.triangle(new).unwrap() {
            return Err(Mismatch("triangle"));
        }
        if src.source.obj.is_some() && src.obj_names(old) != live.obj_names(new) {
            return Err(Mismatch("OBJ names"));
        }
        for i in 0..3 {
            let (p, q) = (old * 3 + i, new * 3 + i);
            if !normal_matches(
                src.corner_normal(p).unwrap(),
                live.corner_normal(q).unwrap(),
            ) {
                return Err(Mismatch("corner normal"));
            }
            let (uv, n) = src.obj_corner_indices(p).unwrap();
            let (new_uv, new_n) = live.obj_corner_indices(q).unwrap();
            if src.source.obj.is_some() && n != new_n {
                return Err(Mismatch("normal seam"));
            }
            if !a.uv_sets.is_empty() {
                let xy = src.corner_uv(0, p).unwrap();
                let other = live.corner_uv(0, q).unwrap();
                let key = (
                    uv.unwrap_or(p),
                    xy.map(|x| if x == 0. { 0 } else { x.to_bits() }),
                );
                let index = new_uv.ok_or(Mismatch("UV index"))?;
                if xy
                    .into_iter()
                    .zip(other)
                    .any(|(x, y)| (f64::from(x) - f64::from(y)).abs() > 1e-6)
                    || forward.insert(key, index).is_some_and(|v| v != index)
                    || reverse.insert(index, key).is_some_and(|v| v != key)
                {
                    return Err(Mismatch("UV or seam"));
                }
            }
        }
    }
    Ok(())
}

fn check_gaussians(src: &Gaussians, live: &Gaussians, original: &Gaussians) -> Result<(), Cause> {
    use Cause::Mismatch;
    if src.sh_degree() != live.sh_degree() || src.active_count() != live.active_count() {
        return Err(Mismatch("Gaussian layout"));
    }
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    // Use the pre-edit world extent. A crop must not collapse the budget,
    // and an outlying edit must not relax its own bound.
    for row in original.active().iter() {
        let center = original.center(row).unwrap().map(f64::from);
        for i in 0..3 {
            lo[i] = lo[i].min(center[i]);
            hi[i] = hi[i].max(center[i]);
        }
    }
    let epsilon = 1e-6 * length(std::array::from_fn(|i| hi[i] - lo[i]));
    fn coefficients(g: &Gaussians) -> impl Iterator<Item = &energon_core::Column<f32>> {
        g.columns().sh_dc.iter().chain(&g.columns().sh_rest)
    }
    let close = |x: f64, y: f64| (x - y).abs() <= 1e-5 * x.abs().max(1.);
    let rotation = |g: &Gaussians, row| {
        QuaternionWxyz::from_raw(g.rotation_wxyz(row).unwrap().map(f64::from))
            .map_err(|_| Mismatch("rotation"))
    };
    for (old, new) in src.active().iter().zip(live.active().iter()) {
        let a = src.center(old).unwrap().map(f64::from);
        let b = live.center(new).unwrap().map(f64::from);
        if length(std::array::from_fn(|i| a[i] - b[i])) > epsilon {
            return Err(Mismatch("center"));
        }
        if src.opacity_logit(old) != live.opacity_logit(new) {
            return Err(Mismatch("opacity"));
        }
        if rotation(src, old)?.angular_error_deg(rotation(live, new)?) > 0.01 {
            return Err(Mismatch("rotation"));
        }
        let scales = |g: &Gaussians, row| g.log_scale(row).unwrap().map(|x| f64::from(x).exp());
        if !scales(src, old)
            .into_iter()
            .zip(scales(live, new))
            .all(|(x, y)| close(x, y))
        {
            return Err(Mismatch("scale"));
        }
        for (x, y) in coefficients(src).zip(coefficients(live)) {
            if !close(
                f64::from(x.get(old as usize).unwrap()),
                f64::from(y.get(new as usize).unwrap()),
            ) {
                return Err(Mismatch("SH"));
            }
        }
    }
    Ok(())
}
