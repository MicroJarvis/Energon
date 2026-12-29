//! ASCII and little-endian triangle PLY. The caller supplies the source frame separately.
//! Input must be stable and seekable so counts and indices can be checked first.
mod input;
use super::{
    PlyAssetKind, PlyElement, PlyHeader, PlyProperty, PlyScalarType as Ty, PlyShPolicy,
    classify_ply_header, find_scalar_offset, parse_ply_header, read_f32_le, read_int_le,
    read_uint_le,
};
use crate::mesh::frame::{Precision, affine_difference, length, project, relative, shifted_anchor};
use crate::{ContractError, Mat3, Mat4, Mesh, MeshColumns, SourceTransform, mesh::MeshSource};
use energon_core::Column;
use std::{
    fmt,
    io::{self, BufRead, BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write},
    sync::Arc,
};

#[derive(Debug)]
pub enum MeshPlyError {
    Storage(energon_core::StorageError),
    Contract(ContractError),
    Io(io::Error),
    Unsupported(&'static str),
    ResourceLimit,
}

impl From<ContractError> for MeshPlyError {
    fn from(error: ContractError) -> Self {
        Self::Contract(error)
    }
}

impl From<io::Error> for MeshPlyError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl fmt::Display for MeshPlyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contract(e) => e.fmt(f),
            Self::Storage(e) => write!(f, "storage: {e:?}"),
            Self::Io(e) => e.fmt(f),
            Self::ResourceLimit => f.write_str("vertex or corner count exceeds u32"),
            Self::Unsupported(detail) => write!(f, "unsupported Mesh PLY: {detail}"),
        }
    }
}

impl std::error::Error for MeshPlyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Contract(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::Storage(_) | Self::ResourceLimit | Self::Unsupported(_) => None,
        }
    }
}

use MeshPlyError::Unsupported;
type Result<T> = std::result::Result<T, MeshPlyError>;

const XYZ: [&str; 3] = ["x", "y", "z"];
const NORMAL: [&str; 3] = ["nx", "ny", "nz"];
const RGB: [&str; 3] = ["red", "green", "blue"];

fn offsets(vertex: &PlyElement, [x, y, z]: [&str; 3]) -> Result<[usize; 3]> {
    Ok([
        find_scalar_offset(vertex, x)?,
        find_scalar_offset(vertex, y)?,
        find_scalar_offset(vertex, z)?,
    ])
}

#[derive(Clone, Copy)]
pub(crate) struct Layout {
    vertices: usize,
    faces: usize,
    stride: usize,
    xyz: [usize; 3],
    normals: Option<[usize; 3]>,
    rgb: Option<[usize; 3]>,
    count: Ty,
    index: Ty,
}

impl Layout {
    fn parse(header: &PlyHeader) -> Result<Self> {
        if classify_ply_header(header, PlyShPolicy::M0Strict)? != PlyAssetKind::Mesh {
            return Err(Unsupported("expected a mesh"));
        }
        let [vertex, face] = header.elements.as_slice() else {
            return Err(Unsupported("expected only vertex and face elements"));
        };
        if vertex.name != "vertex" || face.name != "face" {
            return Err(Unsupported("vertex must precede face"));
        }
        if vertex.count > u32::MAX as usize || face.count > u32::MAX as usize / 3 {
            return Err(MeshPlyError::ResourceLimit);
        }
        let mut normals = false;
        let mut rgb = false;
        for prop in &vertex.properties {
            match prop {
                PlyProperty::Scalar {
                    ty: Ty::Float,
                    name,
                } if XYZ.contains(&name.as_str()) => {}
                PlyProperty::Scalar {
                    ty: Ty::Float,
                    name,
                } if NORMAL.contains(&name.as_str()) => normals = true,
                PlyProperty::Scalar {
                    ty: Ty::UChar,
                    name,
                } if RGB.contains(&name.as_str()) => rgb = true,
                _ => return Err(Unsupported("unsupported vertex property or type")),
            }
        }
        let [
            PlyProperty::List {
                count_ty, item_ty, ..
            },
        ] = face.properties.as_slice()
        else {
            return Err(Unsupported("expected only the vertex_indices list"));
        };
        if !matches!(count_ty, Ty::UChar | Ty::UShort | Ty::UInt)
            || matches!(item_ty, Ty::Float | Ty::Double)
        {
            return Err(Unsupported("expected unsigned count and integer indices"));
        }
        Ok(Self {
            vertices: vertex.count,
            faces: face.count,
            stride: vertex
                .fixed_stride()
                .ok_or(Unsupported("only scalar properties"))?,
            xyz: offsets(vertex, XYZ)?,
            normals: normals.then(|| offsets(vertex, NORMAL)).transpose()?,
            rgb: rgb.then(|| offsets(vertex, RGB)).transpose()?,
            count: *count_ty,
            index: *item_ty,
        })
    }

