//! OBJ material bundles have one canonical output layout. Resolve input
//! references relative to their declaring file, never the process CWD.
//! As in output::publish, the caller controls a stable local directory tree.
mod mtl;

use super::{
    MAX_LINE, MeshObjError as Error, ObjProblem, Result, read_mesh_obj_bytes, write_mesh_obj_bytes,
};
use crate::{MaterialLibrary, Mesh, SourceTransform};
use energon_core::Column;
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) const OBJ: &str = "model.obj";
pub(crate) const MTL: &str = "materials.mtl";

fn invalid(line: usize, detail: &'static str) -> Error {
    Error::Input {
        line,
        problem: ObjProblem::InvalidRecord(detail),
    }
}

fn record(raw: &str, line: usize) -> Result<(&str, &str)> {
    let text = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw);
    if raw.len() > MAX_LINE || text.chars().any(|c| c.is_control() && c != '\t') {
        return Err(invalid(line, "oversized record or control character"));
    }
    let text = text.split('#').next().unwrap_or_default().trim();
    let (tag, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    Ok((tag, args.trim()))
}

fn material_name(name: &str, line: usize) -> Result<&str> {
    if name.is_empty()
        || name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "/\\:#".contains(c))
        || name.len() + "newmtl \n".len() > MAX_LINE
    {
        return Err(invalid(line, "unsafe material name"));
    }
    Ok(name)
}

// A conservative portable subset also avoids aliases on case-insensitive
// filesystems. Check the raw spelling before Path can discard empty or dot
// components. No option, drive, URI, comment or continuation syntax.
fn reference(path: &str, line: usize) -> Result<&str> {
    for part in path.split('/') {
        if part.is_empty()
            || part.starts_with('-')
            || part.ends_with('.')
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(invalid(line, "unsafe relative resource path"));
        }
    }
    Ok(path)
}

fn resource(root: &Path, path: &str) -> Result<Vec<u8>> {
    if root.canonicalize()? != root {
        return Err(Error::Unsupported("resource root changed"));
    }
    let mut file = root.to_owned();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        file.push(part);
        let meta = file.symlink_metadata()?;
        let valid = if parts.peek().is_some() {
            meta.is_dir()
        } else {
            meta.is_file()
        };
        if !valid {
            return Err(Error::Unsupported("resource symlink or wrong file type"));
        }
    }
    Ok(fs::read(file)?)
}

#[derive(Default)]
struct Textures {
    paths: Vec<String>,
    by_leaf: HashMap<String, usize>,
}

impl Textures {
    fn add(&mut self, path: String, line: usize) -> Result<u32> {
        let leaf = path.rsplit('/').next().unwrap().to_ascii_lowercase();
        let index = self.paths.len();
        let id = *self.by_leaf.entry(leaf).or_insert(index);
        if id == index {
            self.paths.push(path);
        } else if self.paths[id] != path {
            return Err(invalid(line, "texture filename collision"));
        }
        u32::try_from(id).map_err(|_| invalid(line, "too many textures"))
    }

    fn targets(&self) -> Vec<String> {
        self.paths
            .iter()
            .map(|p| format!("textures/{}", p.rsplit('/').next().unwrap()))
            .collect()
    }
}

/// Immutable sidecar for a mesh and its edited snapshots. Keep source paths
/// private. The library contains only relative references. Source bytes are
/// pinned outside the scene, then checked again before creating the stage.
pub struct ObjBundle {
    library: Arc<MaterialLibrary>,
    root: PathBuf,
    paths: Vec<String>,
    mtl: Vec<u8>,
    textures: Vec<(String, Vec<u8>)>,
}

impl std::fmt::Debug for ObjBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjBundle")
            .field("materials", &self.library.materials.len())
            .field("textures", &self.textures.len())
            .finish_non_exhaustive()
    }
}

impl ObjBundle {
    fn pin(mesh: &Mesh, root: PathBuf, sources: Textures, mtl: Vec<u8>) -> Result<Self> {
        let library = mesh
            .material_table()
            .ok_or(Error::Unsupported("missing material library"))?
            .clone();
        let textures = sources
            .targets()
            .into_iter()
            .zip(&sources.paths)
            .map(|(target, path)| Ok((target, resource(&root, path)?)))
            .collect::<Result<_>>()?;
        Ok(Self {
            library,
            root,
            paths: sources.paths,
            mtl,
            textures,
        })
    }

    /// Build a sidecar for an I1 library bound by the caller. Texture IDs
    /// must be relative to root. All materials must be named and every
    /// texture must be used. Only the first UV set is representable.
    pub fn from_materials(mesh: &Mesh, root: &Path) -> Result<Self> {
        let (sources, mtl) = mtl::from_materials(mesh)?;
        Self::pin(mesh, root.canonicalize()?, sources, mtl)
    }

