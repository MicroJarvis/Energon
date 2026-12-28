use super::{
    MAX_LINE,
    MeshObjError::{Export, Unsupported},
    Result, Source, decimal, geometry, read_mesh_obj_bytes,
};
use crate::{
    Mesh,
    mesh::frame::{affine_difference, length, shifted_anchor},
};
use std::{
    collections::HashMap,
    io::{self, BufWriter, Write},
};

fn position(mesh: &Mesh, id: u32) -> Result<([f64; 3], f64)> {
    let row = id as usize;
    let current = mesh.position(id)?;
    if !current.iter().all(|v| v.is_finite()) {
        return Err(Export {
            field: "v",
            row,
            detail: "non-finite position",
        });
    }
    let frame = &mesh.source;
    let Some(obj) = &frame.obj else {
        return Ok((current.map(f64::from), 0.));
    };
    let source = obj.positions.get(row)?;
    let mask = obj
        .inexact
        .as_ref()
        .map(|bits| bits.get(row))
        .transpose()?
        .unwrap_or(0);
    let uncertainty = decimal::world_bound(
        frame.transform.linear(),
        std::array::from_fn(|i| {
            if mask & (1 << i) == 0 {
                0.
            } else {
                decimal::rounding_bound(source[i])
            }
        }),
    );
    let local = shifted_anchor(&frame.transform, source);
    let before = local.map(|x| x as f32);
    if before == current {
        let error = length(std::array::from_fn(|i| {
            (local[i] - f64::from(current[i])).abs() + uncertainty[i]
        }));
        return Ok((source, error));
    }

    // Apply only the actual edit. Keep the decimal source residual, including
    // untouched axes, even if translation dwarfs the entire asset.
    let tx = &frame.transform;
    let edited = affine_difference(
        tx.linear_inv(),
        current.map(f64::from),
        before.map(f64::from),
        source,
        [0.; 3],
    );
    let restored = affine_difference(tx.linear(), edited, source, [0.; 3], [0.; 3]);
    let delta_error = length(std::array::from_fn(|i| {
        restored[i] - (f64::from(current[i]) - f64::from(before[i]))
    }));
    let point = shifted_anchor(tx, edited);
    let target_error = length(std::array::from_fn(|i| f64::from(current[i]) - point[i]));
    let text_error = length(decimal::world_bound(
        tx.linear(),
        edited.map(decimal::output_bound),
    ));
    if edited == source
        || !delta_error.is_finite()
        || !target_error.is_finite()
        || !text_error.is_finite()
    {
        return Err(Export {
            field: "v",
            row,
            detail: "edit exceeds source precision",
        });
    }
    Ok((
        edited,
        (delta_error + length(uncertainty)).max(target_error) + text_error,
    ))
}

fn write_tables(out: &mut impl Write, obj: &Source) -> Result<()> {
    for i in 0..obj.uv.len() {
        let [u, v] = obj.uv.get(i)?;
        writeln!(out, "vt {u} {v}")?;
    }
    // Reuse immutable source directions for unchanged corners. Round-tripping
    // them through f32 can amplify error under an ill-conditioned inverse.
    for i in 0..obj.normals.len() {
        let [x, y, z] = obj.normals.get(i)?;
        writeln!(out, "vn {x} {y} {z}")?;
    }
    Ok(())
}

fn write_names(
    out: &mut impl Write,
    obj: &Source,
    previous: &mut usize,
    next: usize,
) -> io::Result<()> {
    // Appended faces can return to an earlier declaration. Replay the
    // complete effective state, since the last declaration may be only a
    // group change under a different object and smoothing scope.
    if next < *previous {
        let state = &obj.names[next].state;
        if let Some(name) = &state.object {
            writeln!(out, "o {name}")?;
        }
        if let Some(smoothing) = &state.smoothing {
            writeln!(out, "s {smoothing}")?;
        }
        writeln!(out, "g {}", state.groups)?;
        *previous = next;
    }
    while *previous < next {
        *previous += 1;
        if let Some((tag, value)) = &obj.names[*previous].declaration {
            write!(out, "{tag}")?;
            if !value.is_empty() {
                write!(out, " {value}")?;
            }
            // Only a final, unterminated declaration can occupy the entire
            // physical line. Normalizing whitespace never increases its size.
            if tag.len() + usize::from(!value.is_empty()) + value.len() < MAX_LINE {
                writeln!(out)?;
            }
        }
    }
    Ok(())
}

struct UvTable {
    count: u32,
    edits: HashMap<(u32, [u32; 2]), u32>,
}

