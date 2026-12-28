use super::{
    Error, MAX_LINE, MaterialLibrary, Mesh, Path, Result, Textures, invalid, material_name, record,
    reference, resource,
};
use crate::{Material, TextureRef, obj::decimal};
use energon_core::Column;
use std::{
    collections::{HashMap, HashSet},
    io::Write,
};

#[derive(Default)]
pub(super) struct Table {
    names: HashMap<String, u32>,
    materials: Vec<Material>,
    textures: Textures,
    // Only validated numeric tokens, identifiers and rewritten references.
    bytes: Vec<u8>,
}

fn numeric(tag: &str, args: &str, line: usize) -> Result<()> {
    let arity = match tag {
        "Ka" | "Kd" | "Ks" | "Ke" | "Tf" => 3,
        "Ns" | "Ni" | "d" | "Tr" | "Pr" | "Pm" | "Ps" | "Pc" | "Pcr" | "aniso" | "anisor" => 1,
        "illum" if args.parse::<u32>().is_ok() => return Ok(()),
        _ => return Err(invalid(line, "unknown or invalid MTL property")),
    };
    if args.split_whitespace().count() != arity {
        return Err(invalid(line, "MTL property arity"));
    }
    for token in args.split_whitespace() {
        decimal::parse(token, "MTL number", line)
            .map_err(|problem| Error::Input { line, problem })?;
    }
    Ok(())
}

// Parse options before separating the filename. Never pass through an
// unchecked argument tail (it might itself contain a second path).
fn map_args(args: &str, line: usize) -> Result<(&str, &str)> {
    let (options, file) = args.rsplit_once(char::is_whitespace).unwrap_or(("", args));
    let mut tokens = options.split_whitespace().peekable();
    let error = || invalid(line, "invalid MTL map options");
    while let Some(flag) = tokens.next() {
        let count = match flag {
            "-clamp" | "-blendu" | "-blendv" if matches!(tokens.next(), Some("on" | "off")) => 0,
            "-bm" | "-boost" => 1,
            "-mm" => 2,
            "-s" | "-o" | "-t" => 3,
            _ => return Err(error()),
        };
        for i in 0..count {
            if count == 3 && i > 0 && tokens.peek().is_none_or(|s| s.parse::<f64>().is_err()) {
                break;
            }
            decimal::parse(tokens.next().ok_or_else(error)?, "MTL map number", line)
                .map_err(|problem| Error::Input { line, problem })?;
        }
    }
    Ok((options.trim_end(), reference(file, line)?))
}

impl Table {
    pub(super) fn lookup(&self, name: &str, line: usize) -> Result<u32> {
        self.names
            .get(name)
            .copied()
            .ok_or_else(|| invalid(line, "undefined material"))
    }

    pub(super) fn load(&mut self, root: &Path, path: &str) -> Result<()> {
        let bytes = resource(root, path)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| invalid(1, "MTL UTF-8"))?;
        let prefix = path
            .rsplit_once('/')
            .map_or("", |(dir, _)| &path[..=dir.len()]);
        let mut tags = HashSet::new();
        let mut current = None;
        for (i, raw) in text.split_inclusive('\n').enumerate() {
            let line = i + 1;
            let (tag, args) = record(raw, line)?;
            if tag.is_empty() {
                continue;
            }
            if tag == "newmtl" {
                let name = material_name(args, line)?;
                let id = u32::try_from(self.materials.len())
                    .map_err(|_| invalid(line, "too many materials"))?;
                if self.names.insert(name.into(), id).is_some() {
                    return Err(invalid(line, "duplicate material"));
                }
                current = Some(self.materials.len());
                self.materials.push(Material {
                    name: Some(name.into()),
                    base_color: None,
                });
                tags.clear();
                writeln!(self.bytes, "newmtl {name}")?;
                continue;
            }
            let index = current.ok_or_else(|| invalid(line, "missing newmtl"))?;
            if !tags.insert(tag) {
                return Err(invalid(line, "duplicate MTL property"));
            }
            let start = self.bytes.len();
            match tag {
                "map_Ka" | "map_Kd" | "map_Ks" | "map_Ke" | "map_Ns" | "map_d" | "map_Pr"
                | "map_Pm" | "map_Ps" | "map_Bump" | "map_bump" | "bump" | "disp" | "decal"
                | "norm" | "map_Ni" | "map_Tr" | "map_disp" | "map_norm" => {
                    let (options, file) = map_args(args, line)?;
                    let texture = self.textures.add(format!("{prefix}{file}"), line)?;
                    if tag == "map_Kd" {
                        self.materials[index].base_color = Some(TextureRef { texture, uv_set: 0 });
                    }
                    let leaf = file.rsplit('/').next().unwrap();
                    write!(self.bytes, "{tag} ")?;
                    if !options.is_empty() {
                        write!(self.bytes, "{options} ")?;
                    }
                    writeln!(self.bytes, "textures/{leaf}")?;
                }
                _ => {
                    numeric(tag, args, line)?;
                    writeln!(self.bytes, "{tag} {args}")?;
                }
            }
            if self.bytes.len() - start > MAX_LINE {
                return Err(invalid(line, "MTL output line too long"));
            }
        }
        if current.is_none() {
            return Err(invalid(1, "empty MTL"));
        }
        Ok(())
    }

    pub(super) fn bind(self, mesh: &mut Mesh, ids: Column<u32>) -> Result<(Textures, Vec<u8>)> {
        if !self.textures.paths.is_empty() && mesh.columns().uv_sets.len() != 1 {
            return Err(Error::Unsupported("texture requires UVs"));
        }
        let library = MaterialLibrary {
            textures: self.textures.targets(),
            materials: self.materials,
        };
        mesh.bind_materials(library, ids)
            .map_err(|_| Error::Unsupported("invalid material binding"))?;
        Ok((self.textures, self.bytes))
    }
}

pub(super) fn from_materials(mesh: &Mesh) -> Result<(Textures, Vec<u8>)> {
    let lib = mesh
        .materials()
        .ok_or(Error::Unsupported("missing material library"))?;
    let mut names = HashSet::new();
    let mut sources = Textures::default();
    let mut bytes = Vec::new();
    for (i, m) in lib.materials.iter().enumerate() {
        let name = material_name(m.name.as_deref().unwrap_or_default(), i + 1)?;
        if !names.insert(name) {
            return Err(invalid(i + 1, "duplicate material"));
        }
        writeln!(bytes, "newmtl {name}")?;
        if let Some(r) = m.base_color {
            if r.uv_set != 0 {
                return Err(Error::Unsupported("OBJ requires UV set zero"));
            }
            let file = reference(&lib.textures[r.texture as usize], i + 1)?;
            sources.add(file.into(), i + 1)?;
            let leaf = file.rsplit('/').next().unwrap();
            writeln!(bytes, "map_Kd textures/{leaf}")?;
        }
    }
    if lib.textures.len() != sources.paths.len() {
        return Err(Error::Unsupported("unused or duplicate texture ID"));
    }
    Ok((sources, bytes))
}
