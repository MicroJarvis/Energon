//! Single-file and OBJ bundle export to a trusted, stable local Unix directory.
//! The caller supplies an authorized directory and one leaf name. Only the
//! single-file link uses the core commit lock. Directory exports require
//! a stable parent and serialized edits (as provided by the dispatcher).
mod bundle;
mod render;
#[cfg(test)]
mod tests;
mod verify;
pub mod version_bundle;

use crate::{GaussianPlyDocument, SceneStore};
use energon_core::Handle;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use verify::Manifest;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct At {
    pub object: Handle,
    pub rev: u64,
}

#[derive(Debug, Clone, Copy)]
pub enum Format<'a> {
    MeshPly,
    /// Private diagnostic geometry. Never an export profile.
    RenderMesh {
        shaded: bool,
    },
    MeshObj,
    MeshGlb,
    /// Publish a whole directory at a fresh leaf.
    ObjBundle(&'a crate::obj::ObjBundle),
    /// Original import supplies the source frame and affine sidecar.
    /// Live rows and all editable values come from the pinned scene.
    GaussianPly(&'a GaussianPlyDocument),
    GaussianSpz,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    Failed,
    Published,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readback {
    NotRequested,
    Passed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Pin,
    Encode,
    Create,
    Write,
    PartialWrite,
    Sync,
    StagedRead,
    Publish,
    Reopen,
    DirectorySync,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Cause {
    Storage(energon_core::StorageError),
    StaleRev,
    BadArgs,
    ResourceLimit,
    Unsupported(String),
    Io(ErrorKind),
    Mismatch(&'static str),
}

impl Cause {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Storage(e) => e.code(),
            Self::StaleRev => "stale_rev",
            Self::ResourceLimit => "resource_limit",
            Self::BadArgs => "bad_args",
            Self::Unsupported(_) => "unsupported",
            Self::Io(_) => "io_failed",
            Self::Mismatch(_) => "roundtrip_mismatch",
        }
    }
}

impl From<io::Error> for Cause {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

/// Output never edits the scene. The primary error and the two independent
/// housekeeping results survive even when more than one operation failed.
#[derive(Debug)]
#[must_use]
pub struct Receipt {
    pub at: At,
    pub file: FileState,
    pub staged_readback: Readback,
    pub readback: Readback,
    pub error: Option<(Phase, Cause)>,
    pub cleanup_error: Option<(PathBuf, ErrorKind)>,
    pub directory_sync_error: Option<ErrorKind>,
}

impl Receipt {
    pub fn code(&self) -> Option<&'static str> {
        if let Some((phase, cause)) = &self.error {
            if *phase == Phase::Publish && matches!(cause, Cause::Io(ErrorKind::AlreadyExists)) {
                return Some("already_exists");
            }
            Some(cause.code())
        } else {
            (self.cleanup_error.is_some() || self.directory_sync_error.is_some())
                .then_some("io_failed")
        }
    }
}

struct Stage {
    path: PathBuf,
    owns_file: bool,
    owns_bundle: bool,
    owns_dir: bool,
}

impl Stage {
    fn create(dir: &Path, target: &Path) -> io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        for _ in 0..32 {
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let subdir = dir.join(format!(".energon-{}-{id}", std::process::id()));
            if subdir.as_os_str().eq_ignore_ascii_case(target.as_os_str()) {
                continue;
            }
            match fs::DirBuilder::new().mode(0o700).create(&subdir) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
                Ok(()) => {
                    return Ok(Self {
                        path: subdir.join("payload"),
                        owns_file: false,
                        owns_bundle: false,
                        owns_dir: true,
                    });
                }
            }
        }
        Err(ErrorKind::AlreadyExists.into())
    }

    fn open(&mut self) -> io::Result<File> {
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&self.path)?;
        self.owns_file = true;
        Ok(file)
    }

    fn cleanup(&mut self) -> io::Result<()> {
        self.owns_dir = false;
        if self.owns_bundle {
            return fs::remove_dir_all(self.path.parent().unwrap());
        }
        if self.owns_file {
            fs::remove_file(&self.path)?;
            self.owns_file = false;
        }
        fs::remove_dir(self.path.parent().unwrap())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if self.owns_dir {
            let _ = self.cleanup();
        }
    }
}

/// Publish without replacing an existing entry, including dangling symlinks.
/// The authorized directory and its ancestors must stay under trusted control.
/// A published file is never rolled back on a later failure. Bundle callers
/// must also serialize commits and external mutations of the target name
/// during publication. Safe std has no exclusive directory rename.
pub fn publish(
    store: &SceneStore,
    at: At,
    format: Format<'_>,
    directory: &Path,
    name: &Path,
) -> Receipt {
    run_with_options(
        store,
        at,
        format,
        directory,
        name,
        false,
        |_, _| Ok(()),
        |_, _| {},
    )
}

/// Publish a single-file asset, optionally atomically replacing an existing
/// regular file at the destination when `overwrite` is true.
pub fn publish_with_overwrite(
    store: &SceneStore,
    at: At,
    format: Format<'_>,
    directory: &Path,
    name: &Path,
    overwrite: bool,
) -> Receipt {
    run_with_options(
        store,
        at,
        format,
        directory,
        name,
        overwrite,
        |_, _| Ok(()),
        |_, _| {},
    )
}