    fn face_stride(&self) -> usize {
        self.count.byte_size() + 3 * self.index.byte_size()
    }

    fn check_length(&self, actual: u64) -> Result<u64> {
        let vertex_bytes = self.vertices as u64 * self.stride as u64;
        let expected = vertex_bytes + self.faces as u64 * self.face_stride() as u64;
        let size = |n| usize::try_from(n).map_err(|_| Unsupported("payload exceeds address space"));
        let expected_bytes = size(expected)?;
        if actual != expected {
            return Err(ContractError::TruncatedPayload {
                expected_bytes,
                actual_bytes: size(actual)?,
            }
            .into());
        }
        Ok(vertex_bytes)
    }

    fn triangle(&self, bytes: &[u8], face: usize) -> Result<[u32; 3]> {
        let arity = read_uint_le(bytes, 0, self.count)?;
        if arity != 3 {
            return Err(ContractError::UnsupportedFaceArity {
                face_index: face,
                arity,
            }
            .into());
        }
        let mut tri = [0; 3];
        for (i, slot) in tri.iter_mut().enumerate() {
            let offset = self.count.byte_size() + i * self.index.byte_size();
            let idx = read_int_le(bytes, offset, self.index)?;
            if idx < 0 || idx as usize >= self.vertices {
                return Err(ContractError::IndexOutOfBounds {
                    element_index: face,
                    vertex_index: idx,
                    vertex_count: self.vertices,
                }
                .into());
            }
            *slot = idx as u32;
        }
        Ok(tri)
    }
}

fn read_header(input: &mut impl BufRead) -> Result<(PlyHeader, bool)> {
    let mut bytes = Vec::new();
    let mut limited = input.take(1024 * 1024);
    loop {
        let start = bytes.len();
        if limited.read_until(b'\n', &mut bytes)? == 0
            || matches!(&bytes[start..], b"end_header\n" | b"end_header\r\n")
        {
            return input::header(&bytes);
        }
    }
}

fn finite(v: [f32; 3], fields: [&'static str; 3], row: usize) -> Result<[f32; 3]> {
    for (component, field) in v.into_iter().zip(fields) {
        if !component.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field,
                index: Some(row),
            }
            .into());
        }
    }
    Ok(v)
}

fn append(columns: &mut [Column<f32>; 3], values: [f32; 3]) -> Result<()> {
    for (column, value) in columns.iter_mut().zip(values) {
        column.extend_from_slice(&[value])?;
    }
    Ok(())
}

/// Read one complete file. Pass identity only for known canonical, meter-scale data.
pub fn read_mesh_ply_bytes(bytes: &[u8], transform: &SourceTransform) -> Result<Mesh> {
    read_mesh_ply_reader(Cursor::new(bytes), transform)
}

/// Read from the current position to EOF. The header is limited to 1 MiB.
/// When converting frames without an explicit shift, anchor at the first vertex.
/// Use Mesh::source_transform to recover the actual origin after import.
pub fn read_mesh_ply_reader(input: impl Read + Seek, transform: &SourceTransform) -> Result<Mesh> {
    let mut input = BufReader::new(input);
    let (header, ascii) = read_header(&mut input)?;
    let (attributes, layout) = input::Attributes::parse(&header)?;
    if ascii {
        let binary = input::ascii(input, &header, layout)?;
        return decode(Cursor::new(binary), transform, attributes, layout);
    }
    decode(input, transform, attributes, layout)
}