impl UvTable {
    fn reference(
        &mut self,
        out: &mut impl Write,
        mesh: &Mesh,
        corner: u32,
        original: Option<u32>,
    ) -> Result<Option<u32>> {
        if mesh.columns().uv_sets.is_empty() {
            return Ok(None);
        }
        let values = mesh.corner_uv(0, corner)?;
        if !values.iter().all(|v| v.is_finite()) {
            return Err(Export {
                field: "vt",
                row: corner as usize,
                detail: "non-finite UV",
            });
        }
        if let (Some(obj), Some(id)) = (&mesh.source.obj, original) {
            let before = obj.uv.get(id as usize)?;
            if before.map(|x| x as f32) == values {
                return Ok(Some(id + 1));
            }
        }
        // Never merge distinct vt IDs, even when numerically equal. Split
        // a shared ID only for corners whose current values have changed.
        let key = (original.unwrap_or(corner), super::value_key(values));
        if let Some(id) = self.edits.get(&key) {
            return Ok(Some(*id));
        }
        self.count = self
            .count
            .checked_add(1)
            .ok_or(Unsupported("too many UVs"))?;
        let [u, v] = values.map(f64::from);
        if decimal::output_bound(u).hypot(decimal::output_bound(v)) > 1e-6 {
            return Err(Export {
                field: "vt",
                row: corner as usize,
                detail: "edit exceeds decimal UV precision",
            });
        }
        writeln!(out, "vt {u} {v}")?;
        if original.is_some() {
            self.edits.insert(key, self.count);
        }
        Ok(Some(self.count))
    }
}

struct NormalTable {
    count: u32,
    edits: HashMap<(u32, [u32; 3]), u32>,
}

impl NormalTable {
    fn reference(
        &mut self,
        out: &mut impl Write,
        mesh: &Mesh,
        corner: u32,
        original: Option<u32>,
    ) -> Result<Option<u32>> {
        if !mesh.normals_edited && mesh.source.obj.is_some() {
            return Ok(original.map(|id| id + 1));
        }
        let Some(n) = mesh.corner_normal(corner)? else {
            return Ok(None);
        };
        let invalid = |_| Export {
            field: "vn",
            row: corner as usize,
            detail: "invalid normal",
        };
        let frame = mesh.source_transform();
        if let (Some(obj), Some(id)) = (&mesh.source.obj, original) {
            let before = frame
                .source_to_world_normal(obj.normals.get(id as usize)?)
                .map_err(invalid)?;
            if before.map(|x| x as f32) == n {
                return Ok(Some(id + 1));
            }
        }
        let key = (original.unwrap_or(corner), super::value_key(n));
        if let Some(id) = self.edits.get(&key) {
            return Ok(Some(*id));
        }
        let source = frame
            .world_to_source_normal(n.map(f64::from))
            .map_err(invalid)?;
        let restored = frame.source_to_world_normal(source).map_err(invalid)?;
        let unit = crate::coord::normalize3(n.map(f64::from)).map_err(invalid)?;
        if crate::coord::dot3(unit, restored) < 0.1_f64.to_radians().cos() {
            return Err(Export {
                field: "vn",
                row: corner as usize,
                detail: "normal exceeds source precision",
            });
        }
        self.count = self
            .count
            .checked_add(1)
            .ok_or(Unsupported("too many normals"))?;
        let [x, y, z] = source;
        writeln!(out, "vn {x} {y} {z}")?;
        if original.is_some() {
            self.edits.insert(key, self.count);
        }
        Ok(Some(self.count))
    }
}

/// Return a complete source-frame OBJ for the live triangles.
pub fn write_mesh_obj_bytes(mesh: &Mesh) -> Result<Vec<u8>> {
    energon_core::transaction::Asset::verify_pages(mesh)?;
    let mut bytes = Vec::new();
    let (row, error) = emit(mesh, &mut bytes)?;
    // Validate the actual decimal tokens, live box and new anchor using
    // the caller's original frame. This also covers unedited survivors.
    let mut tx = mesh.source_transform().clone();
    if mesh
        .source
        .obj
        .as_ref()
        .is_some_and(|obj| obj.automatic_shift)
    {
        tx = tx.with_origin_shift([0.; 3]).map_err(|_| Export {
            field: "v",
            row: 0,
            detail: "invalid source shift",
        })?;
    }
    let live = read_mesh_obj_bytes(&bytes, &tx)?;
    // Compaction may tighten the budget, but an edit must never enlarge
    // its own tolerance. Mesh::new has no imported frame to cap it with.
    let live_diagonal = live.source.diagonal_m;
    let capped = mesh.source.obj.is_some() && mesh.source.diagonal_m < live_diagonal;
    let epsilon = 1e-6
        * if capped {
            mesh.source.diagonal_m
        } else {
            live_diagonal
        };
    if !error.is_finite() || error > epsilon {
        return Err(Export {
            field: "v",
            row,
            detail: if capped {
                "position exceeds import precision"
            } else {
                "position exceeds live precision"
            },
        });
    }
    for (old, new) in mesh.vertices().iter()?.zip(live.vertices().iter()?) {
        let difference = affine_difference(
            crate::Mat3::IDENTITY,
            mesh.position(old)?.map(f64::from),
            live.position(new)?.map(f64::from),
            mesh.source_transform().origin_shift(),
            live.source_transform().origin_shift(),
        );
        let distance = length(difference);
        if !distance.is_finite() || distance > epsilon {
            return Err(Export {
                field: "v",
                row: old as usize,
                detail: "round trip exceeds position precision",
            });
        }
    }
    // A proven flat triangle is valid input, but only if it was already
    // flat in the edited columns before conversion to source coordinates.
    let area = |m: &Mesh, face| -> Result<Option<bool>> {
        let indices = m.triangle(face)?;
        if geometry::repeated_index(indices) {
            return Ok(Some(false));
        }
        let vertices = crate::try_three(indices, |id| m.position(id))?.map(|p| p.map(f64::from));
        Ok(geometry::nondegenerate(vertices, [[0.; 3]; 3]))
    };
    for (old, new) in mesh.faces().iter()?.zip(live.faces().iter()?) {
        let before = area(mesh, old)?;
        if before.is_none() || before != area(&live, new)? {
            return Err(Export {
                field: "f",
                row: old as usize,
                detail: "triangle precision",
            });
        }
    }
    Ok(bytes)
}

