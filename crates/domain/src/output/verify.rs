//! Keep the expected representation AND the immutable source rows. An exact
//! byte comparison catches even sub-tolerance changes on disk. Comparing the
//! decoded values with the snapshot also detects losses in the encoder.
use super::{Cause, Format};
use crate::{
    Gaussians, Mat3, Mesh, Object, QuaternionWxyz,
    coord::{dot3, normalize3},
    gaussian_ply::GaussianImport,
    mesh::frame::{affine_difference, length},
    parse_ply_header, read_gaussian_ply_bytes, read_mesh_glb_bytes, read_mesh_obj_bytes,
    read_mesh_ply_bytes,
    spz::decode_spz,
    write_gaussian_ply_document_bytes, write_mesh_glb_bytes, write_mesh_obj_bytes,
    write_mesh_ply_bytes, write_spz_bytes,
};
use energon_core::{Handle, transaction::Root};
use std::collections::HashMap;

enum Expected<'a> {
    MeshPly(&'a Mesh),
    RenderMesh(Box<Mesh>),
    MeshObj(&'a Mesh),
    MeshGlb(&'a Mesh),
    ObjBundle(&'a Mesh, &'a crate::obj::ObjBundle),
    GaussianPly(&'a Gaussians, &'a GaussianImport),
    GaussianSpz(&'a Gaussians),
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
            (Object::Mesh(m), Format::RenderMesh { shaded }) => {
                let geometry = super::render::geometry(m, shaded)?;
                let bytes = write_mesh_ply_bytes(&geometry).map_err(unsupported)?;
                (bytes, Expected::RenderMesh(Box::new(geometry)))
            }
            (Object::Mesh(m), Format::MeshPly) => (
                write_mesh_ply_bytes(m).map_err(|e| match e {
                    crate::MeshPlyError::Storage(error) => Cause::Storage(error),
                    other => unsupported(other),
                })?,
                Expected::MeshPly(m),
            ),
            (Object::Mesh(m), Format::MeshObj) => (
                write_mesh_obj_bytes(m).map_err(|e| match e {
                    crate::MeshObjError::Storage(error) => Cause::Storage(error),
                    other => unsupported(other),
                })?,
                Expected::MeshObj(m),
            ),
            (Object::Mesh(m), Format::MeshGlb) => (
                write_mesh_glb_bytes(m).map_err(unsupported)?,
                Expected::MeshGlb(m),
            ),
            (Object::Mesh(m), Format::ObjBundle(bundle)) => (
                bundle.encode(m).map_err(|e| match e {
                    crate::MeshObjError::Io(e) => Cause::from(e),
                    other => unsupported(other),
                })?,
                Expected::ObjBundle(m, bundle),
            ),
            (Object::Gaussians(g), Format::GaussianPly(source)) => {
                let import = source.import_for(g).ok_or(Cause::BadArgs)?;
                if import.transform.is_none() || !import.diagonal_m.is_finite() {
                    return Err(Cause::BadArgs);
                }
                let mut doc = source.clone();
                doc.gaussians = g.clone();
                let bytes =
                    write_gaussian_ply_document_bytes(&doc, &Default::default()).map_err(|e| {
                        match e {
                            crate::ContractError::Storage(error) => Cause::Storage(error),
                            other => unsupported(other),
                        }
                    })?;
                // C4 can read additional scalar properties that the column
                // store does not retain. Refuse to silently drop any of them.
                let output = parse_ply_header(&bytes).map_err(unsupported)?;
                let fields = &output.element("vertex").ok_or(Cause::BadArgs)?.properties;
                let original = import.header.element("vertex").ok_or(Cause::BadArgs)?;
                if let Some(missing) = original.properties.iter().find(|p| !fields.contains(p)) {
                    return Err(unsupported(format!(
                        "cannot preserve Gaussian property {}",
                        missing.name()
                    )));
                }
                (bytes, Expected::GaussianPly(g, import))
            }
            (Object::Gaussians(g), Format::GaussianSpz) => (
                write_spz_bytes(g).map_err(unsupported)?,
                Expected::GaussianSpz(g),
            ),
            _ => return Err(Cause::BadArgs),
        };
        Ok(Self { bytes, expected })
    }

    pub fn bundle(&self) -> Option<super::bundle::Prepared<'_>> {
        if let Expected::ObjBundle(mesh, source) = self.expected {
            Some(super::bundle::Prepared {
                mesh,
                source,
                obj: &self.bytes,
            })
        } else {
            None
        }
    }

    pub fn verify(&self, actual: &[u8]) -> Result<(), Cause> {
        use Cause::Mismatch;
        if actual.len() != self.bytes.len() {
            return Err(Mismatch("length"));
        }
        match self.expected {
            Expected::RenderMesh(ref geometry) => {
                let live = read_mesh_ply_bytes(actual, geometry.source_transform())
                    .map_err(|_| Mismatch("render mesh"))?;
                check_mesh(geometry, &live)?;
            }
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
            Expected::MeshGlb(mesh) => {
                let live = read_mesh_glb_bytes(actual).map_err(|_| Mismatch("GLB"))?;
                check_mesh_glb(mesh, &live)?;
                if Some(mesh.nodes().unwrap_or(&crate::glb::default_nodes())) != live.nodes()
                    || mesh.materials() != live.materials()
                    || mesh.glb_resources != live.glb_resources
                {
                    return Err(Mismatch("GLB metadata"));
                }
            }
            Expected::ObjBundle(..) => return Err(Mismatch("expected directory")),
            Expected::GaussianPly(g, import) => {
                // No frame override: require the exported header to stand on its own.
                let doc = read_gaussian_ply_bytes(actual, &Default::default())
                    .map_err(|_| Mismatch("Gaussian PLY"))?;
                if doc.source_transform() != import.transform.as_ref()
                    || doc.gaussians.origin_shift() != g.origin_shift()
                {
                    return Err(Mismatch("Gaussian frame"));
                }
                check_gaussians(g, &doc.gaussians, import.diagonal_m)?;
            }
            Expected::GaussianSpz(g) => {
                let (header, live) = decode_spz(actual).map_err(|_| Mismatch("SPZ"))?;
                if live.sh_degree() != g.sh_degree() || live.active_count()? != g.active_count()? {
                    return Err(Mismatch("SPZ layout"));
                }
                for (old, new) in g.active().iter()?.zip(live.active().iter()?) {
                    let (a, sa) = g.world_parts(old).map_err(|_| Mismatch("SPZ center"))?;
                    let (b, sb) = live.world_parts(new).map_err(|_| Mismatch("SPZ center"))?;
                    for axis in 0..3 {
                        let step = 1.0 / (1_u64 << header.fractional_bits) as f64;
                        if (a[axis] + sa[axis] - b[axis] - sb[axis]).abs() > 0.5 * step + 1e-6 {
                            return Err(Mismatch("SPZ center"));
                        }
                    }
                }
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

pub(super) fn check_mesh(src: &Mesh, live: &Mesh) -> Result<(), Cause> {
    use Cause::Mismatch;
    let a = src.columns();
    let b = live.columns();
    if src.vertices().count()? != b.positions[0].len()
        || src.faces().count()? * 3 != b.corner_vertices.len()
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
    for (old, new) in src.vertices().iter()?.zip(live.vertices().iter()?) {
        remap[old as usize] = new;
        let delta = affine_difference(
            Mat3::IDENTITY,
            src.position(old)?.map(f64::from),
            live.position(new)?.map(f64::from),
            src.source_transform().origin_shift(),
            live.source_transform().origin_shift(),
        );
        let distance = length(delta);
        if !distance.is_finite() || distance > 1e-6 * diagonal {
            return Err(Mismatch("position"));
        }
        if src.vertex_rgb(old)? != live.vertex_rgb(new)? {
            return Err(Mismatch("RGB"));
        }
        if !normal_matches(src.vertex_normal(old)?, live.vertex_normal(new)?) {
            return Err(Mismatch("vertex normal"));
        }
    }
    // Shared vt and vn rows may split on edit. Prove a one-to-one mapping
    // of surviving (original index, edited value) pairs to decoded indices.
    let mut forward = HashMap::new();
    let mut reverse = HashMap::new();
    let mut normal_forward = HashMap::new();
    let mut normal_reverse = HashMap::new();
    for (old, new) in src.faces().iter()?.zip(live.faces().iter()?) {
        if src.triangle(old)?.map(|v| remap[v as usize]) != live.triangle(new)? {
            return Err(Mismatch("triangle"));
        }
        if src.source.obj.is_some() && src.obj_names(old)? != live.obj_names(new)? {
            return Err(Mismatch("OBJ names"));
        }
        for i in 0..3 {
            let (p, q) = (old * 3 + i, new * 3 + i);
            let normal = src.corner_normal(p)?;
            if !normal_matches(normal, live.corner_normal(q)?) {
                return Err(Mismatch("corner normal"));
            }
            let (uv, n) = src.obj_corner_indices(p)?;
            let (new_uv, new_n) = live.obj_corner_indices(q)?;
            if src.source.obj.is_some() && !src.normals_edited {
                if n != new_n {
                    return Err(Mismatch("normal seam"));
                }
            } else if let Some(value) = normal {
                let key = (n.unwrap_or(p), crate::obj::value_key(value));
                let index = new_n.ok_or(Mismatch("normal index"))?;
                if normal_forward
                    .insert(key, index)
                    .is_some_and(|v| v != index)
                    || normal_reverse.insert(index, key).is_some_and(|v| v != key)
                {
                    return Err(Mismatch("normal seam"));
                }
            }
            if !a.uv_sets.is_empty() {
                let xy = src.corner_uv(0, p)?;
                let other = live.corner_uv(0, q)?;
                let key = (uv.unwrap_or(p), crate::obj::value_key(xy));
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

fn check_mesh_glb(src: &Mesh, live: &Mesh) -> Result<(), Cause> {
    use Cause::Mismatch;
    if src.faces().count()? != live.faces().count()?
        || src.columns().uv_sets.len() != live.columns().uv_sets.len()
        || (src.columns().corner_normals.is_some() || src.columns().vertex_normals.is_some())
            != live.columns().corner_normals.is_some()
    {
        return Err(Mismatch("GLB layout"));
    }
    let tolerance = 1e-6 * live.source.diagonal_m;
    for (sf, lf) in src.faces().iter()?.zip(live.faces().iter()?) {
        if src.face_material(sf)? != live.face_material(lf)? {
            return Err(Mismatch("GLB material partition"));
        }
        for i in 0..3 {
            let sc = sf * 3 + i;
            let lc = lf * 3 + i;
            let sp = src.position(src.corner_vertex(sc)?)?;
            let lp = live.position(live.corner_vertex(lc)?)?;
            let distance = length(affine_difference(
                Mat3::IDENTITY,
                sp.map(f64::from),
                lp.map(f64::from),
                src.source_transform().origin_shift(),
                live.source_transform().origin_shift(),
            ));
            if !distance.is_finite() || distance > tolerance {
                return Err(Mismatch("GLB position"));
            }
            if !src.columns().uv_sets.is_empty()
                && src.corner_uv(0, sc)? != live.corner_uv(0, lc)?
            {
                return Err(Mismatch("GLB UV"));
            }
            let normal = src
                .corner_normal(sc)?
                .or(src.vertex_normal(src.corner_vertex(sc)?)?);
            if !normal_matches(normal, live.corner_normal(lc)?) {
                return Err(Mismatch("GLB normal"));
            }
        }
    }
    Ok(())
}

pub(super) fn check_gaussians(
    src: &Gaussians,
    live: &Gaussians,
    diagonal_m: f64,
) -> Result<(), Cause> {
    use Cause::Mismatch;
    if src.sh_degree() != live.sh_degree() || src.active_count()? != live.active_count()? {
        return Err(Mismatch("Gaussian layout"));
    }
    let epsilon = 1e-6 * diagonal_m;
    fn coefficients(g: &Gaussians) -> impl Iterator<Item = &energon_core::Column<f32>> {
        g.columns().sh_dc.iter().chain(&g.columns().sh_rest)
    }
    let close = |x: f64, y: f64| (x - y).abs() <= 1e-5 * x.abs().max(1.);
    let rotation = |g: &Gaussians, row| {
        QuaternionWxyz::from_raw(g.rotation_wxyz(row)?.map(f64::from))
            .map_err(|_| Mismatch("rotation"))
    };
    for (old, new) in src.active().iter()?.zip(live.active().iter()?) {
        let (a, shift_a) = src.world_parts(old)?;
        let (b, shift_b) = live.world_parts(new)?;
        let distance = length(affine_difference(Mat3::IDENTITY, a, b, shift_a, shift_b));
        if !distance.is_finite() || distance > epsilon {
            return Err(Mismatch("center"));
        }
        if src.opacity_logit(old)? != live.opacity_logit(new)? {
            return Err(Mismatch("opacity"));
        }
        if rotation(src, old)?.angular_error_deg(rotation(live, new)?) > 0.01 {
            return Err(Mismatch("rotation"));
        }
        let scales = |g: &Gaussians, row| g.log_scale(row).map(|v| v.map(|x| f64::from(x).exp()));
        if !scales(src, old)?
            .into_iter()
            .zip(scales(live, new)?)
            .all(|(x, y)| close(x, y))
        {
            return Err(Mismatch("scale"));
        }
        for (x, y) in coefficients(src).zip(coefficients(live)) {
            if !close(
                f64::from(x.get(old as usize)?),
                f64::from(y.get(new as usize)?),
            ) {
                return Err(Mismatch("SH"));
            }
        }
    }
    Ok(())
}