fn decode(
    mut input: impl Read + Seek,
    transform: &SourceTransform,
    attributes: input::Attributes,
    layout: Layout,
) -> Result<Mesh> {
    let start = input.stream_position()?;
    let end = input.seek(SeekFrom::End(0))?;
    let actual = end
        .checked_sub(start)
        .ok_or(Unsupported("file changed during read"))?;
    let vertex_bytes = layout.check_length(actual)?;
    input.seek(SeekFrom::Start(start + vertex_bytes))?;

    // Check all corners before decoding any vertex attributes. Grow only as
    // records arrive, even for sparse or unexpectedly shortened files.
    let mut columns = MeshColumns {
        vertex_normals: layout.normals.map(|_| Default::default()),
        vertex_rgb: layout.rgb.map(|_| Column::default()),
        ..Default::default()
    };
    let mut face = [0; 16];
    for i in 0..layout.faces {
        input.read_exact(&mut face[..layout.face_stride()])?;
        let tri = layout.triangle(&face, i)?;
        columns
            .corner_vertices
            .extend_from_slice(&transform.transform_triangle_winding(tri))?;
    }

    input.seek(SeekFrom::Start(start))?;
    let converted =
        transform.source_to_canonical() != Mat4::IDENTITY || transform.origin_shift() != [0.; 3];
    let mut source = MeshSource {
        transform: transform.clone(),
        diagonal_m: 0.,
        anchor_source: [0.; 3],
        anchor_local: [0.; 3],
        obj: None,
        ply_layout: (attributes.uv.is_none() && attributes.doubles.is_empty()).then_some(layout),
        positions: converted.then(Default::default),
        normals: (layout.normals.is_some() && transform.linear() != Mat3::IDENTITY)
            .then(Default::default),
    };
    let mut precision = Precision::new();
    let mut record = [0; 67]; // 8 doubles and RGB
    let mut uv = Vec::new();
    let mut source_precision = Precision::new();
    for row in 0..layout.vertices {
        input.read_exact(&mut record[..layout.stride])?;
        let read = |offset| attributes.scalar(&record, offset) as f32;
        let xyz = finite(layout.xyz.map(read), XYZ, row)?;
        if !attributes.doubles.is_empty() {
            source_precision.observe(
                layout.xyz.map(|o| attributes.scalar(&record, o)),
                [0.; 3],
                xyz,
            );
        }
        if let Some(offsets) = attributes.uv {
            let pair = offsets.map(read);
            if !pair.iter().all(|v| v.is_finite()) {
                return Err(Unsupported("invalid UV"));
            }
            uv.push(pair);
        }
        let stored = if converted {
            if row == 0 {
                source.anchor_source = xyz.map(f64::from);
                if transform.origin_shift() == [0.; 3] {
                    let origin = shifted_anchor(transform, source.anchor_source);
                    source.transform = transform.clone().with_origin_shift(origin)?;
                }
                source.anchor_local = shifted_anchor(&source.transform, source.anchor_source);
            }
            let Some(positions) = source.positions.as_mut() else {
                return Err(Unsupported("converted positions are unavailable"));
            };
            append(positions, xyz)?;
            let point = relative(&source, xyz.map(f64::from));
            let offset = source.anchor_local;
            let stored = finite(project(point, offset), XYZ, row)?;
            precision.observe(point, offset, stored);
            stored
        } else {
            xyz
        };
        append(&mut columns.positions, stored)?;
        if let (Some(offsets), Some(normals)) = (layout.normals, &mut columns.vertex_normals) {
            let n = finite(offsets.map(read), NORMAL, row)?;
            let unit = transform.source_to_world_normal(n.map(f64::from))?;
            append(normals, unit.map(|v| v as f32))?;
            if let Some(original) = &mut source.normals {
                append(original, n)?;
            }
        }
        if let (Some(offsets), Some(rgb)) = (layout.rgb, &mut columns.vertex_rgb) {
            let [r, g, b] = offsets.map(|i| record[i]);
            rgb.extend_from_slice(&[u32::from_le_bytes([r, g, b, 0])])?;
        }
    }
    if !attributes.doubles.is_empty()
        && layout.vertices > 0
        && source_precision.checked_diagonal().is_none()
    {
        return Err(Unsupported("double positions exceed float32 precision"));
    }
    if attributes.uv.is_some() {
        let mut set: [Column<f32>; 2] = Default::default();
        for id in columns.corner_vertices.values() {
            for (col, value) in set.iter_mut().zip(uv[id? as usize]) {
                col.extend_from_slice(&[value])?;
            }
        }
        columns.uv_sets.push(set);
    }
    if converted && layout.vertices > 0 {
        source.diagonal_m = precision.checked_diagonal().ok_or(Unsupported(
            "position precision exceeds tolerance, choose a closer origin shift",
        ))?;
    }
    let mut mesh = Mesh::new(columns).map_err(|_| Unsupported("invalid mesh columns"))?;
    mesh.source = Arc::new(source);
    Ok(mesh)
}

