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
    collections::{BTreeMap, HashMap},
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

#[derive(Clone, Debug)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

struct JsonReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl<'a> JsonReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }
    fn ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|b| b.is_ascii_whitespace())
        {
            self.pos += 1;
        }
    }
    fn parse(&mut self) -> Result<Json> {
        self.ws();
        let v = self.value()?;
        self.ws();
        if self.pos != self.bytes.len() {
            return Err(GlbIoError::Malformed("trailing JSON"));
        }
        Ok(v)
    }
    fn value(&mut self) -> Result<Json> {
        self.ws();
        match self.bytes.get(self.pos).copied() {
            Some(b'n') if self.take(b"null") => Ok(Json::Null),
            Some(b't') if self.take(b"true") => Ok(Json::Bool(true)),
            Some(b'f') if self.take(b"false") => Ok(Json::Bool(false)),
            Some(b'"') => Ok(Json::String(self.string()?)),
            Some(b'[') => self.array(),
            Some(b'{') => self.object(),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(GlbIoError::Malformed("JSON value")),
        }
    }
    fn take(&mut self, s: &[u8]) -> bool {
        if self.bytes.get(self.pos..self.pos + s.len()) == Some(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }
    fn string(&mut self) -> Result<String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(GlbIoError::Malformed("JSON string"));
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let e = *self
                        .bytes
                        .get(self.pos)
                        .ok_or(GlbIoError::Malformed("JSON escape"))?;
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let mut n = 0u32;
                            for _ in 0..4 {
                                n = n * 16
                                    + u32::from(hex(*self
                                        .bytes
                                        .get(self.pos)
                                        .ok_or(GlbIoError::Malformed("unicode escape"))?)?);
                                self.pos += 1;
                            }
                            let c =
                                char::from_u32(n).ok_or(GlbIoError::Malformed("unicode scalar"))?;
                            out.push(c);
                        }
                        _ => return Err(GlbIoError::Malformed("JSON escape")),
                    }
                }
                0..=0x1f => return Err(GlbIoError::Malformed("control in JSON string")),
                _ => out.push(char::from(b)),
            }
        }
        Err(GlbIoError::Malformed("unterminated JSON string"))
    }
    fn number(&mut self) -> Result<Json> {
        let start = self.pos;
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E'))
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| GlbIoError::Malformed("number"))?;
        let n = s
            .parse::<f64>()
            .map_err(|_| GlbIoError::Malformed("number"))?;
        if !n.is_finite() {
            return Err(GlbIoError::Malformed("non-finite number"));
        }
        Ok(Json::Number(n))
    }
    fn array(&mut self) -> Result<Json> {
        self.pos += 1;
        let mut a = Vec::new();
        self.ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(Json::Array(a));
        }
        loop {
            a.push(self.value()?);
            self.ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(a));
                }
                _ => return Err(GlbIoError::Malformed("JSON array")),
            }
        }
    }
    fn object(&mut self) -> Result<Json> {
        self.pos += 1;
        let mut o = BTreeMap::new();
        self.ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(Json::Object(o));
        }
        loop {
            self.ws();
            let k = self.string()?;
            self.ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(GlbIoError::Malformed("JSON object"));
            }
            self.pos += 1;
            if o.insert(k, self.value()?).is_some() {
                return Err(GlbIoError::Malformed("duplicate JSON key"));
            }
            self.ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(o));
                }
                _ => return Err(GlbIoError::Malformed("JSON object")),
            }
        }
    }
}
fn hex(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(GlbIoError::Malformed("unicode escape")),
    }
}
fn obj<'a>(v: &'a Json, key: &str) -> Result<&'a BTreeMap<String, Json>> {
    match v {
        Json::Object(o) => Ok(o),
        _ => Err(GlbIoError::Detail(format!("{key} must be object"))),
    }
}
fn req<'a>(o: &'a BTreeMap<String, Json>, key: &str) -> Result<&'a Json> {
    o.get(key)
        .ok_or_else(|| GlbIoError::Detail(format!("missing {key}")))
}
fn opt<'a>(o: &'a BTreeMap<String, Json>, key: &str) -> Option<&'a Json> {
    o.get(key)
}
fn arr<'a>(v: &'a Json, key: &str) -> Result<&'a [Json]> {
    match v {
        Json::Array(a) => Ok(a),
        _ => Err(GlbIoError::Detail(format!("{key} must be array"))),
    }
}
fn strv<'a>(v: &'a Json, key: &str) -> Result<&'a str> {
    match v {
        Json::String(s) => Ok(s),
        _ => Err(GlbIoError::Detail(format!("{key} must be string"))),
    }
}
fn num(v: &Json, key: &str) -> Result<f64> {
    match v {
        Json::Number(n) => Ok(*n),
        _ => Err(GlbIoError::Detail(format!("{key} must be number"))),
    }
}
fn index(v: &Json, key: &str) -> Result<usize> {
    let n = num(v, key)?;
    if n < 0. || n > usize::MAX as f64 || n.fract() != 0. {
        return Err(GlbIoError::Detail(format!("{key} must be integer")));
    }
    Ok(n as usize)
}
fn vecf(v: &Json, n: usize, key: &str) -> Result<Vec<f64>> {
    let a = arr(v, key)?;
    if a.len() != n {
        return Err(GlbIoError::Detail(format!("{key} length")));
    }
    a.iter().map(|x| num(x, key)).collect()
}

