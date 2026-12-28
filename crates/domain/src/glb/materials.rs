//! A texture index is not an image index. Preserve the indirection and sampler
//! state independently from the editable face-to-material column.
use super::*;
use GlbIoError::{Malformed, Unsupported};

#[derive(Default, PartialEq)]
pub(crate) struct Resources {
    pub images: Vec<Vec<u8>>,
    image_names: Vec<Option<String>>,
    textures: Vec<String>,
    samplers: Vec<String>,
    factors: Vec<(String, String)>,
}

fn properties(o: &Object, fields: &[&str]) -> Result<()> {
    if o.keys()
        .any(|k| k != "extras" && !fields.contains(&k.as_str()))
    {
        return Err(Unsupported("material or texture property"));
    }
    Ok(())
}
fn named(name: Option<&str>) -> String {
    name.map(|n| format!(r#","name":{}"#, js(n)))
        .unwrap_or_default()
}

fn sampler(o: &Object) -> Result<String> {
    properties(o, &["name", "magFilter", "minFilter", "wrapS", "wrapT"])?;
    let mut fields = Vec::new();
    if let Some(n) = name(o)? {
        fields.push(format!(r#""name":{}"#, js(&n)))
    }
    for key in ["magFilter", "minFilter", "wrapS", "wrapT"] {
        if let Some(n) = optional(o, key)? {
            let valid = match key {
                "magFilter" => matches!(n, 9728 | 9729),
                "minFilter" => matches!(n, 9728 | 9729 | 9984..=9987),
                _ => matches!(n, 33071 | 33648 | 10497),
            };
            if !valid {
                return Err(Malformed("texture sampler"));
            }
            fields.push(format!(r#""{key}":{n}"#))
        }
    }
    Ok(format!("{{{}}}", fields.join(",")))
}

fn factors(o: &Object, keys: &[&str]) -> Result<String> {
    let mut out = String::new();
    for key in keys {
        let Some(v) = o.get(*key) else { continue };
        let encoded = match (*key, v) {
            ("doubleSided", Json::Bool(b)) => b.to_string(),
            ("alphaMode", Json::String(s)) if matches!(s.as_str(), "OPAQUE" | "MASK" | "BLEND") => {
                js(s)
            }
            ("baseColorFactor" | "emissiveFactor", _) => {
                let vals = vecf(v, if *key == "baseColorFactor" { 4 } else { 3 }, key)?;
                if vals.iter().any(|x| !(0.0..=1.0).contains(x)) {
                    return Err(Malformed("color factor"));
                }
                format!("{vals:?}")
            }
            ("roughnessFactor" | "metallicFactor" | "alphaCutoff", Json::Number(x))
                if *x >= 0. && (*x <= 1. || *key == "alphaCutoff") =>
            {
                x.to_string()
            }
            _ => return Err(Malformed("material factor")),
        };
        out.push_str(&format!(r#","{key}":{encoded}"#))
    }
    Ok(out)
}

// Check container boundaries and MIME without re-encoding compressed pixels.
fn image_ok(data: &[u8], mime: &str) -> bool {
    if mime == "image/png" {
        if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
            return false;
        }
        let mut chunks = &data[8..];
        let mut first = true;
        let mut pixels = false;
        while chunks.len() >= 12 {
            let len = u32::from_be_bytes(chunks[..4].try_into().unwrap()) as usize;
            if len > chunks.len() - 12 {
                return false;
            }
            let ty = &chunks[4..8];
            if first
                && (ty != b"IHDR"
                    || len != 13
                    || chunks[8..12] == [0; 4]
                    || chunks[12..16] == [0; 4])
            {
                return false;
            }
            if ty == b"IEND" {
                return pixels && len == 0 && chunks.len() == 12;
            }
            pixels |= ty == b"IDAT" && len > 0;
            first = false;
            chunks = &chunks[12 + len..];
        }
        return false;
    }
    if mime != "image/jpeg" || !data.starts_with(&[255, 216]) || !data.ends_with(&[255, 217]) {
        return false;
    }
    let mut p = &data[2..];
    let mut frame = false;
    while p.len() >= 4 && p[0] == 255 {
        if p[1] == 255 {
            p = &p[1..];
            continue;
        }
        let len = u16::from_be_bytes([p[2], p[3]]) as usize;
        if len < 2 || len + 2 > p.len() {
            return false;
        }
        match p[1] {
            0xc0..=0xc2 => frame = len >= 8 && p[5..7] != [0; 2] && p[7..9] != [0; 2],
            0xda => return frame && len >= 6 && len + 4 < p.len(),
            _ => (),
        }
        p = &p[len + 2..];
    }
    false
}

pub(super) fn decode(
    root: &Object,
    views: &mut [data::View],
) -> Result<(MaterialLibrary, Resources)> {
    let mut res = Resources::default();
    let mut lib = MaterialLibrary::default();
    for item in list(root, "images")? {
        let o = obj(item, "image")?;
        if o.contains_key("uri") {
            return Err(Unsupported("image URI"));
        }
        properties(o, &["name", "bufferView", "mimeType"])?;
        let mime = strv(req(o, "mimeType")?, "mimeType")?;
        let bytes = views
            .get_mut(id(o, "bufferView")?)
            .ok_or(Malformed("image view"))?
            .image()?;
        if !image_ok(bytes, mime) {
            return Err(Malformed("PNG or JPEG payload"));
        }
        res.images.push(bytes.to_vec());
        res.image_names.push(name(o)?);
    }
    for s in list(root, "samplers")? {
        res.samplers.push(sampler(obj(s, "sampler")?)?)
    }
    for t in list(root, "textures")? {
        let o = obj(t, "texture")?;
        properties(o, &["name", "source", "sampler"])?;
        let src = id(o, "source")?;
        if src >= res.images.len() {
            return Err(Malformed("texture source"));
        }
        let mut fields = format!(r#""source":{src}{}"#, named(name(o)?.as_deref()));
        if let Some(i) = optional(o, "sampler")? {
            if i >= res.samplers.len() {
                return Err(Malformed("sampler index"));
            }
            fields.push_str(&format!(r#","sampler":{i}"#))
        }
        lib.textures
            .push(format!("glb:texture/{}", res.textures.len()));
        res.textures.push(format!("{{{fields}}}"));
    }
    for item in list(root, "materials")? {
        let o = obj(item, "material")?;
        properties(
            o,
            &[
                "name",
                "pbrMetallicRoughness",
                "alphaMode",
                "alphaCutoff",
                "doubleSided",
                "emissiveFactor",
            ],
        )?;
        let outer = factors(
            o,
            &["alphaMode", "alphaCutoff", "doubleSided", "emissiveFactor"],
        )?;
        let mut inner = String::new();
        let mut base_color = None;
        if let Some(p) = o.get("pbrMetallicRoughness") {
            let p = obj(p, "pbrMetallicRoughness")?;
            properties(
                p,
                &[
                    "baseColorTexture",
                    "baseColorFactor",
                    "roughnessFactor",
                    "metallicFactor",
                ],
            )?;
            inner = factors(p, &["baseColorFactor", "metallicFactor", "roughnessFactor"])?;
            if let Some(t) = p.get("baseColorTexture") {
                let t = obj(t, "baseColorTexture")?;
                properties(t, &["index", "texCoord"])?;
                if optional(t, "texCoord")?.unwrap_or(0) != 0 {
                    return Err(Unsupported("nonzero UV set"));
                }
                let idx = id(t, "index")?;
                if idx >= res.textures.len() {
                    return Err(Malformed("texture index"));
                }
                base_color = Some(TextureRef {
                    texture: idx as u32,
                    uv_set: 0,
                });
            }
        }
        res.factors.push((outer, inner));
        lib.materials.push(Material {
            name: name(o)?,
            base_color,
        });
    }
    if res
        .factors
        .iter()
        .all(|(a, b)| a.is_empty() && b.is_empty())
    {
        res.factors.clear()
    }
    Ok((lib, res))
}

pub(super) fn encode(mesh: &Mesh, bin: &mut write::Bin) -> Result<String> {
    let mut out = String::new();
    let mut table = |key: &str, rows: &[String]| {
        if !rows.is_empty() {
            out.push_str(&format!(r#","{key}":[{}]"#, rows.join(",")))
        }
    };
    let res = mesh.glb_resources.as_deref();
    if let Some(r) = res {
        let images = r
            .images
            .iter()
            .zip(&r.image_names)
            .map(|(bytes, name)| {
                let view = bin.add(bytes, 0);
                let mime = if bytes[0] == 255 {
                    "image/jpeg"
                } else {
                    "image/png"
                };
                format!(
                    r#"{{"bufferView":{view},"mimeType":"{mime}"{}}}"#,
                    named(name.as_deref())
                )
            })
            .collect::<Vec<_>>();
        table("images", &images);
        table("textures", &r.textures);
        table("samplers", &r.samplers);
    }
    if let Some(lib) = mesh.materials() {
        if lib.textures.len() != res.map_or(0, |r| r.textures.len()) {
            return Err(Unsupported("missing embedded texture"));
        }
        let mut rows = Vec::new();
        for (i, m) in lib.materials.iter().enumerate() {
            let (outer, inner) = res
                .and_then(|r| r.factors.get(i))
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .unwrap_or_default();
            let mut pbr = inner.to_owned();
            if let Some(t) = m.base_color {
                pbr.push_str(&format!(r#","baseColorTexture":{{"index":{}}}"#, t.texture))
            }
            rows.push(format!(
                r#"{{"pbrMetallicRoughness":{{{}}}{}{outer}}}"#,
                pbr.trim_start_matches(','),
                named(m.name.as_deref())
            ))
        }
        table("materials", &rows);
    }
    Ok(out)
}