    pub fn material_bytes(&self) -> &[u8] {
        &self.mtl
    }

    pub fn textures(&self) -> impl ExactSizeIterator<Item = (&str, &[u8])> {
        self.textures
            .iter()
            .map(|(p, bytes)| (p.as_str(), bytes.as_slice()))
    }

    pub(crate) fn encode(&self, mesh: &Mesh) -> Result<Vec<u8>> {
        if !mesh
            .material_table()
            .is_some_and(|lib| Arc::ptr_eq(lib, &self.library))
        {
            return Err(Error::Unsupported("material library changed"));
        }
        for (path, (_, pinned)) in self.paths.iter().zip(&self.textures) {
            if resource(&self.root, path)? != *pinned {
                return Err(Error::Unsupported("source texture changed"));
            }
        }
        let geometry = write_mesh_obj_bytes(&mesh.obj_geometry())?;
        let mut bytes = format!("mtllib {MTL}\n").into_bytes();
        let mut faces = mesh.faces().iter()?;
        let mut current = None;
        for line in geometry.split_inclusive(|b| *b == b'\n') {
            if (line.starts_with(b"o ") || line.starts_with(b"g "))
                && line.iter().any(|b| matches!(b, b'/' | b'\\' | b':'))
            {
                return Err(Error::Unsupported("path in OBJ name"));
            }
            if line.starts_with(b"f ") {
                let Some(face) = faces.next() else {
                    return Err(Error::Unsupported("OBJ face count mismatch"));
                };
                let id = mesh
                    .face_material(face)?
                    .ok_or(Error::Unsupported("unassigned face"))?;
                if current != Some(id) {
                    let Some(name) = self.library.materials[id as usize].name.as_deref() else {
                        return Err(Error::Unsupported("material is missing a name"));
                    };
                    writeln!(bytes, "usemtl {name}")?;
                    current = Some(id);
                }
            }
            bytes.extend_from_slice(line);
        }
        Ok(bytes)
    }
}

/// Open an explicit OBJ entry point. Each triangle requires a declared
/// material. Leave blank records in place so the M0 parser retains physical
/// line numbers, signed indices, precision checks, names and seam tables.
pub fn read_obj_bundle(path: &Path, tx: &SourceTransform) -> Result<(Mesh, ObjBundle)> {
    read_obj_bundle_with_files(path, tx, |_, _| Ok(()))
}

/// Capture the exact validated inputs, without walking unrelated siblings
/// or reopening a resource after the importer used it.
pub fn read_obj_bundle_with_files(
    path: &Path,
    tx: &SourceTransform,
    mut save: impl FnMut(&Path, &[u8]) -> std::io::Result<()>,
) -> Result<(Mesh, ObjBundle)> {
    if !path.symlink_metadata()?.is_file() {
        return Err(Error::Unsupported("OBJ must be a regular file"));
    }
    let canonical = path.canonicalize()?;
    let Some(parent) = canonical.parent() else {
        return Err(Error::Unsupported("OBJ has no parent directory"));
    };
    let root = parent.to_owned();
    let obj = fs::read(path)?;
    save(
        Path::new(
            path.file_name()
                .ok_or(Error::Unsupported("missing entry point"))?,
        ),
        &obj,
    )?;
    let obj = std::str::from_utf8(&obj).map_err(|_| invalid(1, "OBJ UTF-8"))?;
    let mut geometry = Vec::with_capacity(obj.len());
    let mut table = mtl::Table::default();
    let mut ids = Column::default();
    let mut current = None;
    for (i, raw) in obj.split_inclusive('\n').enumerate() {
        let line = i + 1;
        let (tag, args) = record(raw, line)?;
        match tag {
            "mtllib" => {
                let path = reference(args, line)?;
                let bytes = resource(&root, path)?;
                table.load(&bytes, path)?;
                save(Path::new(path), &bytes)?;
                geometry.push(b'\n');
            }
            "usemtl" => {
                current = Some(table.lookup(args, line)?);
                geometry.push(b'\n');
            }
            _ => {
                if tag == "f" {
                    ids.extend_from_slice(&[
                        current.ok_or_else(|| invalid(line, "unassigned face"))?
                    ])?;
                }
                if matches!(tag, "o" | "g") && args.contains(['/', '\\', ':']) {
                    return Err(invalid(line, "path in OBJ name"));
                }
                geometry.extend_from_slice(raw.as_bytes());
            }
        }
    }
    let mut mesh = read_mesh_obj_bytes(&geometry, tx)?;
    let (sources, mtl) = table.bind(&mut mesh, ids)?;
    let bundle = ObjBundle::pin(&mesh, root, sources, mtl)?;
    for (path, (_, bytes)) in bundle.paths.iter().zip(&bundle.textures) {
        save(Path::new(path), bytes)?;
    }
    Ok((mesh, bundle))
}
