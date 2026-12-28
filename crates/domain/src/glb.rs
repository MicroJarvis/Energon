//! Dependency-free glTF 2.0 binary (`.glb`) I/O for static triangle meshes.
//!
//! The implementation intentionally accepts a small, explicit profile. It keeps the
//! face-corner representation used by `Mesh`, preserves embedded PNG/JPEG payloads,
//! material partitions and node matrices, and rejects features whose semantics cannot
//! be represented losslessly by the domain model.
use crate::{
    Mat3, Mat4, Material, MaterialLibrary, Mesh, MeshColumns, MeshNode, MeshNodes, NO_MATERIAL,
    TextureRef,
};
use energon_core::Column;
use energon_core::StorageError;
use std::{
    collections::HashMap,
    fmt,
    io::{self, Read, Write},
    sync::Arc,
};

#[derive(Debug)]
pub enum GlbIoError {
    Io(io::Error),
    Malformed(&'static str),
    Detail(String),
    Unsupported(&'static str),
}

impl From<io::Error> for GlbIoError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<StorageError> for GlbIoError {
    fn from(e: StorageError) -> Self {
        Self::Detail(format!("mesh storage: {e:?}"))
    }
}
impl fmt::Display for GlbIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::Malformed(s) => write!(f, "malformed GLB: {s}"),
            Self::Detail(s) => write!(f, "invalid GLB: {s}"),
            Self::Unsupported(s) => write!(f, "unsupported GLB: {s}"),
        }
    }
}
impl std::error::Error for GlbIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}
type Result<T> = std::result::Result<T, GlbIoError>;

mod data;
mod json;
mod materials;
mod nodes;
mod write;
use json::*;
pub(crate) use materials::Resources;
pub(crate) use nodes::default_nodes;
pub use write::{write_mesh_glb_bytes, write_mesh_glb_writer};
fn u32le(b: &[u8], at: usize) -> Result<u32> {
    b.get(at..at + 4)
        .ok_or(GlbIoError::Malformed("truncated u32"))
        .and_then(|x| {
            let bytes = x
                .try_into()
                .map_err(|_| GlbIoError::Malformed("invalid u32"))?;
            Ok(u32::from_le_bytes(bytes))
        })
}
fn checked_range(offset: usize, len: usize, total: usize) -> Result<std::ops::Range<usize>> {
    let end = offset
        .checked_add(len)
        .ok_or(GlbIoError::Malformed("range overflow"))?;
    if end > total {
        return Err(GlbIoError::Malformed("bufferView out of bounds"));
    }
    Ok(offset..end)
}

fn parse_glb(bytes: &[u8]) -> Result<(&[u8], Json)> {
    if bytes.len() < 12
        || u32le(bytes, 0)? != 0x46546c67
        || u32le(bytes, 4)? != 2
        || u32le(bytes, 8)? as usize != bytes.len()
    {
        return Err(GlbIoError::Malformed("header"));
    }
    let mut p = 12;
    let mut json = None;
    let mut bin = None;
    while p < bytes.len() {
        let len = u32le(bytes, p)? as usize;
        let ty = u32le(bytes, p + 4)?;
        p = p
            .checked_add(8)
            .and_then(|x| x.checked_add(len))
            .ok_or(GlbIoError::Malformed("chunk length"))?;
        if !len.is_multiple_of(4) || p > bytes.len() {
            return Err(GlbIoError::Malformed("chunk bounds"));
        }
        match ty {
            0x4e4f534a if json.is_none() && bin.is_none() => json = Some(&bytes[p - len..p]),
            0x004e4942 if json.is_some() && bin.is_none() => bin = Some(&bytes[p - len..p]),
            // glTF 2.0 section 4.4.3.1 reserves trailing chunk types for extensions.
            0x4e4f534a | 0x004e4942 => {
                return Err(GlbIoError::Malformed("GLB chunk order or duplicate"));
            }
            _ if bin.is_some() => (),
            _ => return Err(GlbIoError::Malformed("GLB chunk order or type")),
        }
    }
    let mut reader = Reader(
        std::str::from_utf8(json.ok_or(GlbIoError::Malformed("missing JSON"))?)
            .map_err(|_| GlbIoError::Malformed("UTF-8"))?,
    );
    let parsed = reader.value(0)?;
    reader.end()?;
    let root = obj(&parsed, "root")?;
    let asset = obj(req(root, "asset")?, "asset")?;
    if strv(req(asset, "version")?, "version")? != "2.0"
        || asset
            .get("minVersion")
            .is_some_and(|v| !matches!(v,Json::String(s) if s=="2.0"))
    {
        return Err(GlbIoError::Unsupported("asset version"));
    }
    for (key, reason) in [
        ("animations", "animations"),
        ("skins", "skins"),
        ("extensionsRequired", "required extension"),
        ("extensionsUsed", "extensions"),
        ("cameras", "cameras"),
    ] {
        if root.contains_key(key) {
            return Err(GlbIoError::Unsupported(reason));
        }
    }
    let [buffer] = arr(req(root, "buffers")?, "buffers")? else {
        return Err(GlbIoError::Unsupported("multiple buffers"));
    };
    let buffer = obj(buffer, "buffer")?;
    if buffer.contains_key("uri") {
        return Err(GlbIoError::Unsupported("buffer URI"));
    }
    let len = id(buffer, "byteLength")?;
    let data = bin.ok_or(GlbIoError::Malformed("missing BIN"))?;
    if len == 0 || len > data.len() || data.len() - len > 3 || data[len..].iter().any(|&b| b != 0) {
        return Err(GlbIoError::Malformed("BIN length or padding"));
    }
    Ok((&data[..len], parsed))
}
pub fn read_mesh_glb_reader(mut r: impl Read) -> Result<Mesh> {
    let mut b = Vec::new();
    r.read_to_end(&mut b)?;
    read_mesh_glb_bytes(&b)
}

