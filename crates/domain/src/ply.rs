//! PLY schema classification, binary payload contract validation, and strict "refuse to guess"
//! rejection rules for Mesh PLY, 3DGS PLY, and OBJ index bounds.

pub mod mesh_io;

use crate::gaussian::{LogScale, QuaternionWxyz, ShDegree};
use energon_core::coord::FrameMetadata;
use energon_core::error::ContractError;
use std::collections::HashSet;

/// Supported PLY encoding format for M0 binary fixtures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlyFormat {
    BinaryLittleEndian1_0,
}

/// PLY scalar property data type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlyScalarType {
    Char,
    UChar,
    Short,
    UShort,
    Int,
    UInt,
    Float,
    Double,
}

impl PlyScalarType {
    pub const fn byte_size(self) -> usize {
        match self {
            Self::Char | Self::UChar => 1,
            Self::Short | Self::UShort => 2,
            Self::Int | Self::UInt | Self::Float => 4,
            Self::Double => 8,
        }
    }

    pub fn from_token(token: &str) -> Result<Self, ContractError> {
        match token {
            "char" | "int8" => Ok(Self::Char),
            "uchar" | "uint8" => Ok(Self::UChar),
            "short" | "int16" => Ok(Self::Short),
            "ushort" | "uint16" => Ok(Self::UShort),
            "int" | "int32" => Ok(Self::Int),
            "uint" | "uint32" => Ok(Self::UInt),
            "float" | "float32" => Ok(Self::Float),
            "double" | "float64" => Ok(Self::Double),
            _ => Err(ContractError::MalformedHeader {
                detail: format!("unsupported PLY scalar type `{token}`"),
            }),
        }
    }
}

/// Property declared inside a PLY element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlyProperty {
    Scalar {
        ty: PlyScalarType,
        name: String,
    },
    List {
        count_ty: PlyScalarType,
        item_ty: PlyScalarType,
        name: String,
    },
}

impl PlyProperty {
    pub fn name(&self) -> &str {
        match self {
            Self::Scalar { name, .. } | Self::List { name, .. } => name,
        }
    }

    pub const fn fixed_byte_size(&self) -> Option<usize> {
        match self {
            Self::Scalar { ty, .. } => Some(ty.byte_size()),
            Self::List { .. } => None,
        }
    }
}

/// Element declared inside a PLY header (e.g. `vertex`, `face`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlyElement {
    pub name: String,
    pub count: usize,
    pub properties: Vec<PlyProperty>,
}

impl PlyElement {
    /// Fixed per-record byte stride if all properties are scalar.
    pub fn fixed_stride(&self) -> Option<usize> {
        let mut stride = 0usize;
        for prop in &self.properties {
            stride = stride.checked_add(prop.fixed_byte_size()?)?;
        }
        Some(stride)
    }
}

/// Parsed PLY header and payload byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlyHeader {
    pub format: PlyFormat,
    pub elements: Vec<PlyElement>,
    pub payload_offset: usize,
}

impl PlyHeader {
    pub fn element(&self, name: &str) -> Option<&PlyElement> {
        self.elements.iter().find(|e| e.name == name)
    }
}

/// Unambiguous asset kind determined strictly from PLY schema (never guessed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlyAssetKind {
    Mesh,
    Gaussian { sh_degree: ShDegree },
}

/// Policy controlling which complete SH degrees are accepted in PLY classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlyShPolicy {
    /// M0 P0 profile: only SH0 (0 rest) and SH3 (45 rest) are permitted.
    M0Strict,
    /// Complete SH0..=SH3 (0, 9, 24, or 45 rest coefficients).
    CompleteSh0ToSh3,
}

/// Frame metadata requirement for the operation being validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameRequirement {
    /// Only validate raw PLY syntax, schema classification, and record attributes.
    ImportOnly,
    /// Require explicit physical length units (e.g. mm/cm/m edit thresholds).
    AbsoluteEdit,
    /// Require explicit length units AND a complete invertible `source_to_canonical` transform.
    WorldSpaceOperation,
}