fn original([x, y, z]: &[Column<f32>; 3], row: usize) -> Result<[f32; 3]> {
    Ok([x.get(row)?, y.get(row)?, z.get(row)?])
}

pub(crate) fn source_position(mesh: &Mesh, id: u32) -> Result<[f32; 3]> {
    let row = id as usize;
    let current = finite(mesh.position(id)?, XYZ, row)?;
    let Some(positions) = &mesh.source.positions else {
        return Ok(current);
    };
    let tx = mesh.source_transform();
    let source = original(positions, row)?;
    let before = project(
        relative(&mesh.source, source.map(f64::from)),
        mesh.source.anchor_local,
    );
    if before == current {
        return Ok(source);
    }

    // Map the actual edit, preserving the original sub-f32 residual, even
    // on axes that were not touched by a transaction.
    let delta: [f64; 3] = std::array::from_fn(|i| f64::from(current[i]) - f64::from(before[i]));
    let edited = affine_difference(
        tx.linear_inv(),
        current.map(f64::from),
        before.map(f64::from),
        source.map(f64::from),
        [0.; 3],
    );
    let edited = finite(edited.map(|v| v as f32), XYZ, row)?;
    // A change on one axis can conceal rounding away an edit on another.
    // Compare the encoded displacement in world units before reporting success.
    let restored = affine_difference(
        tx.linear(),
        edited.map(f64::from),
        source.map(f64::from),
        [0.; 3],
        [0.; 3],
    );
    let error = length(std::array::from_fn(|i| restored[i] - delta[i]));
    let relative_edited = relative(&mesh.source, edited.map(f64::from));
    let target_error = length(std::array::from_fn(|i| {
        (f64::from(current[i]) - mesh.source.anchor_local[i]) - relative_edited[i]
    }));
    let tolerance = 1e-6 * mesh.source.diagonal_m;
    if edited == source
        || !error.is_finite()
        || !target_error.is_finite()
        || error.max(target_error) > tolerance
    {
        return Err(Unsupported("vertex edit exceeds source float32 precision"));
    }
    Ok(edited)
}

fn type_name(ty: Ty) -> &'static str {
    match ty {
        Ty::UChar => "uchar",
        Ty::Char => "char",
        Ty::UShort => "ushort",
        Ty::Short => "short",
        Ty::UInt => "uint",
        Ty::Int => "int",
        Ty::Float => "float",
        Ty::Double => "double",
    }
}

impl Layout {
    fn output(mesh: &Mesh) -> Result<Self> {
        let vertices = mesh.vertices().count()?;
        let faces = mesh.faces().count()?;
        if let Some(layout) = mesh.source.ply_layout {
            // New intersections may exceed the source index width.
            let max = match layout.index {
                Ty::Char => i8::MAX as usize,
                Ty::UChar => u8::MAX as usize,
                Ty::Short => i16::MAX as usize,
                Ty::UShort => u16::MAX as usize,
                Ty::Int => i32::MAX as usize,
                _ => u32::MAX as usize,
            };
            return Ok(Self {
                vertices,
                faces,
                index: if vertices.saturating_sub(1) > max {
                    Ty::UInt
                } else {
                    layout.index
                },
                ..layout
            });
        }
        let columns = mesh.columns();
        let normals = columns.vertex_normals.is_some().then_some([12, 16, 20]);
        let offset = if normals.is_some() { 24 } else { 12 };
        let rgb = columns
            .vertex_rgb
            .is_some()
            .then_some([offset, offset + 1, offset + 2]);
        Ok(Self {
            vertices,
            faces,
            stride: offset + if rgb.is_some() { 3 } else { 0 },
            xyz: [0, 4, 8],
            normals,
            rgb,
            count: Ty::UChar,
            index: if vertices > i32::MAX as usize + 1 {
                Ty::UInt
            } else {
                Ty::Int
            },
        })
    }