fn append<const N: usize>(columns: &mut [Column<f32>; N], values: [f32; N]) -> Result<()> {
    for (col, x) in columns.iter_mut().zip(values) {
        col.extend_from_slice(&[x])?;
    }
    Ok(())
}

pub fn read_mesh_glb_bytes(bytes: &[u8]) -> Result<Mesh> {
    use crate::mesh::frame::{Precision, project, relative, shifted_anchor};
    use GlbIoError::{Malformed, Unsupported};
    let (bin, json) = parse_glb(bytes)?;
    let root = obj(&json, "root")?;
    let [mesh] = arr(req(root, "meshes")?, "meshes")? else {
        return Err(Unsupported("expected one mesh"));
    };
    let mesh = obj(mesh, "mesh")?;
    if mesh.contains_key("weights") {
        return Err(Unsupported("morph weights"));
    }
    let nodes = nodes::decode(root)?;
    let tx = nodes
        .source_transform()
        .map_err(|_| Malformed("node transform"))?;
    let mut views = list(root, "bufferViews")?
        .iter()
        .map(|v| data::View::new(v, bin))
        .collect::<Result<Vec<_>>>()?;
    let accessors = list(root, "accessors")?
        .iter()
        .map(|v| data::Accessor::new(v, &mut views))
        .collect::<Result<Vec<_>>>()?;
    let (lib, resources) = materials::decode(root, &mut views)?;
    let get = |i: usize| accessors.get(i).ok_or(Malformed("accessor index"));
    let mut cols = MeshColumns::default();
    let mut ids = Vec::new();
    let mut layout = None;
    let mut bases = HashMap::new();
    let mut source = crate::mesh::MeshSource {
        transform: tx.clone(),
        diagonal_m: 0.,
        anchor_source: [0.; 3],
        anchor_local: [0.; 3],
        positions: Some(Default::default()),
        normals: None,
        obj: None,
        ply_layout: None,
    };
    let mut precision = Precision::new();
    for primitive in list(mesh, "primitives")? {
        let p = obj(primitive, "primitive")?;
        if p.contains_key("targets") {
            return Err(Unsupported("morph targets"));
        }
        if p.contains_key("extensions") {
            return Err(Unsupported("primitive extension"));
        }
        if optional(p, "mode")?.unwrap_or(4) != 4 {
            return Err(Unsupported("non-triangle primitive"));
        }
        let attrs = obj(req(p, "attributes")?, "attributes")?;
        if attrs
            .keys()
            .any(|k| !matches!(k.as_str(), "POSITION" | "NORMAL" | "TEXCOORD_0"))
        {
            return Err(Unsupported("vertex attribute"));
        }
        let pos_id = id(attrs, "POSITION")?;
        let pos = get(pos_id)?.position()?;
        let attr = |key: &str, n| {
            optional(attrs, key)?
                .map(|i| get(i)?.attribute(n))
                .transpose()
        };
        let uv = attr("TEXCOORD_0", 2)?;
        let normal = attr("NORMAL", 3)?;
        let present = (uv.is_some(), normal.is_some());
        if layout.replace(present).is_some_and(|l| l != present) {
            return Err(Unsupported("mixed attribute layouts"));
        }
        if uv.is_some_and(|a| a.count != pos.count) || normal.is_some_and(|a| a.count != pos.count)
        {
            return Err(Malformed("attribute count"));
        }
        let mat = optional(p, "material")?;
        if let Some(index) = mat {
            let m = lib
                .materials
                .get(index)
                .ok_or(Malformed("material index"))?;
            if m.base_color.is_some() && uv.is_none() {
                return Err(Malformed("missing texture coordinates"));
            }
        }
        // Shared POSITION accessors share editable vertices. Normals and UVs
        // follow each primitive's own indices, including reflected winding.
        let base = if let Some(&base) = bases.get(&pos_id) {
            base
        } else {
            let base = cols.positions[0].len();
            if base + pos.count > u32::MAX as usize {
                return Err(Unsupported("too many vertices"));
            }
            for i in 0..pos.count {
                let xyz = pos.row::<3>(i)?;
                let raw = xyz.map(f64::from);
                if base == 0 && i == 0 {
                    source.anchor_source = raw;
                    if tx.source_to_canonical() != Mat4::IDENTITY {
                        source.transform = tx
                            .clone()
                            .with_origin_shift(shifted_anchor(&tx, raw))
                            .map_err(|_| Malformed("origin"))?;
                    }
                    source.anchor_local = shifted_anchor(&source.transform, raw);
                }
                let point = relative(&source, raw);
                let stored = project(point, source.anchor_local);
                precision.observe(point, source.anchor_local, stored);
                append(&mut cols.positions, stored)?;
                let Some(positions) = source.positions.as_mut() else {
                    return Err(Malformed("missing source positions"));
                };
                append(positions, xyz)?;
            }
            bases.insert(pos_id, base as u32);
            base as u32
        };
        let indices = optional(p, "indices")?.map(get).transpose()?;
        let count = indices.map_or(pos.count, |a| a.count);
        if !count.is_multiple_of(3) || count + cols.corner_vertices.len() > u32::MAX as usize {
            return Err(Malformed("triangle count"));
        }
        for start in (0..count).step_by(3) {
            for j in tx.transform_triangle_winding([0, 1, 2]) {
                let k = start + j as usize;
                let i = match indices {
                    Some(a) => a.vertex(k)?,
                    None => k as u32,
                };
                if i as usize >= pos.count {
                    return Err(Malformed("index out of range"));
                }
                cols.corner_vertices.extend_from_slice(&[base + i])?;
                if let Some(a) = uv {
                    if cols.uv_sets.is_empty() {
                        cols.uv_sets.push(Default::default())
                    }
                    append(&mut cols.uv_sets[0], a.row(i as usize)?)?;
                }
                if let Some(a) = normal {
                    let n = a.row::<3>(i as usize)?.map(f64::from);
                    if (crate::coord::dot3(n, n) - 1.).abs() > 0.001 {
                        return Err(Malformed("non-unit normal"));
                    }
                    let world = tx
                        .source_to_world_normal(n)
                        .map_err(|_| Malformed("normal transform"))?;
                    append(
                        cols.corner_normals.get_or_insert_default(),
                        world.map(|x| x as f32),
                    )?;
                }
            }
            ids.push(mat.map_or(NO_MATERIAL, |i| i as u32))
        }
    }
    if ids.is_empty() {
        return Err(Malformed("empty primitives"));
    }
    source.diagonal_m = precision
        .checked_diagonal()
        .ok_or(Unsupported("position precision"))?;
    let mut mesh = Mesh::new(cols).map_err(|_| Malformed("mesh columns"))?;
    mesh.source = Arc::new(source);
    mesh.bind_nodes(nodes)
        .map_err(|_| Malformed("node frame"))?;
    if !lib.materials.is_empty() || !lib.textures.is_empty() {
        mesh.bind_materials(lib, Column::from_slice(&ids))
            .map_err(|_| Malformed("materials"))?;
    }
    if resources != Resources::default() {
        mesh.glb_resources = Some(Arc::new(resources))
    }
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn index_width_and_integer_bounds_do_not_round_through_f32() {
        let bytes = 16_777_217_u32.to_le_bytes();
        let v = Reader(r#"{"buffer":0,"byteLength":4}"#).value(0).unwrap();
        let mut views = [data::View::new(&v, &bytes).unwrap()];
        let a = Reader(
            r#"{"bufferView":0,"count":1,"type":"SCALAR","componentType":5125,"max":[16777217]}"#,
        )
        .value(0)
        .unwrap();
        let indices = data::Accessor::new(&a, &mut views).unwrap();
        assert_eq!(indices.vertex(0).unwrap(), 16_777_217);
    }
    #[test]
    fn reject_duplicate_keys_bad_numbers_and_deep_json() {
        for s in [
            r#"{"a":0,"\u0061":1}"#,
            r#"[00]"#,
            r#"[1.]"#,
            r#""\ud800""#,
            &"[".repeat(1024),
        ] {
            assert!(Reader(s).value(0).is_err())
        }
    }
}