/// Summary returned when a PLY input passes all contract checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlyValidationSummary {
    pub kind: PlyAssetKind,
    pub vertex_count: usize,
    pub face_count: usize,
}

/// Summary returned when an OBJ input passes basic index-bound validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjValidationSummary {
    pub vertex_count: usize,
    pub face_count: usize,
}

/// Parse a binary little-endian PLY header strictly without guessing.
pub fn parse_ply_header(bytes: &[u8]) -> Result<PlyHeader, ContractError> {
    let (header_bytes, payload_offset) = split_ply_header(bytes)?;

    let header_str =
        std::str::from_utf8(header_bytes).map_err(|_| ContractError::MalformedHeader {
            detail: "PLY header is not valid ASCII/UTF-8".to_string(),
        })?;

    let mut lines = header_str.lines();
    let Some(first) = lines.next() else {
        return Err(ContractError::InvalidMagic { expected: "ply" });
    };
    if first != "ply" {
        return Err(ContractError::InvalidMagic { expected: "ply" });
    }

    let mut format: Option<PlyFormat> = None;
    let mut elements: Vec<PlyElement> = Vec::new();

    for raw_line in lines {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("comment ") || line == "comment" {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        match tokens.as_slice() {
            ["format", "binary_little_endian", "1.0"] => {
                if format.is_some() {
                    return Err(ContractError::MalformedHeader {
                        detail: "duplicate PLY format declaration".to_string(),
                    });
                }
                format = Some(PlyFormat::BinaryLittleEndian1_0);
            }
            ["format", ..] => {
                return Err(ContractError::MalformedHeader {
                    detail: format!("unsupported PLY format `{line}`"),
                });
            }
            ["element", name, count_str] => {
                let count =
                    count_str
                        .parse::<usize>()
                        .map_err(|_| ContractError::MalformedHeader {
                            detail: format!("invalid element count `{count_str}`"),
                        })?;
                elements.push(PlyElement {
                    name: (*name).to_string(),
                    count,
                    properties: Vec::new(),
                });
            }
            ["property", "list", count_ty, item_ty, name] => {
                let current =
                    elements
                        .last_mut()
                        .ok_or_else(|| ContractError::MalformedHeader {
                            detail: "property declared before any element".to_string(),
                        })?;
                current.properties.push(PlyProperty::List {
                    count_ty: PlyScalarType::from_token(count_ty)?,
                    item_ty: PlyScalarType::from_token(item_ty)?,
                    name: (*name).to_string(),
                });
            }
            ["property", ty, name] => {
                let current =
                    elements
                        .last_mut()
                        .ok_or_else(|| ContractError::MalformedHeader {
                            detail: "property declared before any element".to_string(),
                        })?;
                current.properties.push(PlyProperty::Scalar {
                    ty: PlyScalarType::from_token(ty)?,
                    name: (*name).to_string(),
                });
            }
            _ => {
                return Err(ContractError::MalformedHeader {
                    detail: format!("unrecognized PLY header line `{line}`"),
                });
            }
        }
    }

    let Some(format) = format else {
        return Err(ContractError::MalformedHeader {
            detail: "missing PLY format line".to_string(),
        });
    };

    let header = PlyHeader {
        format,
        elements,
        payload_offset,
    };
    validate_header_uniqueness(&header)?;
    Ok(header)
}

/// Strictly validate that all element names and per-element property names in a `PlyHeader`
/// are unique, rejecting duplicates deterministically regardless of declaration order.
pub fn validate_header_uniqueness(header: &PlyHeader) -> Result<(), ContractError> {
    let mut seen_elements: HashSet<&str> = HashSet::with_capacity(header.elements.len());
    for elem in &header.elements {
        if !seen_elements.insert(elem.name.as_str()) {
            return Err(ContractError::MalformedHeader {
                detail: format!("duplicate PLY element `{}`", elem.name),
            });
        }
        let mut seen_props: HashSet<&str> = HashSet::with_capacity(elem.properties.len());
        for prop in &elem.properties {
            let prop_name = prop.name();
            if !seen_props.insert(prop_name) {
                if prop_name.starts_with("f_rest_") {
                    let rest_count = elem
                        .properties
                        .iter()
                        .filter(|p| p.name().starts_with("f_rest_"))
                        .count();
                    return Err(ContractError::InvalidShLayout {
                        rest_property_count: rest_count,
                        detail: "duplicate f_rest property",
                    });
                }
                return Err(ContractError::MalformedHeader {
                    detail: format!(
                        "duplicate PLY property `{prop_name}` in element `{}`",
                        elem.name
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Classify a PLY header strictly into `Mesh` or `Gaussian { sh_degree }`.
///
/// Refuses to guess on ambiguous schemas (e.g., XYZ-only point clouds like `ambiguous.ply`,
/// hybrid face+Gaussian headers, or partial SH rest layouts like `partial_sh.ply`).
pub fn classify_ply_header(
    header: &PlyHeader,
    sh_policy: PlyShPolicy,
) -> Result<PlyAssetKind, ContractError> {
    validate_header_uniqueness(header)?;

    let vertex = header
        .element("vertex")
        .ok_or_else(|| ContractError::AmbiguousPlyKind {
            vertex_properties: Vec::new(),
            has_faces: header.element("face").is_some(),
        })?;

    let prop_names: Vec<String> = vertex
        .properties
        .iter()
        .map(|p| p.name().to_string())
        .collect();
    let has_faces = header.element("face").is_some();

    let has_xyz =
        has_float_prop(vertex, "x") && has_float_prop(vertex, "y") && has_float_prop(vertex, "z");
    if !has_xyz {
        return Err(ContractError::AmbiguousPlyKind {
            vertex_properties: prop_names,
            has_faces,
        });
    }

    let has_any_gs_prop = vertex.properties.iter().any(|p| {
        let name = p.name();
        name.starts_with("f_dc_")
            || name.starts_with("f_rest_")
            || name == "opacity"
            || name.starts_with("scale_")
            || name.starts_with("rot_")
    });

    if has_faces {
        if has_any_gs_prop {
            // Hybrid schema combining faces and Gaussian properties: refuse to guess.
            return Err(ContractError::AmbiguousPlyKind {
                vertex_properties: prop_names,
                has_faces: true,
            });
        }
        let face = header.element("face").expect("checked above");
        let has_vertex_indices = face
            .properties
            .iter()
            .any(|p| matches!(p, PlyProperty::List { name, .. } if name == "vertex_indices"));
        if !has_vertex_indices {
            return Err(ContractError::AmbiguousPlyKind {
                vertex_properties: prop_names,
                has_faces: true,
            });
        }
        return Ok(PlyAssetKind::Mesh);
    }

    if !has_any_gs_prop {
        // XYZ-only (or XYZ+normal/color without faces and without Gaussian attributes): refuse to guess.
        return Err(ContractError::AmbiguousPlyKind {
            vertex_properties: prop_names,
            has_faces: false,
        });
    }

    // Validate complete Gaussian schema.
    let required_gs_floats = [
        "f_dc_0", "f_dc_1", "f_dc_2", "opacity", "scale_0", "scale_1", "scale_2", "rot_0", "rot_1",
        "rot_2", "rot_3",
    ];
    if !required_gs_floats
        .iter()
        .all(|name| has_float_prop(vertex, name))
    {
        return Err(ContractError::AmbiguousPlyKind {
            vertex_properties: prop_names,
            has_faces: false,
        });
    }

    // Validate SH rest properties strictly: must be float, sequential f_rest_0..N, and a complete degree.
    let mut rest_indices: Vec<usize> = Vec::new();
    for prop in &vertex.properties {
        if let Some(suffix) = prop.name().strip_prefix("f_rest_") {
            if !matches!(
                prop,
                PlyProperty::Scalar {
                    ty: PlyScalarType::Float,
                    ..
                }
            ) {
                return Err(ContractError::InvalidShLayout {
                    rest_property_count: rest_indices.len() + 1,
                    detail: "f_rest properties must be float32 scalars",
                });
            }
            let idx = suffix
                .parse::<usize>()
                .map_err(|_| ContractError::InvalidShLayout {
                    rest_property_count: rest_indices.len() + 1,
                    detail: "f_rest property suffix must be a non-negative integer",
                })?;
            rest_indices.push(idx);
        }
    }

    let expected_seq: Vec<usize> = (0..rest_indices.len()).collect();
    if rest_indices != expected_seq {
        return Err(ContractError::InvalidShLayout {
            rest_property_count: rest_indices.len(),
            detail: "f_rest properties must be sequential f_rest_0..N-1",
        });
    }

    let sh_degree = ShDegree::from_rest_total_rgb(rest_indices.len())?;
    if sh_policy == PlyShPolicy::M0Strict && !matches!(sh_degree, ShDegree::Sh0 | ShDegree::Sh3) {
        return Err(ContractError::InvalidShLayout {
            rest_property_count: rest_indices.len(),
            detail: "M0 strict profile permits only SH0 (0 rest) or SH3 (45 rest)",
        });
    }

    Ok(PlyAssetKind::Gaussian { sh_degree })
}

/// Validate a binary little-endian PLY payload end-to-end against Energon's coordinate,
/// attribute, schema classification, and frame-metadata contracts.
pub fn validate_ply_bytes(
    bytes: &[u8],
    frame: &FrameMetadata,
    requirement: FrameRequirement,
    sh_policy: PlyShPolicy,
) -> Result<PlyValidationSummary, ContractError> {
    let header = parse_ply_header(bytes)?;
    let payload = &bytes[header.payload_offset..];

    let vertex = header
        .element("vertex")
        .ok_or_else(|| ContractError::AmbiguousPlyKind {
            vertex_properties: Vec::new(),
            has_faces: header.element("face").is_some(),
        })?;
    let vertex_stride = vertex
        .fixed_stride()
        .ok_or_else(|| ContractError::MalformedHeader {
            detail: "vertex element must consist of fixed-size scalar properties".to_string(),
        })?;
    let vertex_bytes =
        vertex
            .count
            .checked_mul(vertex_stride)
            .ok_or_else(|| ContractError::MalformedHeader {
                detail: "vertex payload byte size overflow".to_string(),
            })?;

    // Check payload length first for single-element vertex-only files (matches verify.py).
    if header.element("face").is_none() && payload.len() != vertex_bytes {
        return Err(ContractError::TruncatedPayload {
            expected_bytes: vertex_bytes,
            actual_bytes: payload.len(),
        });
    }

    let kind = classify_ply_header(&header, sh_policy)?;

    let face_count = match kind {
        PlyAssetKind::Mesh => {
            if payload.len() < vertex_bytes {
                return Err(ContractError::TruncatedPayload {
                    expected_bytes: vertex_bytes,
                    actual_bytes: payload.len(),
                });
            }
            validate_mesh_records(
                vertex,
                header.element("face").expect("mesh has face"),
                payload,
                vertex_bytes,
            )?
        }
        PlyAssetKind::Gaussian { .. } => {
            validate_gaussian_records(vertex, payload, vertex_stride)?;
            0
        }
    };

    // Enforce strict frame metadata requirements without guessing.
    match requirement {
        FrameRequirement::ImportOnly => {}
        FrameRequirement::AbsoluteEdit => {
            frame.require_unit("absolute_edit")?;
        }
        FrameRequirement::WorldSpaceOperation => {
            frame.require_source_transform("world_crop")?;
        }
    }

    Ok(PlyValidationSummary {
        kind,
        vertex_count: vertex.count,
        face_count,
    })
}

/// Validate minimal static OBJ vertex and 1-based face index bounds (covers `negative/invalid.obj`).
pub fn validate_obj_indices(text: &str) -> Result<ObjValidationSummary, ContractError> {
    let mut vertex_count = 0usize;
    let mut face_count = 0usize;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(tag) = parts.next() else {
            continue;
        };
        match tag {
            "v" => {
                let coords: Vec<&str> = parts.collect();
                if coords.len() < 3 {
                    return Err(ContractError::MalformedHeader {
                        detail: format!("OBJ vertex line has fewer than 3 coordinates: `{line}`"),
                    });
                }
                for (axis_idx, tok) in coords.iter().take(3).enumerate() {
                    let val = tok
                        .parse::<f64>()
                        .map_err(|_| ContractError::MalformedHeader {
                            detail: format!("invalid OBJ float `{tok}`"),
                        })?;
                    if !val.is_finite() {
                        let field = ["x", "y", "z"][axis_idx];
                        return Err(ContractError::NonFiniteValue {
                            field,
                            index: Some(vertex_count),
                        });
                    }
                }
                vertex_count += 1;
            }
            "f" => {
                let corners: Vec<&str> = parts.collect();
                if corners.len() < 3 {
                    return Err(ContractError::UnsupportedFaceArity {
                        face_index: face_count,
                        arity: corners.len(),
                    });
                }
                for token in corners {
                    let pos_str = token.split('/').next().unwrap_or("");
                    let raw_idx =
                        pos_str
                            .parse::<i64>()
                            .map_err(|_| ContractError::MalformedHeader {
                                detail: format!("invalid OBJ face vertex index `{pos_str}`"),
                            })?;
                    let valid = if raw_idx > 0 {
                        (raw_idx as usize) <= vertex_count
                    } else if raw_idx < 0 {
                        raw_idx.unsigned_abs() as usize <= vertex_count
                    } else {
                        false
                    };
                    if !valid {
                        return Err(ContractError::IndexOutOfBounds {
                            element_index: face_count,
                            vertex_index: raw_idx,
                            vertex_count,
                        });
                    }
                }
                face_count += 1;
            }
            _ => {}
        }
    }

    Ok(ObjValidationSummary {
        vertex_count,
        face_count,
    })
}

fn validate_mesh_records(
    vertex: &PlyElement,
    face: &PlyElement,
    payload: &[u8],
    vertex_bytes: usize,
) -> Result<usize, ContractError> {
    let vertex_stride = vertex.fixed_stride().expect("validated scalar stride");
    let float_fields = collect_float_offsets(vertex);
    for v_idx in 0..vertex.count {
        let base = v_idx * vertex_stride;
        for &(offset, field_name) in &float_fields {
            let val = read_f32_le(payload, base + offset);
            if !val.is_finite() {
                return Err(ContractError::NonFiniteValue {
                    field: field_name,
                    index: Some(v_idx),
                });
            }
        }
    }

    let list_prop = face
        .properties
        .iter()
        .find_map(|p| match p {
            PlyProperty::List {
                count_ty,
                item_ty,
                name,
            } if name == "vertex_indices" => Some((*count_ty, *item_ty)),
            _ => None,
        })
        .ok_or_else(|| ContractError::MalformedHeader {
            detail: "face element missing list property `vertex_indices`".to_string(),
        })?;

    let (count_ty, item_ty) = list_prop;
    let count_size = count_ty.byte_size();
    let item_size = item_ty.byte_size();

    let mut cursor = vertex_bytes;
    for f_idx in 0..face.count {
        if cursor + count_size > payload.len() {
            return Err(ContractError::TruncatedPayload {
                expected_bytes: cursor + count_size,
                actual_bytes: payload.len(),
            });
        }
        let arity = read_uint_le(payload, cursor, count_ty)?;
        cursor += count_size;

        let indices_bytes =
            arity
                .checked_mul(item_size)
                .ok_or_else(|| ContractError::MalformedHeader {
                    detail: "face index list byte size overflow".to_string(),
                })?;
        if cursor + indices_bytes > payload.len() {
            return Err(ContractError::TruncatedPayload {
                expected_bytes: cursor + indices_bytes,
                actual_bytes: payload.len(),
            });
        }
        if arity != 3 {
            return Err(ContractError::UnsupportedFaceArity {
                face_index: f_idx,
                arity,
            });
        }
        for _ in 0..arity {
            let idx = read_int_le(payload, cursor, item_ty)?;
            cursor += item_size;
            if idx < 0 || (idx as usize) >= vertex.count {
                return Err(ContractError::IndexOutOfBounds {
                    element_index: f_idx,
                    vertex_index: idx,
                    vertex_count: vertex.count,
                });
            }
        }
    }

    if cursor != payload.len() {
        return Err(ContractError::TruncatedPayload {
            expected_bytes: cursor,
            actual_bytes: payload.len(),
        });
    }

    Ok(face.count)
}

fn validate_gaussian_records(
    vertex: &PlyElement,
    payload: &[u8],
    vertex_stride: usize,
) -> Result<(), ContractError> {
    let float_fields = collect_float_offsets(vertex);
    let scale_offsets = [
        find_scalar_offset(vertex, "scale_0")?,
        find_scalar_offset(vertex, "scale_1")?,
        find_scalar_offset(vertex, "scale_2")?,
    ];
    let rot_offsets = [
        find_scalar_offset(vertex, "rot_0")?,
        find_scalar_offset(vertex, "rot_1")?,
        find_scalar_offset(vertex, "rot_2")?,
        find_scalar_offset(vertex, "rot_3")?,
    ];

    for v_idx in 0..vertex.count {
        let base = v_idx * vertex_stride;
        for &(offset, field_name) in &float_fields {
            let val = read_f32_le(payload, base + offset);
            if !val.is_finite() {
                return Err(ContractError::NonFiniteValue {
                    field: field_name,
                    index: Some(v_idx),
                });
            }
        }
        let scales = [
            f64::from(read_f32_le(payload, base + scale_offsets[0])),
            f64::from(read_f32_le(payload, base + scale_offsets[1])),
            f64::from(read_f32_le(payload, base + scale_offsets[2])),
        ];
        LogScale::new_indexed(scales, Some(v_idx))?;

        let q = [
            f64::from(read_f32_le(payload, base + rot_offsets[0])),
            f64::from(read_f32_le(payload, base + rot_offsets[1])),
            f64::from(read_f32_le(payload, base + rot_offsets[2])),
            f64::from(read_f32_le(payload, base + rot_offsets[3])),
        ];
        QuaternionWxyz::from_raw_preserve_sign_indexed(q, Some(v_idx))?;
    }

    Ok(())
}

fn has_float_prop(element: &PlyElement, name: &str) -> bool {
    element.properties.iter().any(|p| {
        matches!(
            p,
            PlyProperty::Scalar {
                ty: PlyScalarType::Float,
                name: prop_name,
            } if prop_name == name
        )
    })
}

fn find_scalar_offset(element: &PlyElement, target: &str) -> Result<usize, ContractError> {
    let mut offset = 0usize;
    for prop in &element.properties {
        if prop.name() == target {
            return Ok(offset);
        }
        offset += prop
            .fixed_byte_size()
            .ok_or_else(|| ContractError::MalformedHeader {
                detail: "unexpected list property in vertex element".to_string(),
            })?;
    }
    Err(ContractError::MalformedHeader {
        detail: format!("missing vertex property `{target}`"),
    })
}

fn collect_float_offsets(element: &PlyElement) -> Vec<(usize, &'static str)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for prop in &element.properties {
        if let PlyProperty::Scalar { ty, name } = prop {
            if *ty == PlyScalarType::Float {
                out.push((offset, canonical_field_label(name)));
            }
            offset += ty.byte_size();
        }
    }
    out
}

fn canonical_field_label(name: &str) -> &'static str {
    match name {
        "x" => "x",
        "y" => "y",
        "z" => "z",
        "nx" => "nx",
        "ny" => "ny",
        "nz" => "nz",
        "opacity" => "opacity",
        s if s.starts_with("f_dc_") => "f_dc",
        s if s.starts_with("f_rest_") => "f_rest",
        s if s.starts_with("scale_") => "scale",
        s if s.starts_with("rot_") => "rot",
        _ => "float",
    }
}

fn read_f32_le(bytes: &[u8], offset: usize) -> f32 {
    let arr: [u8; 4] = bytes[offset..offset + 4]
        .try_into()
        .expect("bounds checked before read");
    f32::from_le_bytes(arr)
}

fn read_uint_le(bytes: &[u8], offset: usize, ty: PlyScalarType) -> Result<usize, ContractError> {
    let val: usize = match ty {
        PlyScalarType::UChar => usize::from(bytes[offset]),
        PlyScalarType::UShort => usize::from(u16::from_le_bytes(
            bytes[offset..offset + 2]
                .try_into()
                .expect("bounds checked"),
        )),
        PlyScalarType::UInt => u32::from_le_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .expect("bounds checked"),
        ) as usize,
        _ => {
            return Err(ContractError::MalformedHeader {
                detail: "face list count type must be an unsigned integer".to_string(),
            });
        }
    };
    Ok(val)
}

fn read_int_le(bytes: &[u8], offset: usize, ty: PlyScalarType) -> Result<i64, ContractError> {
    let val: i64 = match ty {
        PlyScalarType::Char => i64::from(bytes[offset] as i8),
        PlyScalarType::UChar => i64::from(bytes[offset]),
        PlyScalarType::Short => i64::from(i16::from_le_bytes(
            bytes[offset..offset + 2]
                .try_into()
                .expect("bounds checked"),
        )),
        PlyScalarType::UShort => i64::from(u16::from_le_bytes(
            bytes[offset..offset + 2]
                .try_into()
                .expect("bounds checked"),
        )),
        PlyScalarType::Int => i64::from(i32::from_le_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .expect("bounds checked"),
        )),
        PlyScalarType::UInt => i64::from(u32::from_le_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .expect("bounds checked"),
        )),
        _ => {
            return Err(ContractError::MalformedHeader {
                detail: "face index item type must be an integer".to_string(),
            });
        }
    };
    Ok(val)
}

/// Scan raw PLY bytes line-by-line (LF or CRLF) to locate the exact standalone `end_header`
/// line without ever matching `end_header` inside `comment ...` or prefix/suffix text.
fn split_ply_header(bytes: &[u8]) -> Result<(&[u8], usize), ContractError> {
    let mut cursor = 0usize;
    let mut is_first_line = true;

    while cursor < bytes.len() {
        let Some(rel_nl) = bytes[cursor..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let line_end = cursor + rel_nl;
        let next_cursor = line_end + 1;
        let line_bytes = if line_end > cursor && bytes[line_end - 1] == b'\r' {
            &bytes[cursor..line_end - 1]
        } else {
            &bytes[cursor..line_end]
        };

        if is_first_line {
            if line_bytes != b"ply" {
                return Err(ContractError::InvalidMagic { expected: "ply" });
            }
            is_first_line = false;
        } else {
            if std::str::from_utf8(line_bytes).is_err() {
                return Err(ContractError::MalformedHeader {
                    detail: "PLY header is not valid ASCII/UTF-8".to_string(),
                });
            }
            if line_bytes == b"end_header" {
                return Ok((&bytes[..cursor], next_cursor));
            }
        }

        cursor = next_cursor;
    }

    if is_first_line {
        return Err(ContractError::InvalidMagic { expected: "ply" });
    }
    Err(ContractError::MalformedHeader {
        detail: "missing `end_header` terminator".to_string(),
    })
}
