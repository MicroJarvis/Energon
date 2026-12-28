use super::{
    MAX_LINE, MeshObjError, ObjProblem as Problem, Result, Scope, Source, decimal, geometry,
};
use crate::{
    ContractError, Mat4, Mesh, MeshColumns, SourceTransform,
    mesh::{
        MeshSource,
        frame::{Precision, length, relative, shifted_anchor},
    },
};
use energon_core::Column;
use std::{
    io::{BufRead, BufReader, Read},
    sync::Arc,
};

type Parsed<T> = std::result::Result<T, Problem>;

impl From<energon_core::StorageError> for Problem {
    fn from(error: energon_core::StorageError) -> Self {
        Self::Contract(error.into())
    }
}

fn numbers<const N: usize>(
    args: &str,
    fields: [&'static str; N],
    row: usize,
) -> Parsed<([f64; N], [f64; N])> {
    let mut tokens = args.split_whitespace();
    let mut values = [0.; N];
    let mut errors = [0.; N];
    for (i, field) in fields.into_iter().enumerate() {
        let token = tokens.next().ok_or(Problem::Missing(field))?;
        (values[i], errors[i]) = decimal::parse(token, field, row)?;
    }
    if tokens.next().is_some() {
        return Err(Problem::InvalidRecord("extra numeric component"));
    }
    Ok((values, errors))
}

#[derive(Clone, Copy)]
struct Corner {
    vertex: u32,
    uv: Option<u32>,
    normal: Option<u32>,
}

fn append<const N: usize>(
    columns: &mut [Column<f32>; N],
    values: [f32; N],
) -> std::result::Result<(), energon_core::StorageError> {
    for (col, value) in columns.iter_mut().zip(values) {
        col.extend_from_slice(&[value])?;
    }
    Ok(())
}

struct VertexInfo {
    line: usize,
    source_error: [f64; 3],
}

#[derive(Default)]
struct Reader {
    source: Source,
    columns: MeshColumns,
    world_normals: Vec<[f32; 3]>,
    vertices: Vec<VertexInfo>,
}

impl Reader {
    fn corner(&self, token: &str, corner: usize, face: usize) -> Parsed<Corner> {
        let malformed = || Problem::MalformedCorner {
            corner,
            token: token.into(),
        };
        let resolve = |s: &str, table, count: usize| {
            let raw = s.parse::<i64>().map_err(|_| malformed())?;
            // Resolve against each table as it stands on this line. Never
            // negate the signed minimum, or let a later record fix a bad index.
            let index = if raw < 0 { count as i64 + raw } else { raw - 1 };
            if !(0..count as i64).contains(&index) {
                return Err(Problem::Index {
                    table,
                    corner,
                    error: ContractError::IndexOutOfBounds {
                        element_index: face,
                        vertex_index: raw,
                        vertex_count: count,
                    },
                });
            }
            Ok(index as u32)
        };
        let mut parts = token.split('/');
        let v = parts.next().expect("one component");
        let vt = parts.next();
        let vn = parts.next();
        if parts.next().is_some() || vn == Some("") || (vt == Some("") && vn.is_none()) {
            return Err(malformed());
        }
        let vertex = resolve(v, "v", self.source.positions.len())?;
        let uv = vt
            .filter(|s| !s.is_empty())
            .map(|s| resolve(s, "vt", self.source.uv.len()))
            .transpose()?;
        let normal = vn
            .map(|s| resolve(s, "vn", self.source.normals.len()))
            .transpose()?;
        Ok(Corner { vertex, uv, normal })
    }

    fn face(&mut self, args: &str, tx: &SourceTransform) -> Parsed<()> {
        let face = self.columns.corner_vertices.len() / 3;
        if face == u32::MAX as usize / 3 {
            return Err(Problem::InvalidRecord("too many corners"));
        }
        let arity = args.split_whitespace().count();
        if arity != 3 {
            return Err(Problem::Contract(ContractError::UnsupportedFaceArity {
                face_index: face,
                arity,
            }));
        }
        let mut tokens = args
            .split_whitespace()
            .enumerate()
            .map(|(i, t)| self.corner(t, i, face));
        let tri = [
            tokens.next().unwrap()?,
            tokens.next().unwrap()?,
            tokens.next().unwrap()?,
        ];
        if face == 0 {
            if tri[0].uv.is_some() {
                self.source.vt = Some(Column::default());
                self.columns.uv_sets.push(Default::default());
            }
            if tri[0].normal.is_some() {
                self.source.vn = Some(Column::default());
                self.columns.corner_normals = Some(Default::default());
            }
        }
        for (corner, c) in tri.iter().enumerate() {
            if c.uv.is_some() != self.source.vt.is_some()
                || c.normal.is_some() != self.source.vn.is_some()
            {
                return Err(Problem::InconsistentAttributes { corner });
            }
        }
        for i in tx.transform_triangle_winding([0, 1, 2]) {
            let c = tri[i as usize];
            self.columns
                .corner_vertices
                .extend_from_slice(&[c.vertex])?;
            if let (Some(id), Some(ids)) = (c.uv, &mut self.source.vt) {
                ids.extend_from_slice(&[id])?;
                append(
                    &mut self.columns.uv_sets[0],
                    self.source.uv.get(id as usize)?.map(|v| v as f32),
                )?;
            }
            if let (Some(id), Some(ids), Some(normals)) = (
                c.normal,
                &mut self.source.vn,
                &mut self.columns.corner_normals,
            ) {
                ids.extend_from_slice(&[id])?;
                append(normals, self.world_normals[id as usize])?;
            }
        }
        let names = (self.source.names.len() - 1) as u32;
        self.columns
            .face_groups
            .get_or_insert_default()
            .extend_from_slice(&[names])?;
        Ok(())
    }

    fn record(&mut self, raw: &str, line: usize, tx: &SourceTransform) -> Parsed<()> {
        let text = raw.split('#').next().unwrap().trim();
        if text.is_empty() {
            return Ok(());
        }
        if text.contains('\0') || text.ends_with('\\') {
            return Err(Problem::InvalidRecord("NUL or line continuation"));
        }
        let (tag, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let args = args.trim();
        let check_count = |count: usize| {
            if count == u32::MAX as usize {
                Err(Problem::InvalidRecord("too many rows"))
            } else {
                Ok(count)
            }
        };
        match tag {
            "v" => {
                let row = check_count(self.source.positions.len())?;
                let (xyz, errors) = numbers(args, ["x", "y", "z"], row)?;
                self.source.positions.push(xyz)?;
                let mask = errors
                    .iter()
                    .enumerate()
                    .fold(0, |bits, (i, &error)| bits | (u32::from(error != 0.) << i));
                if mask != 0 || self.source.inexact.is_some() {
                    self.source
                        .inexact
                        .get_or_insert_with(|| Column::filled(row, 0))
                        .extend_from_slice(&[mask])?;
                }
                self.vertices.push(VertexInfo {
                    line,
                    source_error: errors,
                });
            }
            "vt" => {
                let row = check_count(self.source.uv.len())?;
                let (uv, errors) = numbers(args, ["u", "v"], row)?;
                let [du, dv] =
                    std::array::from_fn(|i| (uv[i] - f64::from(uv[i] as f32)).abs() + errors[i]);
                if du.hypot(dv) > 1e-6 {
                    return Err(Problem::Precision("vt"));
                }
                self.source.uv.push(uv)?;
            }
            "vn" => {
                let row = check_count(self.source.normals.len())?;
                let (n, _) = numbers(args, ["nx", "ny", "nz"], row)?;
                let unit = tx.source_to_world_normal(n).map_err(Problem::Contract)?;
                self.world_normals.push(unit.map(|x| x as f32));
                self.source.normals.push(n)?;
            }
            "f" => self.face(args, tx)?,
            "g" | "o" | "s" => {
                check_count(self.source.names.len())?;
                let mut state = self.source.names.last().unwrap().state.clone();
                let value: Arc<str> = args.into();
                let directive = match tag {
                    "g" => {
                        state.groups = value.clone();
                        "g"
                    }
                    "o" if !args.is_empty() => {
                        state.object = Some(value.clone());
                        "o"
                    }
                    "s" if matches!(args, "off" | "on") || args.parse::<u32>().is_ok() => {
                        state.smoothing = Some(value.clone());
                        "s"
                    }
                    _ => return Err(Problem::InvalidRecord("object or smoothing group")),
                };
                self.source.names.push(Scope {
                    declaration: Some((directive, value)),
                    state,
                });
            }
            "mtllib" | "usemtl" => {
                return Err(Problem::Material {
                    directive: if tag == "mtllib" { "mtllib" } else { "usemtl" },
                    reference: args.into(),
                });
            }
            _ => return Err(Problem::UnsupportedDirective(tag.into())),
        }
        Ok(())
    }

    fn project_positions(&mut self, frame: &mut MeshSource, auto_shift: bool) -> Result<()> {
        let first = self.source.positions.get(0)?;
        frame.anchor_source = first;
        let at = |row: usize, problem| MeshObjError::Input {
            line: self.vertices[row].line,
            problem,
        };
        if auto_shift {
            let origin = shifted_anchor(&frame.transform, first);
            frame.transform = frame
                .transform
                .clone()
                .with_origin_shift(origin)
                .map_err(|e| at(0, Problem::Contract(e)))?;
        }
        frame.anchor_local = shifted_anchor(&frame.transform, first);
        let mut precision = Precision::new();
        let mut worst = 0;
        self.columns.positions = Default::default();
        for row in 0..self.source.positions.len() {
            let source = self.source.positions.get(row)?;
            let point = relative(frame, source);
            // Keep translation and shift in the same compensated sum as
            // the coordinates. Adding back a rounded distant anchor can
            // otherwise erase an entire edge near the world origin.
            let stored = shifted_anchor(&frame.transform, source).map(|x| x as f32);
            if !stored.iter().all(|x| x.is_finite()) {
                return Err(at(row, Problem::Precision("v")));
            }
            if precision.observe_with_error(
                point,
                frame.anchor_local,
                stored,
                decimal::world_bound(frame.transform.linear(), self.vertices[row].source_error),
            ) {
                worst = row;
            }
            append(&mut self.columns.positions, stored)?;
        }
        frame.diagonal_m = precision
            .checked_diagonal()
            .ok_or_else(|| at(worst, Problem::Precision("v")))?;
        self.check_collapses()?;
        Ok(())
    }

    // A distant vertex can make the global tolerance larger than a whole
    // triangle. Never accept a newly collapsed face on that basis alone.
    fn check_collapses(&self) -> Result<()> {
        let corners = &self.columns.corner_vertices;
        for start in (0..corners.len()).step_by(3) {
            let mut indices = [0; 3];
            corners.read(start, &mut indices)?;
            if geometry::repeated_index(indices) {
                continue;
            }
            let rows = indices.map(|id| id as usize);
            let [a, b, c] = rows;
            let [x, y, z] = &self.columns.positions;
            let stored = crate::try_three(rows, |row| {
                Ok::<_, energon_core::StorageError>(
                    [x.get(row)?, y.get(row)?, z.get(row)?].map(f64::from),
                )
            })?;
            let source = crate::try_three(rows, |row| self.source.positions.get(row))?;
            let errors = rows.map(|row| self.vertices[row].source_error);
            let original = geometry::nondegenerate(source, errors);
            if original.is_none() || geometry::nondegenerate(stored, [[0.; 3]; 3]) != original {
                let row = rows
                    .into_iter()
                    .filter(|&row| self.vertices[row].source_error != [0.; 3])
                    .max()
                    .unwrap_or_else(|| a.max(b).max(c));
                return Err(MeshObjError::Input {
                    line: self.vertices[row].line,
                    problem: Problem::Precision("triangle"),
                });
            }
        }
        Ok(())
    }

    fn finish(mut self, tx: &SourceTransform, eof: usize) -> Result<Mesh> {
        for (empty, field) in [
            (self.vertices.is_empty(), "v"),
            (self.columns.corner_vertices.is_empty(), "f"),
        ] {
            if empty {
                return Err(MeshObjError::Input {
                    line: eof,
                    problem: Problem::Missing(field),
                });
            }
        }
        let mut frame = MeshSource {
            transform: tx.clone(),
            diagonal_m: 0.,
            anchor_source: [0.; 3],
            anchor_local: [0.; 3],
            obj: None,
            ply_layout: None,
            positions: None,
            normals: None,
        };
        // Keep ordinary canonical coordinates intact. Decimal OBJ positions
        // may need anchoring even under identity, unlike binary float32 PLY.
        let can_shift = tx.origin_shift() == [0.; 3];
        let auto = can_shift && tx.source_to_canonical() != Mat4::IDENTITY;
        if can_shift && !auto {
            // A distant but exactly representable set of f32 coordinates
            // can still round away a later edit as large as the tolerance.
            if self.project_positions(&mut frame, false).is_err()
                || length(frame.anchor_local) * f64::from(f32::EPSILON) > 1e-6 * frame.diagonal_m
            {
                self.project_positions(&mut frame, true)?;
            }
        } else {
            self.project_positions(&mut frame, auto)?;
        }
        self.source.automatic_shift = can_shift;
        frame.obj = Some(self.source);
        let mut mesh = Mesh::new(self.columns)
            .map_err(|_| MeshObjError::Unsupported("invalid mesh columns"))?;
        mesh.source = Arc::new(frame);
        Ok(mesh)
    }
}

/// Decode one UTF-8 OBJ with an explicit frame (identity only for known
/// canonical meters). All faces must share the same corner attribute schema.
pub fn read_mesh_obj_bytes(bytes: &[u8], tx: &SourceTransform) -> Result<Mesh> {
    read_mesh_obj_reader(bytes, tx)
}

/// Consume through EOF, limiting each physical line to 1 MiB including EOL.
pub fn read_mesh_obj_reader(input: impl Read, tx: &SourceTransform) -> Result<Mesh> {
    let mut input = BufReader::new(input);
    let mut reader = Reader::default();
    reader.source.names.push(Scope::default());
    let mut buf = Vec::new();
    for line in 1.. {
        buf.clear();
        let size = input
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut buf)?;
        if size == 0 {
            return reader.finish(tx, line);
        }
        let at = |problem| MeshObjError::Input { line, problem };
        if size > MAX_LINE {
            return Err(at(Problem::InvalidRecord("line exceeds 1 MiB")));
        }
        let text = std::str::from_utf8(&buf).map_err(|_| at(Problem::InvalidRecord("UTF-8")))?;
        reader.record(text, line, tx).map_err(at)?;
    }
    unreachable!()
}
