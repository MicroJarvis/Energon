use super::{
    MAX_LINE,
    MeshObjError::{Export, Unsupported},
    Result, Source, decimal,
};
use crate::{
    Mesh,
    mesh::frame::{affine_difference, length, project, relative},
};
use std::{
    collections::HashMap,
    io::{self, BufWriter, Write},
};

fn position(mesh: &Mesh, id: u32) -> Result<[f64; 3]> {
    let row = id as usize;
    let current = mesh.position(id).expect("active vertex");
    if !current.iter().all(|v| v.is_finite()) {
        return Err(Export {
            field: "v",
            row,
            detail: "non-finite position",
        });
    }
    let frame = &mesh.source;
    let Some(obj) = &frame.obj else {
        return Ok(current.map(f64::from));
    };
    let source = obj.positions.get(row);
    let before = project(relative(frame, source), frame.anchor_local);
    if before == current {
        // Import already budgeted both parsing and shortest-decimal output.
        return Ok(source);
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
    let point = relative(frame, edited);
    let target_error = length(std::array::from_fn(|i| {
        (f64::from(current[i]) - frame.anchor_local[i]) - point[i]
    }));
    let text_error = length(decimal::world_bound(
        tx.linear(),
        edited.map(decimal::output_bound),
    ));
    if edited == source
        || !delta_error.is_finite()
        || !target_error.is_finite()
        || !text_error.is_finite()
        || delta_error.max(target_error) + text_error > 1e-6 * frame.diagonal_m
    {
        return Err(Export {
            field: "v",
            row,
            detail: "edit exceeds source precision",
        });
    }
    Ok(edited)
}

fn write_tables(out: &mut impl Write, obj: &Source) -> io::Result<()> {
    for i in 0..obj.uv.len() {
        let [u, v] = obj.uv.get(i);
        writeln!(out, "vt {u} {v}")?;
    }
    // Mesh has no normal mutator. The immutable source direction avoids
    // amplifying f32 error through an ill-conditioned inverse normal map.
    for i in 0..obj.normals.len() {
        let [x, y, z] = obj.normals.get(i);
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
        let values = mesh.corner_uv(0, corner).expect("active UV");
        if !values.iter().all(|v| v.is_finite()) {
            return Err(Export {
                field: "vt",
                row: corner as usize,
                detail: "non-finite UV",
            });
        }
        if let (Some(obj), Some(id)) = (&mesh.source.obj, original) {
            let before = obj.uv.get(id as usize);
            if before.map(|x| x as f32) == values {
                return Ok(Some(id + 1));
            }
        }
        // Never merge distinct vt IDs, even when numerically equal. Split
        // a shared ID only for corners whose current values have changed.
        let key = (
            original.unwrap_or(corner),
            values.map(|x| if x == 0. { 0 } else { x.to_bits() }),
        );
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

/// Return a complete source-frame OBJ for the live triangles.
pub fn write_mesh_obj_bytes(mesh: &Mesh) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    write_mesh_obj_writer(mesh, &mut bytes)?;
    Ok(bytes)
}

/// Stream a source OBJ or canonical Mesh::new mesh. Discard partial output
/// on error. Never flatten multiple UV sets, materials or unnamed group IDs.
pub fn write_mesh_obj_writer(mesh: &Mesh, writer: impl Write) -> Result<()> {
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
    if mesh.faces().iter().next().is_none() {
        return Err(Unsupported("no active triangles"));
    }

    let mut out = BufWriter::new(writer);
    let mut vertices = vec![0; columns.positions[0].len()];
    for (new, id) in mesh.vertices().iter().enumerate() {
        let [x, y, z] = position(mesh, id)?;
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
    let mut normal_count = 0u32;
    let order = mesh
        .source_transform()
        .transform_triangle_winding([0, 1, 2]);
    for face in mesh.faces().iter() {
        if let Some(obj) = source {
            let next = columns
                .face_groups
                .as_ref()
                .unwrap()
                .get(face as usize)
                .unwrap();
            write_names(&mut out, obj, &mut state, next as usize)?;
        }
        let tri = mesh.triangle(face).expect("active triangle");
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
            let (vt, vn) = mesh.obj_corner_indices(corner).expect("active corner");
            let uv = uvs.reference(&mut out, mesh, corner, vt)?;
            let mut normal = vn.map(|id| id + 1);
            if source.is_none()
                && let Some(n) = mesh.corner_normal(corner).unwrap()
            {
                let [x, y, z] = mesh
                    .source_transform()
                    .world_to_source_normal(n.map(f64::from))
                    .map_err(|_| Export {
                        field: "vn",
                        row: corner as usize,
                        detail: "invalid normal",
                    })?;
                writeln!(out, "vn {x} {y} {z}")?;
                normal_count += 1;
                normal = Some(normal_count);
            }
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
    Ok(())
}