fn u32le(b: &[u8], at: usize) -> Result<u32> {
    b.get(at..at + 4)
        .ok_or(GlbIoError::Malformed("truncated u32"))
        .map(|x| u32::from_le_bytes(x.try_into().unwrap()))
}
fn f32le(b: &[u8], at: usize) -> Result<f32> {
    let n = f32::from_le_bytes(
        b.get(at..at + 4)
            .ok_or(GlbIoError::Malformed("truncated f32"))?
            .try_into()
            .unwrap(),
    );
    if !n.is_finite() {
        return Err(GlbIoError::Detail("non-finite accessor".into()));
    }
    Ok(n)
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

struct View<'a> {
    data: &'a [u8],
    stride: usize,
    count: usize,
    component: u32,
    normalized: bool,
}
impl<'a> View<'a> {
    fn get(&self, i: usize, component: usize) -> Result<f32> {
        if i >= self.count {
            return Err(GlbIoError::Detail("accessor index out of bounds".into()));
        }
        let width = match self.component {
            5121 => 1,
            5123 => 2,
            5125 | 5126 => 4,
            _ => return Err(GlbIoError::Unsupported("accessor component type")),
        };
        let at = i
            .checked_mul(self.stride)
            .and_then(|x| x.checked_add(component * width))
            .ok_or(GlbIoError::Malformed("accessor offset overflow"))?;
        let raw = match self.component {
            5121 => f32::from(
                *self
                    .data
                    .get(at)
                    .ok_or(GlbIoError::Malformed("accessor data"))?,
            ),
            5123 => u16::from_le_bytes(
                self.data
                    .get(at..at + 2)
                    .ok_or(GlbIoError::Malformed("accessor data"))?
                    .try_into()
                    .unwrap(),
            ) as f32,
            5125 => u32::from_le_bytes(
                self.data
                    .get(at..at + 4)
                    .ok_or(GlbIoError::Malformed("accessor data"))?
                    .try_into()
                    .unwrap(),
            ) as f32,
            5126 => f32le(self.data, at)?,
            _ => unreachable!(),
        };
        if self.normalized {
            Ok(match self.component {
                5121 => raw / 255.,
                5123 => raw / 65535.,
                5125 => raw / 4294967295.,
                _ => raw,
            })
        } else {
            Ok(raw)
        }
    }
}

