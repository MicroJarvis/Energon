//! A private, canonical triangle stream for the GPU. Export is deliberately
//! stricter: source formats must round-trip every protected attribute.
use super::Cause;
use crate::{
    Mesh, MeshColumns,
    coord::{cross3, dot3, norm3},
};
use energon_core::Column;

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn normals_share_hemisphere(normals: [[f32; 3]; 3]) -> bool {
    let mut unit = [[0.0_f64; 3]; 3];
    for (dst, n) in unit.iter_mut().zip(normals) {
        let v = n.map(f64::from);
        let len = norm3(v);
        if !(1e-15..=1e15).contains(&len) {
            return false;
        }
        *dst = v.map(|x| x / len);
    }
    let [a, b, c] = unit;
    let separated = |axis: [f64; 3]| {
        let threshold = 1e-6 * norm3(axis);
        unit.iter().all(|&v| dot3(v, axis) > threshold)
    };
    for (p, q) in [(a, b), (b, c), (c, a)] {
        if separated([p[0] + q[0], p[1] + q[1], p[2] + q[2]]) {
            return true;
        }
    }
    let plane = cross3(sub3(b, a), sub3(c, a));
    separated(plane) || separated(plane.map(|x| -x))
}

fn derive_smooth_normals(mesh: &Mesh) -> Result<Vec<[f32; 3]>, Cause> {
    let vertex_len = mesh.columns().positions[0].len();
    let mut accum = vec![[0.0_f64; 3]; vertex_len];
    for face in mesh.faces().iter()? {
        let ids = mesh.triangle(face)?;
        for id in ids {
            mesh.vertices().require_active(id)?;
        }
        let p0 = mesh.position(ids[0])?.map(f64::from);
        let p1 = mesh.position(ids[1])?.map(f64::from);
        let p2 = mesh.position(ids[2])?.map(f64::from);
        let area_vec = cross3(sub3(p1, p0), sub3(p2, p0));
        if !area_vec.iter().all(|v| v.is_finite()) {
            continue;
        }
        for id in ids {
            let slot = &mut accum[id as usize];
            slot[0] += area_vec[0];
            slot[1] += area_vec[1];
            slot[2] += area_vec[2];
        }
    }
    Ok(accum
        .into_iter()
        .map(|v| {
            let len = norm3(v);
            if len > 1e-15 && len.is_finite() {
                [
                    (v[0] / len) as f32,
                    (v[1] / len) as f32,
                    (v[2] / len) as f32,
                ]
            } else {
                [0.0_f32; 3]
            }
        })
        .collect())
}

pub(super) fn geometry(mesh: &Mesh, shaded: bool) -> Result<Mesh, Cause> {
    mesh.verify_pages()?;
    let faces = mesh.faces().count()?;
    // The helper expands every triangle to three position/normal pairs.
    // Reject impossible uploads before allocating the expanded stream.
    if faces > (256 * 1024 * 1024) / (3 * 24) {
        return Err(Cause::ResourceLimit);
    }
    let source = mesh.columns();
    let has_authored_normals = source.corner_normals.is_some() || source.vertex_normals.is_some();
    let derived = if shaded && !has_authored_normals {
        Some(derive_smooth_normals(mesh)?)
    } else {
        None
    };
    let mut out = MeshColumns {
        vertex_normals: shaded.then(Default::default),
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
        let ids = mesh.triangle(face)?;
        let mut world_points = [[0.0_f32; 3]; 3];
        for (i, id) in ids.into_iter().enumerate() {
            mesh.vertices().require_active(id)?;
            let p = mesh.position(id)?;
            world_points[i] = std::array::from_fn(|k| (f64::from(p[k]) + shift[k]) as f32);
        }
        let tri_normals = if shaded {
            if let Some(smooth) = &derived {
                let candidate = [
                    smooth[ids[0] as usize],
                    smooth[ids[1] as usize],
                    smooth[ids[2] as usize],
                ];
                if normals_share_hemisphere(candidate) {
                    Some(candidate)
                } else {
                    let p0 = world_points[0].map(f64::from);
                    let p1 = world_points[1].map(f64::from);
                    let p2 = world_points[2].map(f64::from);
                    let fn_vec = cross3(sub3(p1, p0), sub3(p2, p0));
                    let len = norm3(fn_vec);
                    let face_n = if len > 0.0 && len.is_finite() {
                        [
                            (fn_vec[0] / len) as f32,
                            (fn_vec[1] / len) as f32,
                            (fn_vec[2] / len) as f32,
                        ]
                    } else {
                        [0.0, 0.0, 1.0]
                    };
                    Some([face_n; 3])
                }
            } else {
                let mut authored = [[0.0_f32; 3]; 3];
                for (i, id) in ids.into_iter().enumerate() {
                    // Split corners so seams never average across a shared vertex.
                    authored[i] = if let Some([x, y, z]) = &source.corner_normals {
                        let row = face as usize * 3 + i;
                        [x.get(row)?, y.get(row)?, z.get(row)?]
                    } else {
                        mesh.vertex_normal(id)?.ok_or(Cause::BadArgs)?
                    };
                }
                Some(authored)
            }
        } else {
            None
        };
        for (i, world) in world_points.into_iter().enumerate() {
            append(&mut out.positions, world)?;
            if let (Some(dst), Some(normals)) = (&mut out.vertex_normals, tri_normals) {
                append(dst, normals[i])?;
            }
            let index = out.corner_vertices.len() as u32;
            out.corner_vertices.extend_from_slice(&[index])?;
        }
    }
    Mesh::new(out).map_err(|_| Cause::BadArgs)
}
