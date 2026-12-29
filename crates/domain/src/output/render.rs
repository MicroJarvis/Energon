//! A private, canonical triangle stream for the GPU. Export is deliberately
//! stricter: source formats must round-trip every protected attribute.
use super::Cause;
use crate::{Mesh, MeshColumns};
use energon_core::Column;

pub(super) fn geometry(mesh: &Mesh, shaded: bool) -> Result<Mesh, Cause> {
    mesh.verify_pages()?;
    let faces = mesh.faces().count()?;
    // The helper expands every triangle to three position/normal pairs.
    // Reject impossible uploads before allocating the expanded stream.
    if faces > (256 * 1024 * 1024) / (3 * 24) {
        return Err(Cause::ResourceLimit);
    }
    let source = mesh.columns();
    let normals = shaded && (source.corner_normals.is_some() || source.vertex_normals.is_some());
    let mut out = MeshColumns {
        vertex_normals: normals.then(Default::default),
        ..Default::default()
    };
    let append = |columns: &mut [Column<f32>; 3], xyz: [f32; 3]| -> Result<(), Cause> {
        for (column, value) in columns.iter_mut().zip(xyz) {
            column.extend_from_slice(&[value])?;
        }
        Ok(())
    };
    let shift = mesh.source_transform().origin_shift();
    for face in mesh.faces().iter()? {
        for (i, id) in mesh.triangle(face)?.into_iter().enumerate() {
            mesh.vertices().require_active(id)?;
            let p = mesh.position(id)?;
            let world = std::array::from_fn(|k| (f64::from(p[k]) + shift[k]) as f32);
            append(&mut out.positions, world)?;
            if let Some(dst) = &mut out.vertex_normals {
                // Split corners so seams never average across a shared vertex.
                let normal = if let Some([x, y, z]) = &source.corner_normals {
                    let row = face as usize * 3 + i;
                    [x.get(row)?, y.get(row)?, z.get(row)?]
                } else {
                    mesh.vertex_normal(id)?.ok_or(Cause::BadArgs)?
                };
                append(dst, normal)?;
            }
            let index = out.corner_vertices.len() as u32;
            out.corner_vertices.extend_from_slice(&[index])?;
        }
    }
    Mesh::new(out).map_err(|_| Cause::BadArgs)
}