fn accessor<'a>(
    root: &'a BTreeMap<String, Json>,
    bin: &'a [u8],
    i: usize,
    expected: &'static str,
) -> Result<View<'a>> {
    let views = arr(req(root, "bufferViews")?, "bufferViews")?;
    let accessors = arr(req(root, "accessors")?, "accessors")?;
    let a = obj(
        accessors
            .get(i)
            .ok_or(GlbIoError::Detail("accessor index".into()))?,
        "accessor",
    )?;
    if opt(a, "sparse").is_some() {
        return Err(GlbIoError::Unsupported("sparse accessor"));
    }
    let ty = strv(req(a, "type")?, "type")?;
    if ty != expected {
        return Err(GlbIoError::Unsupported("accessor type"));
    }
    let count = index(req(a, "count")?, "count")?;
    let component = index(req(a, "componentType")?, "componentType")? as u32;
    if !matches!(component, 5121 | 5123 | 5125 | 5126) {
        return Err(GlbIoError::Unsupported("accessor component type"));
    }
    let comps = match ty {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        _ => return Err(GlbIoError::Unsupported("accessor shape")),
    };
    let width = match component {
        5121 => 1,
        5123 => 2,
        5125 | 5126 => 4,
        _ => unreachable!(),
    };
    let element = comps * width;
    let vi = index(req(a, "bufferView")?, "bufferView")?;
    let vo = obj(
        views
            .get(vi)
            .ok_or(GlbIoError::Detail("bufferView index".into()))?,
        "bufferView",
    )?;
    if let Some(v) = opt(vo, "buffer")
        && index(v, "buffer")? != 0
    {
        return Err(GlbIoError::Unsupported("multiple buffers"));
    }
    let base = index(
        opt(vo, "byteOffset").unwrap_or(&Json::Number(0.)),
        "byteOffset",
    )?;
    let offset = base
        .checked_add(index(
            opt(a, "byteOffset").unwrap_or(&Json::Number(0.)),
            "byteOffset",
        )?)
        .ok_or(GlbIoError::Malformed("accessor offset"))?;
    let stride = opt(vo, "byteStride")
        .map(|v| index(v, "byteStride"))
        .transpose()?
        .unwrap_or(element);
    if stride < element {
        return Err(GlbIoError::Malformed("invalid byteStride"));
    }
    let len = stride
        .checked_mul(count)
        .ok_or(GlbIoError::Malformed("accessor length"))?;
    checked_range(offset, len, bin.len())?;
    Ok(View {
        data: &bin[offset..offset + len],
        stride,
        count,
        component,
        normalized: opt(a, "normalized").is_some_and(|v| matches!(v, Json::Bool(true))),
    })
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
        if p > bytes.len() {
            return Err(GlbIoError::Malformed("chunk bounds"));
        }
        match ty {
            0x4e4f534a if json.is_none() => json = Some(&bytes[p - len..p]),
            0x004e4942 if bin.is_none() => bin = Some(&bytes[p - len..p]),
            _ => return Err(GlbIoError::Unsupported("unknown or duplicate GLB chunk")),
        }
    }
    let parsed =
        JsonReader::new(json.ok_or(GlbIoError::Malformed("missing JSON chunk"))?).parse()?;
    let root = obj(&parsed, "root")?;
    if let Some(ext) = opt(root, "extensionsRequired")
        && let Some(e) = arr(ext, "extensionsRequired")?.first()
    {
        let _ = strv(e, "extension")?;
        return Err(GlbIoError::Unsupported("required glTF extension"));
    }
    Ok((
        bin.ok_or(GlbIoError::Malformed("missing BIN chunk"))?,
        parsed,
    ))
}

fn matrix(o: &BTreeMap<String, Json>) -> Result<Mat4> {
    if let Some(m) = opt(o, "matrix") {
        if opt(o, "translation").is_some()
            || opt(o, "rotation").is_some()
            || opt(o, "scale").is_some()
        {
            return Err(GlbIoError::Detail("node matrix with TRS".into()));
        }
        let v = vecf(m, 16, "matrix")?;
        return Ok(Mat4::from_cols(std::array::from_fn(|c| {
            std::array::from_fn(|r| v[c * 4 + r])
        })));
    }
    let t = opt(o, "translation")
        .map(|v| vecf(v, 3, "translation"))
        .transpose()?
        .unwrap_or(vec![0.; 3]);
    let s = opt(o, "scale")
        .map(|v| vecf(v, 3, "scale"))
        .transpose()?
        .unwrap_or(vec![1.; 3]);
    let q = opt(o, "rotation")
        .map(|v| vecf(v, 4, "rotation"))
        .transpose()?
        .unwrap_or(vec![0., 0., 0., 1.]);
    if q.iter().map(|x| x * x).sum::<f64>() <= 1e-24 {
        return Err(GlbIoError::Detail("zero node quaternion".into()));
    }
    let n = (q.iter().map(|x| x * x).sum::<f64>()).sqrt();
    let [x, y, z, w] = [q[0] / n, q[1] / n, q[2] / n, q[3] / n];
    let r = Mat3::from_rows([
        [
            1. - 2. * (y * y + z * z),
            2. * (x * y - z * w),
            2. * (x * z + y * w),
        ],
        [
            2. * (x * y + z * w),
            1. - 2. * (x * x + z * z),
            2. * (y * z - x * w),
        ],
        [
            2. * (x * z - y * w),
            2. * (y * z + x * w),
            1. - 2. * (x * x + y * y),
        ],
    ]);
    Ok(Mat4::from_linear_translation(
        Mat3::from_cols([
            r.col(0).map(|x| x * s[0]),
            r.col(1).map(|x| x * s[1]),
            r.col(2).map(|x| x * s[2]),
        ]),
        [t[0], t[1], t[2]],
    ))
}

