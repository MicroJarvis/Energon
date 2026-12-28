//! A private 0700 sibling becomes the whole public directory in one rename.
//! Nothing inside an existing destination is ever opened for writing.
use super::{Cause, FileState, Phase, Readback, Receipt, SceneStore, Stage, verify::check_mesh};
use crate::{
    Mesh,
    obj::{
        ObjBundle,
        bundle::{MTL, OBJ},
        read_obj_bundle,
    },
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

pub(super) struct Prepared<'a> {
    pub mesh: &'a Mesh,
    pub source: &'a ObjBundle,
    pub obj: &'a [u8],
}

impl Prepared<'_> {
    fn files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        [(OBJ, self.obj), (MTL, self.source.material_bytes())]
            .into_iter()
            .chain(self.source.textures())
    }

    fn verify(&self, dir: &Path) -> Result<(), Cause> {
        let mismatch = Cause::Mismatch;
        let textures = dir.join("textures");
        if !dir.symlink_metadata()?.is_dir()
            || !textures.symlink_metadata()?.is_dir()
            || fs::read_dir(dir)?.count() != 3
            || fs::read_dir(&textures)?.count() != self.source.textures().len()
        {
            return Err(mismatch("bundle layout"));
        }
        for (name, expected) in self.files() {
            let path = dir.join(name);
            let meta = path.symlink_metadata()?;
            if !meta.is_file() || meta.len() != expected.len() as u64 || fs::read(path)? != expected
            {
                return Err(mismatch("bundle bytes"));
            }
        }
        // Open the staged OBJ as a new client. Its references, never source
        // handles, must locate the library and each texture independently.
        let (live, loaded) = read_obj_bundle(&dir.join(OBJ), self.mesh.source_transform())
            .map_err(|_| mismatch("bundle decode"))?;
        check_mesh(self.mesh, &live)?;
        if loaded.material_bytes() != self.source.material_bytes()
            || !loaded.textures().eq(self.source.textures())
        {
            return Err(mismatch("MTL or texture binding"));
        }
        let Some(expected) = self.mesh.materials() else {
            return Err(mismatch("missing expected materials"));
        };
        let Some(actual) = live.materials() else {
            return Err(mismatch("missing decoded materials"));
        };
        if actual.materials.len() != expected.materials.len() {
            return Err(mismatch("material count"));
        }
        for (a, b) in expected.materials.iter().zip(&actual.materials) {
            let target = a.base_color.map(|r| {
                let path = &expected.textures[r.texture as usize];
                (
                    r.uv_set,
                    format!("textures/{}", path.rsplit('/').next().unwrap_or_default()),
                )
            });
            let found = b
                .base_color
                .map(|r| (r.uv_set, actual.textures[r.texture as usize].clone()));
            if a.name != b.name || target != found {
                return Err(mismatch("material properties"));
            }
        }
        for (old, new) in self.mesh.faces().iter()?.zip(live.faces().iter()?) {
            if self.mesh.face_material(old)? != live.face_material(new)? {
                return Err(mismatch("material partition"));
            }
        }
        Ok(())
    }

    pub(super) fn publish(
        &self,
        store: &SceneStore,
        stage: &mut Stage,
        target: &Path,
        phase: &mut Phase,
        receipt: &mut Receipt,
        before: &mut impl FnMut(Phase, &Path) -> io::Result<()>,
    ) -> Result<(), Cause> {
        stage.owns_bundle = true;
        let Some(dir) = stage.path.parent() else {
            return Err(Cause::Mismatch("invalid stage path"));
        };
        let textures = dir.join("textures");
        fs::DirBuilder::new().mode(0o700).create(&textures)?;
        for (name, bytes) in self.files() {
            let path = dir.join(name);
            *phase = Phase::Create;
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)?;
            *phase = Phase::Write;
            if let Err(e) = before(*phase, &path).and_then(|_| file.write_all(bytes)) {
                if file.metadata().is_ok_and(|m| m.len() > 0) {
                    *phase = Phase::PartialWrite;
                }
                return Err(e.into());
            }
            *phase = Phase::Sync;
            before(*phase, &path)?;
            file.sync_all()?;
        }
        File::open(textures)?.sync_all()?;
        File::open(dir)?.sync_all()?;
        *phase = Phase::StagedRead;
        receipt.staged_readback = Readback::Failed;
        before(*phase, dir)?;
        self.verify(dir)?;
        receipt.staged_readback = Readback::Passed;

        *phase = Phase::Publish;
        before(*phase, target)?;
        // rename would replace an empty directory. Also reject broken links.
        match target.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
            Ok(_) => return Err(Cause::Io(ErrorKind::AlreadyExists)),
        }
        let at = receipt.at;
        if store.snapshot().state().metadata(at.object).map(|m| m.rev) != Some(at.rev) {
            return Err(Cause::StaleRev);
        }
        fs::rename(dir, target)?;
        stage.owns_dir = false;
        receipt.file = FileState::Published;
        *phase = Phase::Reopen;
        receipt.readback = Readback::Failed;
        before(*phase, target)?;
        self.verify(target)?;
        receipt.readback = Readback::Passed;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