// Private fault injection and byte observation for the frozen PV8 vectors.
// Both callbacks run outside the transaction lock.
#[cfg(test)]
fn run(
    store: &SceneStore,
    at: At,
    format: Format<'_>,
    directory: &Path,
    name: &Path,
    before: impl FnMut(Phase, &Path) -> io::Result<()>,
    observed: impl FnMut(Phase, &[u8]),
) -> Receipt {
    run_with_options(store, at, format, directory, name, false, before, observed)
}

#[allow(clippy::too_many_arguments)]
fn run_with_options(
    store: &SceneStore,
    at: At,
    format: Format<'_>,
    directory: &Path,
    name: &Path,
    overwrite: bool,
    mut before: impl FnMut(Phase, &Path) -> io::Result<()>,
    mut observed: impl FnMut(Phase, &[u8]),
) -> Receipt {
    let mut receipt = Receipt {
        at,
        file: FileState::Failed,
        staged_readback: Readback::NotRequested,
        readback: Readback::NotRequested,
        error: None,
        cleanup_error: None,
        directory_sync_error: None,
    };
    let mut phase = Phase::Pin;
    let mut stage = None;
    let mut parent = None;
    let result = (|| {
        let root = store.snapshot();
        let state = root.state();
        if state.metadata(at.object).map(|m| m.rev) != Some(at.rev) {
            return Err(Cause::StaleRev);
        }
        if name.file_name() != Some(name.as_os_str()) {
            return Err(Cause::BadArgs);
        }
        phase = Phase::Encode;
        let manifest = Manifest::encode(&root, at.object, format)?;

        phase = Phase::Create;
        // A trailing slash or "/." would make lstat follow a directory
        // symlink. Strip those spellings without resolving any links.
        let leaf = directory.components().collect::<PathBuf>();
        if !leaf.symlink_metadata()?.is_dir() {
            return Err(Cause::BadArgs);
        }
        let dir = leaf.canonicalize()?;
        let target = dir.join(name);
        let handle = File::open(&dir)?;
        let metadata = handle.metadata()?;
        if !metadata.is_dir() || metadata.mode() & 0o022 != 0 {
            return Err(Cause::BadArgs);
        }
        parent = Some(handle);
        let temp = stage.insert(Stage::create(&dir, &target)?);
        if let Some(bundle) = manifest.bundle() {
            if overwrite {
                return Err(Cause::Unsupported(
                    "overwrite is not supported for directory bundles".into(),
                ));
            }
            return bundle.publish(store, temp, &target, &mut phase, &mut receipt, &mut before);
        }
        let mut file = temp.open()?;
        phase = Phase::Write;
        if let Err(e) = before(phase, &temp.path).and_then(|_| file.write_all(&manifest.bytes)) {
            if file.metadata().is_ok_and(|m| m.len() > 0) {
                phase = Phase::PartialWrite;
            }
            return Err(e.into());
        }
        phase = Phase::Sync;
        before(phase, &temp.path)?;
        file.sync_all()?;
        let identity = file.metadata()?;
        drop(file);

        phase = Phase::StagedRead;
        receipt.staged_readback = Readback::Failed;
        before(phase, &temp.path)?;
        verify_file(&temp.path, &identity, &manifest, |bytes| {
            observed(phase, bytes)
        })?;
        receipt.staged_readback = Readback::Passed;

        phase = Phase::Publish;
        before(phase, &target)?;
        let published = if overwrite {
            let ok = store.replace_if_current(at.object, at.rev, &temp.path, &target)?;
            if ok {
                temp.owns_file = false;
            }
            ok
        } else {
            store.link_if_current(at.object, at.rev, &temp.path, &target)?
        };
        if !published {
            return Err(Cause::StaleRev);
        }
        receipt.file = FileState::Published;
        phase = Phase::Reopen;
        receipt.readback = Readback::Failed;
        before(phase, &target)?;
        verify_file(&target, &identity, &manifest, |bytes| {
            observed(phase, bytes)
        })?;
        receipt.readback = Readback::Passed;
        Ok(())
    })();
    receipt.error = result.err().map(|error| (phase, error));
    if let Some(mut temp) = stage
        && temp.owns_dir
        && let Err(error) = temp.cleanup()
    {
        receipt.cleanup_error = Some((temp.path.parent().unwrap().to_owned(), error.kind()));
    }
    if receipt.file == FileState::Published {
        receipt.directory_sync_error = before(Phase::DirectorySync, directory)
            .and_then(|_| parent.unwrap().sync_all())
            .err()
            .map(|e| e.kind());
    }
    receipt
}

fn verify_file(
    path: &Path,
    identity: &fs::Metadata,
    manifest: &Manifest<'_>,
    observed: impl FnOnce(&[u8]),
) -> Result<(), Cause> {
    let same_file = |meta: &fs::Metadata| {
        meta.is_file() && meta.dev() == identity.dev() && meta.ino() == identity.ino()
    };
    if !same_file(&path.symlink_metadata()?) {
        return Err(Cause::Mismatch("directory entry"));
    }
    let file = File::open(path)?;
    if !same_file(&file.metadata()?) {
        return Err(Cause::Mismatch("file identity"));
    }
    let mut bytes = Vec::with_capacity(manifest.bytes.len() + 1);
    file.take(manifest.bytes.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    observed(&bytes);
    manifest.verify(&bytes)?;
    if !same_file(&path.symlink_metadata()?) {
        return Err(Cause::Mismatch("directory entry"));
    }
    Ok(())
}

impl From<energon_core::StorageError> for Cause {
    fn from(error: energon_core::StorageError) -> Self {
        Self::Storage(error)
    }
}