pub fn read_mesh_glb_bytes(bytes: &[u8]) -> Result<Mesh> {
    let (bin, root) = parse_glb(bytes)?;
    let root = obj(&root, "root")?;
    for key in ["animations", "skins"] {
        if opt(root, key).is_some() {
            return Err(GlbIoError::Unsupported("animations or skins"));
        }
    }
    let meshes = arr(req(root, "meshes")?, "meshes")?;
    if meshes.len() != 1 {
        return Err(GlbIoError::Unsupported("multiple meshes"));
    }
    let buffers = arr(req(root, "buffers")?, "buffers")?;
    if buffers.len() != 1 {
        return Err(GlbIoError::Unsupported("multiple buffers"));
    }
    let bo = obj(&buffers[0], "buffer")?;
    if opt(bo, "uri").is_some() {
        return Err(GlbIoError::Unsupported("external buffer URI"));
    }
    if index(req(bo, "byteLength")?, "byteLength")? > bin.len() {
        return Err(GlbIoError::Malformed("buffer byteLength"));
    }
    let mesh_o = obj(&meshes[0], "mesh")?;
    if opt(mesh_o, "weights").is_some() {
        return Err(GlbIoError::Unsupported("morph weights"));
    }
    let prims = arr(req(mesh_o, "primitives")?, "primitives")?;
    if prims.is_empty() {
        return Err(GlbIoError::Detail("mesh has no primitives".into()));
    }
    let mut cols = MeshColumns::default();
    let mut material_ids: Vec<u32> = Vec::new();
    let mut any_uv = false;
    let mut any_n = false;
    let mut vertex_base = 0u32;
    let mut material_count = 0usize;
    let materials = opt(root, "materials")
        .map(|v| arr(v, "materials"))
        .transpose()?
        .unwrap_or(&[]);
    let textures = opt(root, "textures")
        .map(|v| arr(v, "textures"))
        .transpose()?
        .unwrap_or(&[]);
    let images = opt(root, "images")
        .map(|v| arr(v, "images"))
        .transpose()?
        .unwrap_or(&[]);
    let mut image_bytes = Vec::new();
    let mut texture_names = Vec::new();
    for image in images {
        let io = obj(image, "image")?;
        if opt(io, "uri").is_some() {
            return Err(GlbIoError::Unsupported("external image URI"));
        }
        let mime = strv(req(io, "mimeType")?, "mimeType")?;
        if mime != "image/png" && mime != "image/jpeg" {
            return Err(GlbIoError::Unsupported("image MIME type"));
        }
        let vi = index(req(io, "bufferView")?, "bufferView")?;
        let views = arr(req(root, "bufferViews")?, "bufferViews")?;
        let vo = obj(
            views
                .get(vi)
                .ok_or(GlbIoError::Detail("image bufferView".into()))?,
            "image bufferView",
        )?;
        let off = index(
            opt(vo, "byteOffset").unwrap_or(&Json::Number(0.)),
            "byteOffset",
        )?;
        let len = index(req(vo, "byteLength")?, "byteLength")?;
        image_bytes.push(bin[checked_range(off, len, bin.len())?].to_vec());
        texture_names.push(mime.to_owned());
    }
    let mut tex_refs = Vec::new();
    for tex in textures {
        let to = obj(tex, "texture")?;
        if opt(to, "sampler").is_some() { /* samplers do not affect byte preservation */ }
        let source = index(req(to, "source")?, "source")?;
        if source >= image_bytes.len() {
            return Err(GlbIoError::Detail("texture source".into()));
        }
        tex_refs.push(source);
    }
    for primitive in prims {
        let po = obj(primitive, "primitive")?;
        let mode = opt(po, "mode")
            .map(|v| index(v, "mode"))
            .transpose()?
            .unwrap_or(4);
        if mode != 4 {
            return Err(GlbIoError::Unsupported("non-triangle primitive"));
        }
        if opt(po, "targets").is_some() {
            return Err(GlbIoError::Unsupported("morph targets"));
        }
        let attrs = obj(req(po, "attributes")?, "attributes")?;
        let pos = accessor(
            root,
            bin,
            index(req(attrs, "POSITION")?, "POSITION")?,
            "VEC3",
        )?;
        if pos.component != 5126 || pos.normalized {
            return Err(GlbIoError::Unsupported("non-float POSITION"));
        }
        let normal = opt(attrs, "NORMAL")
            .map(|v| accessor(root, bin, index(v, "NORMAL").unwrap_or(usize::MAX), "VEC3"))
            .transpose()?;
        let uv = opt(attrs, "TEXCOORD_0")
            .map(|v| {
                accessor(
                    root,
                    bin,
                    index(v, "TEXCOORD_0").unwrap_or(usize::MAX),
                    "VEC2",
                )
            })
            .transpose()?;
        if normal.is_some() {
            any_n = true;
        }
        if uv.is_some() {
            any_uv = true;
        }
        if normal.is_some() != any_n && false {
            return Err(GlbIoError::Detail("normal layout".into()));
        }
        let count = pos.count;
        if normal.as_ref().is_some_and(|x| x.count != count)
            || uv.as_ref().is_some_and(|x| x.count != count)
        {
            return Err(GlbIoError::Detail("attribute count".into()));
        }
        for i in 0..count {
            for c in 0..3 {
                let _ = c;
            }
            let p = [pos.get(i, 0)?, pos.get(i, 1)?, pos.get(i, 2)?];
            for (col, v) in cols.positions.iter_mut().zip(p) {
                col.extend_from_slice(&[v]);
            }
        }
        let indices = if let Some(i) = opt(po, "indices") {
            let a = accessor(root, bin, index(i, "indices")?, "SCALAR")?;
            if a.component == 5126 {
                return Err(GlbIoError::Unsupported("float indices"));
            }
            (0..a.count)
                .map(|n| a.get(n, 0).map(|v| v as u32))
                .collect::<Result<Vec<_>>>()?
        } else {
            (0..count as u32).collect()
        };
        if indices.len() % 3 != 0 {
            return Err(GlbIoError::Detail("index count".into()));
        }
        let mat = opt(po, "material")
            .map(|v| index(v, "material"))
            .transpose()?;
        if mat.is_some_and(|m| m >= materials.len()) {
            return Err(GlbIoError::Detail("material index".into()));
        }
        material_count = material_count.max(mat.map_or(0, |x| x + 1));
        for tri in indices.chunks(3) {
            for &i in tri {
                if i as usize >= count {
                    return Err(GlbIoError::Detail("index out of bounds".into()));
                }
            }
            cols.corner_vertices.extend_from_slice(&[
                vertex_base + tri[0],
                vertex_base + tri[1],
                vertex_base + tri[2],
            ]);
            material_ids.push(mat.map_or(NO_MATERIAL, |x| x as u32));
        }
        if let Some(u) = uv {
            if cols.uv_sets.is_empty() {
                cols.uv_sets.push(Default::default());
            }
            for tri in indices.chunks(3) {
                for &i in tri {
                    cols.uv_sets[0][0].extend_from_slice(&[u.get(i as usize, 0)?]);
                    cols.uv_sets[0][1].extend_from_slice(&[u.get(i as usize, 1)?]);
                }
            }
        }
        if let Some(n) = normal {
            if cols.corner_normals.is_none() {
                cols.corner_normals = Some(Default::default());
            }
            for tri in indices.chunks(3) {
                for &i in tri {
                    for (c, v) in cols.corner_normals.as_mut().unwrap().iter_mut().zip([
                        n.get(i as usize, 0)?,
                        n.get(i as usize, 1)?,
                        n.get(i as usize, 2)?,
                    ]) {
                        c.extend_from_slice(&[v]);
                    }
                }
            }
        }
        vertex_base = vertex_base
            .checked_add(count as u32)
            .ok_or(GlbIoError::Detail("vertex count".into()))?;
    }
    let mut mesh = Mesh::new(cols).map_err(|_| GlbIoError::Detail("mesh columns".into()))?;
    if any_uv && mesh.columns().uv_sets.len() != 1 {
        return Err(GlbIoError::Detail("UV layout".into()));
    }
    if material_count > 0 || material_ids.iter().any(|x| *x != NO_MATERIAL) {
        let mut lib = MaterialLibrary {
            textures: texture_names,
            ..MaterialLibrary::default()
        };
        for m in materials {
            let mo = obj(m, "material")?;
            let base = if let Some(p) = opt(mo, "pbrMetallicRoughness") {
                let po = obj(p, "pbrMetallicRoughness")?;
                opt(po, "baseColorTexture")
                    .map(|v| {
                        let to = obj(v, "baseColorTexture")?;
                        if opt(to, "texCoord")
                            .is_some_and(|x| index(x, "texCoord").unwrap_or(1) != 0)
                        {
                            return Err(GlbIoError::Unsupported("nonzero UV set"));
                        }
                        let t = index(req(to, "index")?, "texture")?;
                        Ok(TextureRef {
                            texture: *tex_refs
                                .get(t)
                                .ok_or(GlbIoError::Detail("texture index".into()))?
                                as u32,
                            uv_set: 0,
                        })
                    })
                    .transpose()?
            } else {
                None
            };
            lib.materials.push(Material {
                name: opt(mo, "name")
                    .map(|x| strv(x, "name"))
                    .transpose()?
                    .map(str::to_owned),
                base_color: base,
            });
        }
        let ids = Column::from_slice(&material_ids);
        mesh.bind_materials(lib, ids)
            .map_err(|_| GlbIoError::Detail("materials".into()))?;
        mesh.texture_bytes = Some(Arc::new(image_bytes));
    }
    if let Some(nodes) = opt(root, "nodes") {
        let ns = arr(nodes, "nodes")?;
        let mut parents = vec![None; ns.len()];
        let mut mesh_node = None;
        let mut out = Vec::with_capacity(ns.len());
        for (i, n) in ns.iter().enumerate() {
            let no = obj(n, "node")?;
            if opt(no, "weights").is_some() {
                return Err(GlbIoError::Unsupported("node morph weights"));
            }
            if let Some(m) = opt(no, "mesh") {
                if index(m, "mesh")? != 0 {
                    return Err(GlbIoError::Unsupported("node mesh reference"));
                }
                if mesh_node.replace(i as u32).is_some() {
                    return Err(GlbIoError::Unsupported("multiple mesh instances"));
                }
            }
            out.push(MeshNode {
                name: opt(no, "name")
                    .map(|x| strv(x, "name"))
                    .transpose()?
                    .map(str::to_owned),
                parent: None,
                local: matrix(no)?,
            });
            if let Some(ch) = opt(no, "children") {
                for c in arr(ch, "children")? {
                    let j = index(c, "child")?;
                    if j >= ns.len() || parents[j].replace(i as u32).is_some() {
                        return Err(GlbIoError::Detail("node children".into()));
                    }
                }
            }
        }
        let mesh_node = mesh_node.ok_or(GlbIoError::Detail("no mesh node".into()))?;
        for (i, p) in parents.into_iter().enumerate() {
            out[i].parent = p;
        }
        let nodes = MeshNodes {
            nodes: out,
            mesh_node,
        };
        nodes
            .source_transform()
            .map_err(|_| GlbIoError::Detail("node graph".into()))?;
        mesh.set_nodes_from_glb(nodes);
    }
    Ok(mesh)
}