    fn write_header(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(
            out,
            "ply\nformat binary_little_endian 1.0\nelement vertex {}",
            self.vertices
        )?;
        let mut fields = Vec::new();
        for (offsets, names, ty) in [
            (Some(self.xyz), XYZ, Ty::Float),
            (self.normals, NORMAL, Ty::Float),
            (self.rgb, RGB, Ty::UChar),
        ] {
            if let Some(offsets) = offsets {
                fields.extend(
                    offsets
                        .into_iter()
                        .zip(names)
                        .map(|(offset, name)| (offset, name, ty)),
                );
            }
        }
        fields.sort_unstable_by_key(|field| field.0);
        for (_, name, ty) in fields {
            writeln!(out, "property {} {name}", type_name(ty))?;
        }
        writeln!(
            out,
            "element face {}\nproperty list {} {} vertex_indices\nend_header",
            self.faces,
            type_name(self.count),
            type_name(self.index)
        )
    }
}

fn put_vector(bytes: &mut [u8], offsets: [usize; 3], vector: [f32; 3]) {
    for (offset, value) in offsets.into_iter().zip(vector) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
}

/// Return a source-frame PLY containing the live mesh only.
pub fn write_mesh_ply_bytes(mesh: &Mesh) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    write_mesh_ply_writer(mesh, &mut bytes)?;
    Ok(bytes)
}

/// Stream to a caller-owned destination. Discard any partial output on error.
pub fn write_mesh_ply_writer(mesh: &Mesh, writer: impl Write) -> Result<()> {
    if mesh.has_protected_metadata() {
        return Err(Unsupported(
            "cannot preserve mesh nodes, materials or marked seams",
        ));
    }
    energon_core::transaction::Asset::verify_pages(mesh)?;
    let columns = mesh.columns();
    if mesh.source.obj.is_some() {
        return Err(Unsupported("OBJ source requires OBJ export"));
    }
    if !columns.uv_sets.is_empty()
        || columns.corner_normals.is_some()
        || columns.face_materials.is_some()
        || columns.face_groups.is_some()
    {
        return Err(Unsupported("cannot preserve corner or face attributes"));
    }

    let layout = Layout::output(mesh)?;
    let vertices = layout.vertices;
    let mut out = BufWriter::new(writer);
    layout.write_header(&mut out)?;
    let mut record = [0; 27];
    let mut remap = (vertices != columns.positions[0].len())
        .then(|| vec![u32::MAX; columns.positions[0].len()]);
    let tx = mesh.source_transform();
    for (new, id) in mesh.vertices().iter()?.enumerate() {
        if let Some(indices) = &mut remap {
            indices[id as usize] = new as u32;
        }
        put_vector(&mut record, layout.xyz, source_position(mesh, id)?);
        if let Some(normal) = mesh.vertex_normal(id)? {
            // Normals are immutable on Mesh. Converted assets retain the exact
            // source direction, including under poorly conditioned affine maps.
            let n = if let Some(normals) = &mesh.source.normals {
                original(normals, id as usize)?
            } else {
                tx.world_to_source_normal(normal.map(f64::from))?
                    .map(|x| x as f32)
            };
            let Some(offsets) = layout.normals else {
                return Err(Unsupported("normal offsets are unavailable"));
            };
            put_vector(&mut record, offsets, n);
        }
        if let Some(rgb) = mesh.vertex_rgb(id)? {
            let Some(offsets) = layout.rgb else {
                return Err(Unsupported("color offsets are unavailable"));
            };
            for (offset, byte) in offsets.into_iter().zip(rgb) {
                record[offset] = byte;
            }
        }
        out.write_all(&record[..layout.stride])?;
    }
    for id in mesh.faces().iter()? {
        let tri = mesh.triangle(id)?;
        out.write_all(&3_u32.to_le_bytes()[..layout.count.byte_size()])?;
        for v in tx.transform_triangle_winding(tri) {
            let index = remap.as_ref().map_or(v, |map| map[v as usize]);
            if index as usize >= vertices {
                return Err(Unsupported("triangle references a deleted vertex"));
            }
            out.write_all(&index.to_le_bytes()[..layout.index.byte_size()])?;
        }
    }
    out.flush()?;
    Ok(())
}

impl From<energon_core::StorageError> for MeshPlyError {
    fn from(error: energon_core::StorageError) -> Self {
        Self::Storage(error)
    }
}