/// Stage and validate the full OBJ before writing. Discard partial output
/// on I/O failure. No bytes are sent if validation fails.
pub fn write_mesh_obj_writer(mesh: &Mesh, mut writer: impl Write) -> Result<()> {
    writer.write_all(&write_mesh_obj_bytes(mesh)?)?;
    writer.flush()?;
    Ok(())
}

fn emit(mesh: &Mesh, writer: impl Write) -> Result<(usize, f64)> {
    if mesh.has_protected_metadata() {
        return Err(Unsupported(
            "cannot preserve mesh nodes, materials or marked seams",
        ));
    }
    let columns = mesh.columns();
    let source = mesh.source.obj.as_ref();
    if mesh.source.ply_layout.is_some()
        || columns.vertex_rgb.is_some()
        || columns.vertex_normals.is_some()
        || columns.uv_sets.len() > 1
        || columns.face_materials.is_some()
        || (source.is_none() && columns.face_groups.is_some())
    {
        return Err(Unsupported(
            "cannot preserve source layout or mesh attributes",
        ));
    }
    if mesh.faces().iter()?.next().is_none() {
        return Err(Unsupported("no active triangles"));
    }

    let mut out = BufWriter::new(writer);
    let mut vertices = vec![0; columns.positions[0].len()];
    let mut worst = (0, 0.);
    for (new, id) in mesh.vertices().iter()?.enumerate() {
        let ([x, y, z], error) = position(mesh, id)?;
        if error > worst.1 {
            worst = (id as usize, error);
        }
        writeln!(out, "v {x} {y} {z}")?;
        vertices[id as usize] = new as u32 + 1;
    }
    if let Some(obj) = source {
        write_tables(&mut out, obj)?;
    }

    let mut state = 0;
    let mut uvs = UvTable {
        count: source.map_or(0, |obj| obj.uv.len() as u32),
        edits: HashMap::new(),
    };
    let mut normals = NormalTable {
        count: source.map_or(0, |obj| obj.normals.len() as u32),
        edits: HashMap::new(),
    };
    let order = mesh
        .source_transform()
        .transform_triangle_winding([0, 1, 2]);
    for face in mesh.faces().iter()? {
        if let Some(obj) = source {
            let Some(groups) = columns.face_groups.as_ref() else {
                return Err(Unsupported("OBJ source is missing face groups"));
            };
            let next = groups.get(face as usize)?;
            write_names(&mut out, obj, &mut state, next as usize)?;
        }
        let tri = mesh.triangle(face)?;
        let mut refs = [(0, None, None); 3];
        for (slot, offset) in refs.iter_mut().zip(order) {
            let corner = face * 3 + offset;
            let vertex = vertices[tri[offset as usize] as usize];
            if vertex == 0 {
                return Err(Export {
                    field: "f",
                    row: face as usize,
                    detail: "deleted vertex",
                });
            }
            let (vt, vn) = mesh.obj_corner_indices(corner)?;
            let uv = uvs.reference(&mut out, mesh, corner, vt)?;
            let normal = normals.reference(&mut out, mesh, corner, vn)?;
            *slot = (vertex, uv, normal);
        }
        write!(out, "f")?;
        for (vertex, uv, normal) in refs {
            write!(out, " {vertex}")?;
            if uv.is_some() || normal.is_some() {
                write!(out, "/")?;
            }
            if let Some(id) = uv {
                write!(out, "{id}")?;
            }
            if let Some(id) = normal {
                write!(out, "/{id}")?;
            }
        }
        writeln!(out)?;
    }
    if let Some(obj) = source {
        write_names(&mut out, obj, &mut state, obj.names.len() - 1)?;
    }
    out.flush()?;
    Ok(worst)
}