#[derive(Default)]
struct Bin {
    bytes: Vec<u8>,
    views: Vec<(usize, usize, u32)>,
    accessors: Vec<String>,
}
impl Bin {
    fn align(&mut self) {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
    }
    fn add(&mut self, data: &[u8], target: u32) -> usize {
        self.align();
        let off = self.bytes.len();
        self.bytes.extend_from_slice(data);
        let i = self.views.len();
        self.views.push((off, data.len(), target));
        i
    }
}
fn js(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
fn jnum(n: usize) -> String {
    n.to_string()
}

type VertexKey = (u32, Option<[u32; 2]>, Option<[u32; 3]>);

pub fn write_mesh_glb_bytes(mesh: &Mesh) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write_mesh_glb_writer(mesh, &mut out)?;
    Ok(out)
}
pub fn write_mesh_glb_writer(mesh: &Mesh, mut writer: impl Write) -> Result<()> {
    let c = mesh.columns();
    let has_uv = !c.uv_sets.is_empty();
    let has_n = c.corner_normals.is_some() || c.vertex_normals.is_some();
    let mut bin = Bin::default();
    let mut primitives = Vec::new();
    let mut mats = Vec::new();
    if let Some(lib) = mesh.materials() {
        mats = lib.materials.clone();
    }
    let mut groups: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for f in mesh.faces().iter() {
        groups
            .entry(mesh.face_material(f)?.unwrap_or(NO_MATERIAL))
            .or_default()
            .push(f);
    }
    for (mat, faces) in groups {
        let mut map: HashMap<VertexKey, u32> = HashMap::new();
        let mut pos = Vec::new();
        let mut uv = Vec::new();
        let mut nor = Vec::new();
        let mut idx = Vec::new();
        for f in faces {
            for i in 0..3 {
                let corner = f * 3 + i;
                let v = mesh.corner_vertex(corner)?;
                let u = if has_uv {
                    Some(mesh.corner_uv(0, corner)?.map(f32::to_bits))
                } else {
                    None
                };
                let n = if has_n {
                    match mesh.corner_normal(corner)? {
                        Some(x) => Some(x.map(f32::to_bits)),
                        None => mesh.vertex_normal(v)?.map(|x| x.map(f32::to_bits)),
                    }
                } else {
                    None
                };
                if has_n && n.is_none() {
                    return Err(GlbIoError::Unsupported("missing normal attribute"));
                }
                let key = (v, u, n);
                let id = if let Some(id) = map.get(&key) {
                    *id
                } else {
                    let id = map.len() as u32;
                    map.insert(key, id);
                    let p = mesh.position(v)?;
                    for x in p {
                        pos.extend_from_slice(&x.to_le_bytes());
                    }
                    if let Some(x) = u {
                        for y in x.map(f32::from_bits) {
                            uv.extend_from_slice(&y.to_le_bytes());
                        }
                    }
                    if let Some(x) = n {
                        for y in x.map(f32::from_bits) {
                            nor.extend_from_slice(&y.to_le_bytes());
                        }
                    }
                    id
                };
                idx.push(id);
            }
        }
        let pv = bin.add(&pos, 34962);
        let pa = bin.accessors.len();
        bin.accessors.push(format!(
            "{{\"bufferView\":{},\"componentType\":5126,\"count\":{},\"type\":\"VEC3\"}}",
            pv,
            map.len()
        ));
        let mut attrs = format!("\"POSITION\":{}", pa);
        if has_uv {
            let v = bin.add(&uv, 34962);
            let a = bin.accessors.len();
            bin.accessors.push(format!(
                "{{\"bufferView\":{},\"componentType\":5126,\"count\":{},\"type\":\"VEC2\"}}",
                v,
                map.len()
            ));
            attrs.push_str(&format!(",\"TEXCOORD_0\":{}", a));
        }
        if has_n {
            let v = bin.add(&nor, 34962);
            let a = bin.accessors.len();
            bin.accessors.push(format!(
                "{{\"bufferView\":{},\"componentType\":5126,\"count\":{},\"type\":\"VEC3\"}}",
                v,
                map.len()
            ));
            attrs.push_str(&format!(",\"NORMAL\":{}", a));
        }
        let ib = if map.len() <= u16::MAX as usize {
            let d = idx
                .iter()
                .flat_map(|x| (*x as u16).to_le_bytes())
                .collect::<Vec<_>>();
            let v = bin.add(&d, 34963);
            let a = bin.accessors.len();
            bin.accessors.push(format!(
                "{{\"bufferView\":{},\"componentType\":5123,\"count\":{},\"type\":\"SCALAR\"}}",
                v,
                idx.len()
            ));
            a
        } else {
            let d = idx.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>();
            let v = bin.add(&d, 34963);
            let a = bin.accessors.len();
            bin.accessors.push(format!(
                "{{\"bufferView\":{},\"componentType\":5125,\"count\":{},\"type\":\"SCALAR\"}}",
                v,
                idx.len()
            ));
            a
        };
        let mut p = format!("{{\"attributes\":{{{attrs}}},\"indices\":{ib}");
        if mat != NO_MATERIAL {
            p.push_str(&format!(",\"material\":{}", mat));
        }
        p.push('}');
        primitives.push(p);
    }
    let mut images = String::new();
    let mut textures = String::new();
    if let Some(lib) = mesh.materials() {
        for (i, name) in lib.textures.iter().enumerate() {
            let b = mesh
                .texture_bytes()
                .and_then(|x| x.get(i))
                .filter(|x| !x.is_empty())
                .ok_or(GlbIoError::Unsupported(
                    "textured material without embedded bytes",
                ))?;
            let mime = if b.starts_with(&[0x89, b'P', b'N', b'G']) {
                "image/png"
            } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
                "image/jpeg"
            } else {
                return Err(GlbIoError::Unsupported("image must be PNG or JPEG"));
            };
            let v = bin.add(b, 0);
            images.push_str(&format!(
                "{}{{\"bufferView\":{},\"mimeType\":{}}}",
                if i > 0 { "," } else { "" },
                v,
                js(mime)
            ));
            textures.push_str(&format!(
                "{}{{\"source\":{}}}",
                if i > 0 { "," } else { "" },
                i
            ));
            let _ = name;
        }
    }
    let mut materials = String::new();
    for (i, m) in mats.iter().enumerate() {
        let mut s = format!("{}{{", if i > 0 { "," } else { "" });
        if let Some(n) = &m.name {
            s.push_str(&format!("\"name\":{},", js(n)));
        }
        s.push_str("\"pbrMetallicRoughness\":{");
        if let Some(t) = m.base_color {
            s.push_str(&format!(
                "\"baseColorTexture\":{{\"index\":{},\"texCoord\":{}}}",
                t.texture, t.uv_set
            ));
        }
        s.push_str("}}");
        materials.push_str(&s);
    }
    let nodes = if let Some(ns) = mesh.nodes() {
        let mut x = String::new();
        let mut children = vec![Vec::new(); ns.nodes.len()];
        for (i, node) in ns.nodes.iter().enumerate() {
            if let Some(parent) = node.parent {
                children[parent as usize].push(i);
            }
        }
        for (i, n) in ns.nodes.iter().enumerate() {
            let mut s = format!("{}{{", if i > 0 { "," } else { "" });
            if let Some(name) = &n.name {
                s.push_str(&format!("\"name\":{},", js(name)));
            }
            let vals = n
                .local
                .cols
                .iter()
                .flatten()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(",");
            s.push_str(&format!("\"matrix\":[{}]", vals));
            if i as u32 == ns.mesh_node {
                s.push_str(",\"mesh\":0");
            }
            if !children[i].is_empty() {
                s.push_str(&format!(
                    ",\"children\":[{}]",
                    children[i]
                        .iter()
                        .map(|child| child.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                ));
            }
            s.push('}');
            x.push_str(&s);
        }
        x
    } else {
        "{\"mesh\":0}".into()
    };
    let scene_nodes = if let Some(ns) = mesh.nodes() {
        (0..ns.nodes.len())
            .filter(|i| ns.nodes[*i].parent.is_none())
            .map(jnum)
            .collect::<Vec<_>>()
            .join(",")
    } else {
        "0".into()
    };
    let views = bin
        .views
        .iter()
        .map(|(o, l, t)| {
            format!(
                "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{},\"target\":{}}}",
                o, l, t
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let mat_json = if mats.is_empty() {
        String::new()
    } else {
        format!(",\"materials\":[{}]", materials)
    };
    let tex_json = if textures.is_empty() {
        String::new()
    } else {
        format!(",\"textures\":[{}],\"images\":[{}]", textures, images)
    };
    let json = format!(
        "{{\"asset\":{{\"version\":\"2.0\"}},\"buffers\":[{{\"byteLength\":{}}}],\"bufferViews\":[{}],\"accessors\":[{}],\"meshes\":[{{\"primitives\":[{}]}}],\"nodes\":[{}],\"scenes\":[{{\"nodes\":[{}]}}],\"scene\":0{}{} }}",
        bin.bytes.len(),
        views,
        bin.accessors.join(","),
        primitives.join(","),
        nodes,
        scene_nodes,
        mat_json,
        tex_json
    );
    let mut j = json.into_bytes();
    while !j.len().is_multiple_of(4) {
        j.push(b' ');
    }
    let mut b = bin.bytes;
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
    let total = 12 + 8 + j.len() + 8 + b.len();
    writer.write_all(&0x46546c67u32.to_le_bytes())?;
    writer.write_all(&2u32.to_le_bytes())?;
    writer.write_all(&(total as u32).to_le_bytes())?;
    writer.write_all(&(j.len() as u32).to_le_bytes())?;
    writer.write_all(&0x4e4f534au32.to_le_bytes())?;
    writer.write_all(&j)?;
    writer.write_all(&(b.len() as u32).to_le_bytes())?;
    writer.write_all(&0x004e4942u32.to_le_bytes())?;
    writer.write_all(&b)?;
    Ok(())
}

pub fn read_mesh_glb_reader(mut r: impl Read) -> Result<Mesh> {
    let mut b = Vec::new();
    r.read_to_end(&mut b)?;
    read_mesh_glb_bytes(&b)
}
