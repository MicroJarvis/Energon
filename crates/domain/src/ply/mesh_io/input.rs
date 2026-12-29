//! Extra mesh encodings only. Keep the Gaussian parser and the binary
//! validation API strict. Convert ASCII scalars using their declared widths.
use super::*;

pub(super) fn header(bytes: &[u8]) -> Result<(PlyHeader, bool)> {
    let text = std::str::from_utf8(bytes).map_err(|_| Unsupported("invalid header"))?;
    let ascii = |line: &str| line.split_ascii_whitespace().eq(["format", "ascii", "1.0"]);
    if !text.lines().any(ascii) {
        return Ok((parse_ply_header(bytes)?, false));
    }
    let mut binary = String::new();
    for line in text.lines() {
        binary.push_str(if ascii(line) {
            "format binary_little_endian 1.0"
        } else {
            line
        });
        binary.push('\n');
    }
    Ok((parse_ply_header(binary.as_bytes())?, true))
}

pub(super) fn ascii(
    mut reader: impl BufRead,
    header: &PlyHeader,
    layout: Layout,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut line = String::new();
    let mut record = |fields: &[Ty]| -> Result<()> {
        line.clear();
        reader.by_ref().take(4097).read_line(&mut line)?;
        if line.len() > 4096 {
            return Err(Unsupported("ASCII row too long"));
        }
        let mut tokens = line.split_ascii_whitespace();
        for ty in fields {
            let text = tokens.next().ok_or(Unsupported("truncated ASCII row"))?;
            macro_rules! put {
                ($t:ty) => {
                    bytes.extend_from_slice(
                        &text
                            .parse::<$t>()
                            .map_err(|_| Unsupported("invalid ASCII scalar"))?
                            .to_le_bytes(),
                    )
                };
            }
            match ty {
                Ty::Float => put!(f32),
                Ty::Double => put!(f64),
                Ty::UChar => put!(u8),
                Ty::Char => put!(i8),
                Ty::UShort => put!(u16),
                Ty::Short => put!(i16),
                Ty::UInt => put!(u32),
                Ty::Int => put!(i32),
            }
        }
        if tokens.next().is_some() {
            return Err(Unsupported("extra ASCII field"));
        }
        Ok(())
    };
    let fields = header.elements[0]
        .properties
        .iter()
        .map(|p| match p {
            PlyProperty::Scalar { ty, .. } => Ok(*ty),
            _ => Err(Unsupported("expected vertex scalars")),
        })
        .collect::<Result<Vec<_>>>()?;
    for _ in 0..layout.vertices {
        record(&fields)?;
    }
    for _ in 0..layout.faces {
        record(&[layout.count, layout.index, layout.index, layout.index])?;
    }
    if !reader.fill_buf()?.is_empty() {
        return Err(Unsupported("trailing ASCII records"));
    }
    Ok(bytes)
}

pub(super) struct Attributes {
    pub uv: Option<[usize; 2]>,
    pub doubles: Vec<usize>,
}

impl Attributes {
    pub fn parse(header: &PlyHeader) -> Result<(Self, Layout)> {
        let mut normalized = header.clone();
        let Some(vertex) = normalized.elements.first_mut() else {
            return Err(Unsupported("missing vertex"));
        };
        let original = &header.elements[0];
        let mut doubles = Vec::new();
        let mut offset = 0;
        for prop in &mut vertex.properties {
            let width = prop
                .fixed_byte_size()
                .ok_or(Unsupported("expected vertex scalars"))?;
            if let PlyProperty::Scalar {
                ty: ty @ Ty::Double,
                ..
            } = prop
            {
                doubles.push(offset);
                *ty = Ty::Float;
            }
            offset += width;
        }
        let mut uv = None;
        for pair in [["u", "v"], ["s", "t"], ["texture_u", "texture_v"]] {
            if !vertex.properties.iter().any(|p| pair.contains(&p.name())) {
                continue;
            }
            if uv.is_some() {
                return Err(Unsupported("ambiguous UV sets"));
            }
            uv = Some([
                find_scalar_offset(original, pair[0])?,
                find_scalar_offset(original, pair[1])?,
            ]);
            vertex.properties.retain(|p| !matches!(p, PlyProperty::Scalar{ty:Ty::Float,name} if pair.contains(&name.as_str())));
        }
        // The original closed schema still checks kind, complete attribute
        // groups, face encoding, index bounds and the vertex/corner limits.
        let mut layout = Layout::parse(&normalized)?;
        layout.stride = offset;
        layout.xyz = offsets(original, XYZ)?;
        if layout.normals.is_some() {
            layout.normals = Some(offsets(original, NORMAL)?);
        }
        if layout.rgb.is_some() {
            layout.rgb = Some(offsets(original, RGB)?);
        }
        Ok((Self { uv, doubles }, layout))
    }

    pub fn scalar(&self, record: &[u8; 67], offset: usize) -> f64 {
        if self.doubles.contains(&offset) {
            let mut bytes = [0; 8];
            bytes.copy_from_slice(&record[offset..offset + 8]);
            f64::from_le_bytes(bytes)
        } else {
            f64::from(read_f32_le(record, offset))
        }
    }
}
