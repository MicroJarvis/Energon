//! Versioned Mesh + 3DGS + Proxy binding publication.
//!
//! A bundle is assembled in a private sibling on the destination volume.  The
//! package is independently reopened and checked before a small `current`
//! pointer is atomically replaced.  Existing versions are never opened for
//! writing, so a failed upgrade leaves the previous pointer and package intact.

use super::{At, Cause, Format, Manifest};
use crate::{
    GaussianPlyDocument, Gaussians, Mesh, Object, SceneStore,
    proxy::{ProxyBinding, Report, Status as ProxyStatus},
    read_gaussian_ply_bytes, read_mesh_ply_bytes,
};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const CURRENT: &str = "current";
const VERSIONS: &str = "versions";
const MESH: &str = "mesh.ply";
const GAUSSIANS: &str = "gaussians.ply";
const BINDING: &str = "proxy-binding.v1.json";
const MANIFEST: &str = "manifest.json";
const SCHEMA: &str = "energon.dual-asset.v1";
const BINDING_SCHEMA: &str = "energon.proxy-binding.v1";

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundlePhase {
    Pin,
    EncodeMesh,
    EncodeGaussians,
    EncodeBinding,
    EncodeManifest,
    Create,
    WriteMesh,
    WriteGaussians,
    WriteBinding,
    WriteManifest,
    Sync,
    IndependentReadback,
    Switch,
    DirectorySync,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleState {
    Absent,
    Published,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleReadback {
    NotRequested,
    Passed,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BundleError {
    Storage(energon_core::StorageError),
    StaleRevision,
    BadArgs,
    Unsupported(&'static str),
    Io(ErrorKind),
    Mismatch(&'static str),
    GateNotPassed,
}

impl BundleError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Storage(error) => error.code(),
            Self::StaleRevision => "stale_rev",
            Self::BadArgs => "bad_args",
            Self::Unsupported(_) => "unsupported",
            Self::Io(_) => "io_failed",
            Self::Mismatch(_) => "roundtrip_mismatch",
            Self::GateNotPassed => "commit_gate_failed",
        }
    }
}

impl From<io::Error> for BundleError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}
impl From<energon_core::StorageError> for BundleError {
    fn from(error: energon_core::StorageError) -> Self {
        Self::Storage(error)
    }
}

/// The P5 proof is borrowed from the successful `proxy::follow_checked` result.
/// Publication never accepts caller-supplied booleans in place of the report.
#[derive(Debug, Clone, Copy)]
pub struct VersionBundleSpec<'a> {
    pub mesh: At,
    pub gaussians: At,
    pub document: &'a GaussianPlyDocument,
    pub binding: &'a ProxyBinding,
    pub report: &'a Report,
    pub package_version: u32,
    pub package_revision: u64,
}

#[derive(Debug)]
pub struct VersionBundleReceipt {
    pub mesh: At,
    pub gaussians: At,
    pub state: BundleState,
    pub staged_readback: BundleReadback,
    pub readback: BundleReadback,
    pub error: Option<(BundlePhase, BundleError)>,
    pub staging_clean: bool,
    pub current: Option<PathBuf>,
    pub bytes_equal: bool,
}

impl VersionBundleReceipt {
    pub fn code(&self) -> Option<&'static str> {
        self.error.as_ref().map(|(_, error)| error.code())
    }
}

#[derive(Debug)]
struct Artifact {
    path: &'static str,
    bytes: Vec<u8>,
}

struct Encoded<'a> {
    mesh: Artifact,
    gaussians: Artifact,
    binding: Artifact,
    manifest: Artifact,
    mesh_value: &'a Mesh,
    gaussians_value: &'a Gaussians,
    document: &'a GaussianPlyDocument,
    binding_value: &'a ProxyBinding,
    mesh_expected: Manifest<'a>,
    gs_expected: Manifest<'a>,
    mesh_id: String,
    gs_id: String,
}

#[derive(Debug)]
struct Stage {
    root: PathBuf,
    package: PathBuf,
    owns_root: bool,
}

#[derive(Debug)]
struct CurrentSnapshot {
    pointer: Vec<u8>,
    files: Vec<Vec<u8>>,
}

impl Stage {
    fn create(dir: &Path, package_name: &str) -> io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        for _ in 0..32 {
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let root = dir.join(format!(
                ".energon-u2-{package_name}-{}-{id}",
                std::process::id()
            ));
            match fs::DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => {
                    let package = root.join("package");
                    fs::DirBuilder::new().mode(0o700).create(&package)?;
                    return Ok(Self {
                        root,
                        package,
                        owns_root: true,
                    });
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "staging collision",
        ))
    }

    fn cleanup(&mut self) -> io::Result<()> {
        if self.owns_root {
            self.owns_root = false;
            fs::remove_dir_all(&self.root)
        } else {
            Ok(())
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if self.owns_root {
            let _ = self.cleanup();
        }
    }
}

/// Publish a versioned dual-asset package under `directory`.
///
/// The public entry point is intentionally separate from the existing
/// single-asset `output::publish`. It does not mutate the scene and retries can
/// use the same immutable object revisions and binding without recomputation.
pub fn publish_version_bundle(
    store: &SceneStore,
    spec: VersionBundleSpec<'_>,
    directory: &Path,
) -> VersionBundleReceipt {
    run(store, spec, directory, |_, _| Ok(()))
}

#[cfg(test)]
pub(super) fn run_for_test(
    store: &SceneStore,
    spec: VersionBundleSpec<'_>,
    directory: &Path,
    before: impl FnMut(BundlePhase, &Path) -> io::Result<()>,
) -> VersionBundleReceipt {
    run(store, spec, directory, before)
}

fn run(
    store: &SceneStore,
    spec: VersionBundleSpec<'_>,
    directory: &Path,
    mut before: impl FnMut(BundlePhase, &Path) -> io::Result<()>,
) -> VersionBundleReceipt {
    let mut receipt = VersionBundleReceipt {
        mesh: spec.mesh,
        gaussians: spec.gaussians,
        state: BundleState::Absent,
        staged_readback: BundleReadback::NotRequested,
        readback: BundleReadback::NotRequested,
        error: None,
        staging_clean: true,
        current: None,
        bytes_equal: false,
    };
    let mut phase = BundlePhase::Pin;
    let mut stage = None;
    let mut publication_dir = None;
    let mut old_current = None;
    let mut old_snapshot = None;
    let mut target_package_for_recovery = None;
    let mut target_preexisting = false;
    let mut target_installed = false;
    let mut target_verified = false;
    let mut current_switched = false;
    let mut versions_created = false;
    let result = (|| {
        let root = store.snapshot();
        let state = root.state();
        if state.metadata(spec.mesh.object).map(|m| m.rev) != Some(spec.mesh.rev)
            || state.metadata(spec.gaussians.object).map(|m| m.rev) != Some(spec.gaussians.rev)
        {
            return Err(BundleError::StaleRevision);
        }
        let Object::Mesh(mesh) = state.objects().get(spec.mesh.object)? else {
            return Err(BundleError::BadArgs);
        };
        let Object::Gaussians(gaussians) = state.objects().get(spec.gaussians.object)? else {
            return Err(BundleError::BadArgs);
        };
        if spec
            .binding
            .check(&root, spec.binding.version(), spec.binding.rows())
            .is_err()
        {
            return Err(BundleError::GateNotPassed);
        }
        if spec.binding.registration().mesh != spec.mesh.object
            || spec.binding.registration().mesh_rev != spec.mesh.rev
            || spec.binding.registration().gs != spec.gaussians.object
            || spec.binding.registration().gs_rev != spec.gaussians.rev
            || spec.report.registration != Some(spec.binding.registration())
            || !report_passed(spec.report)
        {
            return Err(BundleError::GateNotPassed);
        }
        let mesh_id = state.objects().short_id(spec.mesh.object)?.to_owned();
        let gs_id = state.objects().short_id(spec.gaussians.object)?.to_owned();
        if spec.package_version == 0 || spec.package_revision == 0 {
            return Err(BundleError::BadArgs);
        }

        phase = BundlePhase::EncodeMesh;
        let mesh_manifest =
            Manifest::encode(&root, spec.mesh.object, Format::MeshPly).map_err(bundle_cause)?;
        phase = BundlePhase::EncodeGaussians;
        let gs_manifest = Manifest::encode(
            &root,
            spec.gaussians.object,
            Format::GaussianPly(spec.document),
        )
        .map_err(bundle_cause)?;
        phase = BundlePhase::EncodeBinding;
        let binding_bytes = encode_binding(spec.binding, &mesh_id, &gs_id)?;
        phase = BundlePhase::EncodeManifest;
        let manifest_bytes = encode_manifest(
            spec,
            &mesh_id,
            &gs_id,
            &mesh_manifest.bytes,
            &gs_manifest.bytes,
            &binding_bytes,
        );
        let encoded = Encoded {
            mesh: artifact(MESH, mesh_manifest.bytes.clone()),
            gaussians: artifact(GAUSSIANS, gs_manifest.bytes.clone()),
            binding: artifact(BINDING, binding_bytes),
            manifest: artifact(MANIFEST, manifest_bytes),
            mesh_value: mesh,
            gaussians_value: gaussians,
            document: spec.document,
            binding_value: spec.binding,
            mesh_expected: mesh_manifest,
            gs_expected: gs_manifest,
            mesh_id,
            gs_id,
        };

        phase = BundlePhase::Create;
        let dir = canonical_directory(directory)?;
        publication_dir = Some(dir.clone());
        old_current = read_current(&dir)?;
        receipt.current = old_current.as_ref().map(PathBuf::from);
        receipt.state = if old_current.is_some() {
            BundleState::Published
        } else {
            BundleState::Absent
        };
        if let Some(path) = old_current.as_ref() {
            old_snapshot = Some(snapshot_current(&dir, path)?);
            receipt.bytes_equal = true;
        } else {
            receipt.bytes_equal = true;
        }
        let versions = dir.join(VERSIONS);
        let versions_meta = match versions.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(BundleError::BadArgs);
            }
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                fs::create_dir(&versions)?;
                versions_created = true;
                versions.symlink_metadata()?
            }
            Err(error) => return Err(error.into()),
        };
        let parent_meta = dir.symlink_metadata()?;
        if parent_meta.dev() != versions_meta.dev() {
            return Err(BundleError::Unsupported("cross-volume versions directory"));
        }
        phase = BundlePhase::DirectorySync;
        sync_directory(&mut before, &versions)?;
        let package_name = format!("v{}-{}", spec.package_version, spec.package_revision);
        let target_package = versions.join(&package_name);
        target_package_for_recovery = Some(target_package.clone());
        cleanup_stale_staging(&dir, &package_name)?;
        if let Some(path) = old_current.as_ref() {
            let (old_version, old_revision) = read_manifest_revision(&dir.join(path))?;
            let requested = format!(
                "{VERSIONS}/v{}-{}",
                spec.package_version, spec.package_revision
            );
            if path == &requested && existing_package(&target_package)? {
                receipt.staged_readback = BundleReadback::Passed;
                verify_package_from_disk(
                    &target_package,
                    spec,
                    &encoded.mesh_id,
                    &encoded.gs_id,
                    mesh,
                    gaussians,
                )?;
                receipt.readback = BundleReadback::Passed;
                receipt.state = BundleState::Published;
                receipt.current = Some(PathBuf::from(path));
                return Ok(());
            }
            if spec.package_revision <= old_revision
                || (spec.package_version == old_version && spec.package_revision == old_revision)
            {
                return Err(BundleError::BadArgs);
            }
        }
        if existing_package(&target_package)? {
            target_preexisting = true;
            match verify_package_from_disk(
                &target_package,
                spec,
                &encoded.mesh_id,
                &encoded.gs_id,
                mesh,
                gaussians,
            ) {
                Ok(()) => {
                    phase = BundlePhase::DirectorySync;
                    sync_directory(&mut before, &target_package)?;
                    sync_directory(&mut before, &versions)?;
                    phase = BundlePhase::Switch;
                    switch_current(&dir, &target_package, &mut before)?;
                    current_switched = true;
                    receipt.state = BundleState::Published;
                    receipt.current = Some(relative_package(&dir, &target_package)?.into());
                    receipt.staged_readback = BundleReadback::Passed;
                    receipt.readback = BundleReadback::Passed;
                    phase = BundlePhase::DirectorySync;
                    sync_directory(&mut before, &dir)?;
                    return Ok(());
                }
                Err(_) => {
                    target_preexisting = false;
                    fs::remove_dir_all(&target_package)?;
                }
            }
        }
        stage = Some(Stage::create(&dir, &package_name)?);
        let staged = stage.as_ref().ok_or(BundleError::BadArgs)?;
        write_artifact(
            &mut before,
            BundlePhase::WriteMesh,
            &staged.package.join(encoded.mesh.path),
            &encoded.mesh.bytes,
        )?;
        write_artifact(
            &mut before,
            BundlePhase::WriteGaussians,
            &staged.package.join(encoded.gaussians.path),
            &encoded.gaussians.bytes,
        )?;
        write_artifact(
            &mut before,
            BundlePhase::WriteBinding,
            &staged.package.join(encoded.binding.path),
            &encoded.binding.bytes,
        )?;
        write_artifact(
            &mut before,
            BundlePhase::WriteManifest,
            &staged.package.join(encoded.manifest.path),
            &encoded.manifest.bytes,
        )?;
        phase = BundlePhase::Sync;
        before(BundlePhase::Sync, &staged.package)?;
        File::open(&staged.package)?.sync_all()?;
        File::open(&staged.root)?.sync_all()?;

        phase = BundlePhase::IndependentReadback;
        receipt.staged_readback = BundleReadback::Failed;
        before(BundlePhase::IndependentReadback, &staged.package)?;
        verify_package(&staged.package, &encoded)?;
        receipt.staged_readback = BundleReadback::Passed;

        phase = BundlePhase::DirectorySync;
        sync_directory(&mut before, &staged.package)?;
        sync_directory(&mut before, &staged.root)?;
        phase = BundlePhase::Switch;
        before(BundlePhase::Switch, &target_package)?;
        fs::rename(&staged.package, &target_package)?;
        target_installed = true;
        phase = BundlePhase::IndependentReadback;
        receipt.readback = BundleReadback::Failed;
        before(BundlePhase::IndependentReadback, &target_package)?;
        verify_package_from_disk(
            &target_package,
            spec,
            &encoded.mesh_id,
            &encoded.gs_id,
            mesh,
            gaussians,
        )?;
        target_verified = true;
        receipt.readback = BundleReadback::Passed;
        let root = stage.take().ok_or(BundleError::BadArgs)?;
        let mut root = root;
        root.owns_root = false;
        fs::remove_dir(&root.root)?;
        phase = BundlePhase::DirectorySync;
        sync_directory(&mut before, &target_package)?;
        sync_directory(&mut before, &versions)?;
        phase = BundlePhase::Switch;
        switch_current(&dir, &target_package, &mut before)?;
        current_switched = true;
        receipt.state = BundleState::Published;
        receipt.current = Some(relative_package(&dir, &target_package)?.into());
        phase = BundlePhase::DirectorySync;
        sync_directory(&mut before, &dir)?;
        Ok::<(), BundleError>(())
    })();
    receipt.error = result.err().map(|error| (phase, error));
    if receipt.error.is_some()
        && let (Some(dir), Some(target)) = (
            publication_dir.as_ref(),
            target_package_for_recovery.as_ref(),
        )
    {
        let target_relative = relative_package(dir, target).ok();
        if !current_switched
            && target_relative.as_deref() == read_current(dir).ok().flatten().as_deref()
        {
            current_switched = true;
        }
        if current_switched {
            let rollback = restore_current(dir, old_current.as_deref(), &mut before);
            if rollback.is_ok() {
                receipt.bytes_equal = old_snapshot
                    .as_ref()
                    .is_none_or(|snapshot| snapshot_matches(dir, snapshot));
                if receipt.bytes_equal
                    && target_installed
                    && !target_preexisting
                    && fs::remove_dir_all(target).is_err()
                {
                    receipt.staging_clean = false;
                }
            } else {
                receipt.bytes_equal = false;
            }
        } else if target_installed
            && !target_preexisting
            && !target_verified
            && fs::remove_dir_all(target).is_err()
        {
            receipt.staging_clean = false;
        }
    }
    let pointer_temp = format!(".energon-current-{}", std::process::id());
    let _ = fs::remove_file(directory.join(&pointer_temp));
    if let Some(dir) = publication_dir.as_ref() {
        let _ = fs::remove_file(dir.join(&pointer_temp));
    }
    if let Some(mut temp) = stage
        && temp.cleanup().is_err()
    {
        receipt.staging_clean = false;
    }
    if let Some(dir) = publication_dir.as_ref()
        && versions_created
        && old_current.is_none()
        && read_current(dir).ok().flatten().is_none()
        && fs::read_dir(dir.join(VERSIONS))
            .ok()
            .is_some_and(|mut entries| entries.next().is_none())
        && fs::remove_dir(dir.join(VERSIONS)).is_err()
    {
        receipt.staging_clean = false;
    }
    if let Some(dir) = publication_dir {
        match read_current(&dir) {
            Ok(Some(path)) => {
                receipt.state = BundleState::Published;
                receipt.current = Some(PathBuf::from(path));
            }
            Ok(None) => {
                receipt.state = BundleState::Absent;
                receipt.current = None;
            }
            Err(_) => {
                receipt.state = if receipt.current.is_some() {
                    BundleState::Published
                } else {
                    BundleState::Absent
                };
            }
        }
    }
    receipt
}

fn sync_directory(
    before: &mut impl FnMut(BundlePhase, &Path) -> io::Result<()>,
    path: &Path,
) -> Result<(), BundleError> {
    before(BundlePhase::DirectorySync, path)?;
    File::open(path)?.sync_all()?;
    Ok(())
}

fn snapshot_current(dir: &Path, current: &str) -> Result<CurrentSnapshot, BundleError> {
    let pointer = fs::read(dir.join(CURRENT))?;
    let package = dir.join(current);
    let files = [MESH, GAUSSIANS, BINDING, MANIFEST]
        .into_iter()
        .map(|name| fs::read(package.join(name)))
        .collect::<io::Result<Vec<_>>>()?;
    Ok(CurrentSnapshot { pointer, files })
}

fn snapshot_matches(dir: &Path, snapshot: &CurrentSnapshot) -> bool {
    let Ok(pointer) = fs::read(dir.join(CURRENT)) else {
        return false;
    };
    if pointer != snapshot.pointer {
        return false;
    }
    let Ok(current) = read_current(dir) else {
        return false;
    };
    let Some(current) = current else {
        return false;
    };
    let package = dir.join(current);
    [MESH, GAUSSIANS, BINDING, MANIFEST]
        .into_iter()
        .zip(snapshot.files.iter())
        .all(|(name, wanted)| fs::read(package.join(name)).ok().as_ref() == Some(wanted))
}

fn restore_current(
    dir: &Path,
    old_current: Option<&str>,
    before: &mut impl FnMut(BundlePhase, &Path) -> io::Result<()>,
) -> Result<(), BundleError> {
    match old_current {
        Some(path) => switch_current(dir, &dir.join(path), before),
        None => {
            let current = dir.join(CURRENT);
            match current.symlink_metadata() {
                Ok(meta) if !meta.is_file() => Err(BundleError::BadArgs),
                Ok(_) => {
                    before(BundlePhase::Switch, &current)?;
                    fs::remove_file(current)?;
                    File::open(dir)?.sync_all()?;
                    Ok(())
                }
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            }
        }
    }
}

fn report_passed(report: &Report) -> bool {
    report
        .coverage
        .iter()
        .all(|coverage| coverage.status == ProxyStatus::Checked)
}

fn bundle_cause(error: Cause) -> BundleError {
    match error {
        Cause::Storage(error) => BundleError::Storage(error),
        Cause::StaleRev => BundleError::StaleRevision,
        Cause::BadArgs => BundleError::BadArgs,
        Cause::Unsupported(_) => BundleError::Unsupported("asset encoding"),
        Cause::Io(kind) => BundleError::Io(kind),
        Cause::Mismatch(_) => BundleError::Mismatch("asset encoding"),
        Cause::ResourceLimit => BundleError::Unsupported("resource limit"),
    }
}

fn canonical_directory(directory: &Path) -> Result<PathBuf, BundleError> {
    let path = directory.components().collect::<PathBuf>();
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || meta.mode() & 0o022 != 0 {
        return Err(BundleError::BadArgs);
    }
    Ok(path.canonicalize()?)
}

fn cleanup_stale_staging(dir: &Path, package_name: &str) -> Result<(), BundleError> {
    let prefix = format!(".energon-u2-{package_name}-");
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| name.starts_with(&prefix)) {
            let metadata = entry.path().symlink_metadata()?;
            if metadata.is_dir() {
                fs::remove_dir_all(entry.path())?;
            }
        }
    }
    Ok(())
}

fn existing_package(path: &Path) -> Result<bool, BundleError> {
    match path.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => Err(BundleError::BadArgs),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn switch_current(
    dir: &Path,
    target_package: &Path,
    before: &mut impl FnMut(BundlePhase, &Path) -> io::Result<()>,
) -> Result<(), BundleError> {
    let pointer_temp = dir.join(format!(".energon-current-{}", std::process::id()));
    write_pointer(&pointer_temp, &relative_package(dir, target_package)?)?;
    before(BundlePhase::Switch, &pointer_temp)?;
    fs::rename(&pointer_temp, dir.join(CURRENT))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn artifact(path: &'static str, bytes: Vec<u8>) -> Artifact {
    Artifact { path, bytes }
}

fn write_artifact(
    before: &mut impl FnMut(BundlePhase, &Path) -> io::Result<()>,
    phase: BundlePhase,
    path: &Path,
    bytes: &[u8],
) -> Result<(), BundleError> {
    before(phase, path)?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn write_pointer(path: &Path, value: &str) -> Result<(), BundleError> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(value.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

fn relative_package(dir: &Path, package: &Path) -> Result<String, BundleError> {
    package
        .strip_prefix(dir)
        .map_err(|_| BundleError::Unsupported("package outside publication volume"))
        .and_then(|path| {
            if path.components().count() != 2 {
                return Err(BundleError::BadArgs);
            }
            path.to_str().map(str::to_owned).ok_or(BundleError::BadArgs)
        })
}

fn read_current(dir: &Path) -> Result<Option<String>, BundleError> {
    let path = dir.join(CURRENT);
    match path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
        Ok(meta) if !meta.is_file() => Err(BundleError::BadArgs),
        Ok(_) => {
            let mut value = String::new();
            File::open(path)?.read_to_string(&mut value)?;
            let value = value.trim();
            if value.is_empty() || value.contains("..") || value.starts_with('/') {
                return Err(BundleError::BadArgs);
            }
            let relative = Path::new(value);
            let mut components = relative.components();
            if components
                .next()
                .and_then(|component| component.as_os_str().to_str())
                != Some(VERSIONS)
                || components.next().is_none()
                || components.next().is_some()
            {
                return Err(BundleError::BadArgs);
            }
            let package = dir.join(relative);
            let meta = package.symlink_metadata()?;
            if !meta.is_dir() {
                return Err(BundleError::BadArgs);
            }
            Ok(Some(value.to_owned()))
        }
    }
}

fn read_manifest_revision(path: &Path) -> Result<(u32, u64), BundleError> {
    let bytes = fs::read(path.join(MANIFEST))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| BundleError::Mismatch("manifest utf8"))?;
    let version = field_u64(text, "package_version")? as u32;
    let revision = field_u64(text, "package_revision")?;
    Ok((version, revision))
}

fn encode_manifest(
    spec: VersionBundleSpec<'_>,
    mesh_id: &str,
    gs_id: &str,
    mesh: &[u8],
    gaussians: &[u8],
    binding: &[u8],
) -> Vec<u8> {
    let mesh_hash = sha256_hex(mesh);
    let gs_hash = sha256_hex(gaussians);
    let binding_hash = sha256_hex(binding);
    let gate = gate_json(spec.report);
    let self_hash = "0".repeat(64);
    let mut self_bytes = 0usize;
    for _ in 0..4 {
        let candidate = format_manifest(
            spec,
            ManifestParts {
                mesh_id,
                gs_id,
                mesh_bytes: mesh.len(),
                mesh_hash: &mesh_hash,
                gs_bytes: gaussians.len(),
                gs_hash: &gs_hash,
                binding_bytes: binding.len(),
                binding_hash: &binding_hash,
                manifest_bytes: self_bytes,
                manifest_hash: &self_hash,
                gate: &gate,
            },
        );
        let next = candidate.len();
        if next == self_bytes {
            break;
        }
        self_bytes = next;
    }
    let canonical = format_manifest(
        spec,
        ManifestParts {
            mesh_id,
            gs_id,
            mesh_bytes: mesh.len(),
            mesh_hash: &mesh_hash,
            gs_bytes: gaussians.len(),
            gs_hash: &gs_hash,
            binding_bytes: binding.len(),
            binding_hash: &binding_hash,
            manifest_bytes: self_bytes,
            manifest_hash: &self_hash,
            gate: &gate,
        },
    );
    let self_hash = sha256_hex(canonical.as_bytes());
    format_manifest(
        spec,
        ManifestParts {
            mesh_id,
            gs_id,
            mesh_bytes: mesh.len(),
            mesh_hash: &mesh_hash,
            gs_bytes: gaussians.len(),
            gs_hash: &gs_hash,
            binding_bytes: binding.len(),
            binding_hash: &binding_hash,
            manifest_bytes: canonical.len(),
            manifest_hash: &self_hash,
            gate: &gate,
        },
    )
    .into_bytes()
}

struct ManifestParts<'a> {
    mesh_id: &'a str,
    gs_id: &'a str,
    mesh_bytes: usize,
    mesh_hash: &'a str,
    gs_bytes: usize,
    gs_hash: &'a str,
    binding_bytes: usize,
    binding_hash: &'a str,
    manifest_bytes: usize,
    manifest_hash: &'a str,
    gate: &'a str,
}

fn format_manifest(spec: VersionBundleSpec<'_>, parts: ManifestParts<'_>) -> String {
    let ManifestParts {
        mesh_id,
        gs_id,
        mesh_bytes,
        mesh_hash,
        gs_bytes,
        gs_hash,
        binding_bytes,
        binding_hash,
        manifest_bytes,
        manifest_hash,
        gate,
    } = parts;
    format!(
        "{{\n  \"schema\":\"{SCHEMA}\",\n  \"package_version\":{},\n  \"package_revision\":{},\n  \"mesh\":{{\"path\":\"{MESH}\",\"bytes\":{},\"sha256\":\"{mesh_hash}\"}},\n  \"gaussians\":{{\"path\":\"{GAUSSIANS}\",\"bytes\":{},\"sha256\":\"{gs_hash}\"}},\n  \"binding\":{{\"path\":\"{BINDING}\",\"bytes\":{},\"sha256\":\"{binding_hash}\"}},\n  \"manifest\":{{\"path\":\"{MANIFEST}\",\"bytes\":{},\"sha256\":\"{manifest_hash}\"}},\n  \"mesh_id\":\"{}\",\n  \"mesh_revision\":{},\n  \"gaussians_id\":\"{}\",\n  \"gaussians_revision\":{},\n  \"binding_version\":{},\n  \"registration\":{{\"mesh\":\"{}\",\"mesh_revision\":{},\"gaussians\":\"{}\",\"gaussians_revision\":{},\"max_distance_m\":{:.17e}}},\n  \"p5\":{gate}\n}}\n",
        spec.package_version,
        spec.package_revision,
        mesh_bytes,
        gs_bytes,
        binding_bytes,
        manifest_bytes,
        json_escape(mesh_id),
        spec.mesh.rev,
        json_escape(gs_id),
        spec.gaussians.rev,
        spec.binding.version(),
        json_escape(mesh_id),
        spec.mesh.rev,
        json_escape(gs_id),
        spec.gaussians.rev,
        spec.binding.registration().max_distance_m
    )
}

fn gate_json(report: &Report) -> String {
    let checks = report
        .coverage
        .iter()
        .map(|coverage| {
            format!(
                "{{\"name\":\"{:?}\",\"required\":{},\"checked\":{},\"status\":\"{:?}\"}}",
                coverage.check, coverage.required, coverage.checked, coverage.status
            )
        })
        .collect::<Vec<_>>();
    format!(
        "{{\"schema\":\"m2-p5\",\"status\":\"passed\",\"fixed_vertices\":{},\"fixed_gaussians\":{},\"retained_intersections\":{},\"checks\":[{}]}}",
        report.fixed_vertices,
        report.fixed_gaussians,
        report.retained_intersections,
        checks.join(",")
    )
}

fn encode_binding(
    binding: &ProxyBinding,
    mesh_id: &str,
    gs_id: &str,
) -> Result<Vec<u8>, BundleError> {
    let registration = binding.registration();
    let mut rows = String::new();
    for (index, row) in binding.rows().iter().enumerate() {
        if index != 0 {
            rows.push(',');
        }
        rows.push_str(&format!(
            "{{\"row\":{},\"face\":{},\"vertices\":[{},{},{}],\"barycentric\":{},\"frame\":{},\"offset\":{},\"offset_tail\":{}}}",
            row.row,
            row.face,
            row.vertices[0], row.vertices[1], row.vertices[2],
            array_json(&row.barycentric),
            matrix_json(&row.frame),
            array_json(&row.offset_m),
            array_json(&row.offset_tail_m),
        ));
    }
    Ok(format!(
        "{{\"schema\":\"{BINDING_SCHEMA}\",\"version\":{},\"mesh\":\"{}\",\"mesh_revision\":{},\"gaussians\":\"{}\",\"gaussians_revision\":{},\"max_distance_m\":{:.17e},\"row_count\":{},\"rows\":[{}]}}\n",
        binding.version(),
        json_escape(mesh_id), registration.mesh_rev,
        json_escape(gs_id), registration.gs_rev,
        registration.max_distance_m,
        binding.rows().len(), rows,
    )
    .into_bytes())
}

fn array_json(values: &[f64; 3]) -> String {
    format!("[{:.17e},{:.17e},{:.17e}]", values[0], values[1], values[2])
}
fn matrix_json(matrix: &crate::Mat3) -> String {
    let mut values = Vec::with_capacity(9);
    for row in 0..3 {
        for column in 0..3 {
            values.push(format!("{:.17e}", matrix.at(row, column)));
        }
    }
    format!("[{}]", values.join(","))
}
fn json_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn verify_package(path: &Path, encoded: &Encoded<'_>) -> Result<(), BundleError> {
    verify_manifest_and_hashes(path)?;
    let mesh_bytes = fs::read(path.join(MESH))?;
    let gs_bytes = fs::read(path.join(GAUSSIANS))?;
    let binding_bytes = fs::read(path.join(BINDING))?;
    let manifest_bytes = fs::read(path.join(MANIFEST))?;
    encoded
        .mesh_expected
        .verify(&mesh_bytes)
        .map_err(bundle_cause)?;
    encoded
        .gs_expected
        .verify(&gs_bytes)
        .map_err(bundle_cause)?;
    let mesh_live = read_mesh_ply_bytes(&mesh_bytes, encoded.mesh_value.source_transform())
        .map_err(|_| BundleError::Mismatch("mesh geometry"))?;
    super::verify::check_mesh(encoded.mesh_value, &mesh_live)
        .map_err(|_| BundleError::Mismatch("mesh geometry"))?;
    let gs_live = read_gaussian_ply_bytes(&gs_bytes, &Default::default())
        .map_err(|_| BundleError::Mismatch("gaussian geometry"))?;
    if gs_live.source_transform() != encoded.document.source_transform()
        || gs_live.gaussians.origin_shift() != encoded.document.gaussians.origin_shift()
    {
        return Err(BundleError::Mismatch("gaussian frame"));
    }
    super::verify::check_gaussians(
        encoded.gaussians_value,
        &gs_live.gaussians,
        encoded.document.diagonal_m(),
    )
    .map_err(|_| BundleError::Mismatch("gaussian geometry"))?;
    verify_binding_semantics(
        &binding_bytes,
        encoded.binding_value,
        &encoded.mesh_id,
        &encoded.gs_id,
        encoded.mesh_value,
        &gs_live.gaussians,
    )?;
    verify_manifest_text(&manifest_bytes, encoded)?;
    Ok(())
}

fn verify_package_from_disk(
    path: &Path,
    spec: VersionBundleSpec<'_>,
    mesh_id: &str,
    gs_id: &str,
    expected_mesh: &Mesh,
    expected_gaussians: &Gaussians,
) -> Result<(), BundleError> {
    let manifest_bytes = fs::read(path.join(MANIFEST))?;
    let manifest =
        std::str::from_utf8(&manifest_bytes).map_err(|_| BundleError::Mismatch("manifest utf8"))?;
    if field_string(manifest, "schema")? != SCHEMA
        || field_string(manifest, "mesh_id")? != mesh_id
        || field_string(manifest, "gaussians_id")? != gs_id
        || field_u64(manifest, "package_version")? != spec.package_version as u64
        || field_u64(manifest, "package_revision")? != spec.package_revision
        || field_u64(manifest, "mesh_revision")? != spec.mesh.rev
        || field_u64(manifest, "gaussians_revision")? != spec.gaussians.rev
        || object_field_u64(manifest, "registration", "mesh_revision")? != spec.mesh.rev
        || object_field_u64(manifest, "registration", "gaussians_revision")? != spec.gaussians.rev
        || object_field_string(manifest, "registration", "mesh")? != mesh_id
        || object_field_string(manifest, "registration", "gaussians")? != gs_id
        || field_u64(manifest, "binding_version")? != spec.binding.version()
        || (object_field_f64(manifest, "registration", "max_distance_m")?
            - spec.binding.registration().max_distance_m)
            .abs()
            > f64::EPSILON
    {
        return Err(BundleError::Mismatch("manifest metadata"));
    }
    verify_manifest_and_hashes(path)?;
    let mesh_bytes = fs::read(path.join(MESH))?;
    let gs_bytes = fs::read(path.join(GAUSSIANS))?;
    let binding = fs::read(path.join(BINDING))?;
    let mesh_live = read_mesh_ply_bytes(&mesh_bytes, expected_mesh.source_transform())
        .map_err(|_| BundleError::Mismatch("mesh geometry"))?;
    super::verify::check_mesh(expected_mesh, &mesh_live)
        .map_err(|_| BundleError::Mismatch("mesh geometry"))?;
    let gs_live = read_gaussian_ply_bytes(&gs_bytes, &Default::default())
        .map_err(|_| BundleError::Mismatch("gaussian geometry"))?;
    if gs_live.source_transform() != spec.document.source_transform()
        || gs_live.gaussians.origin_shift() != spec.document.gaussians.origin_shift()
    {
        return Err(BundleError::Mismatch("gaussian frame"));
    }
    super::verify::check_gaussians(
        expected_gaussians,
        &gs_live.gaussians,
        spec.document.diagonal_m(),
    )
    .map_err(|_| BundleError::Mismatch("gaussian geometry"))?;
    verify_binding_semantics(
        &binding,
        spec.binding,
        mesh_id,
        gs_id,
        expected_mesh,
        &gs_live.gaussians,
    )?;
    Ok(())
}

fn verify_manifest_and_hashes(path: &Path) -> Result<(), BundleError> {
    let bytes = fs::read(path.join(MANIFEST))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| BundleError::Mismatch("manifest utf8"))?;
    if field_string(text, "schema")? != SCHEMA
        || object_field_string(text, "mesh", "path")? != MESH
        || object_field_string(text, "gaussians", "path")? != GAUSSIANS
        || object_field_string(text, "binding", "path")? != BINDING
        || object_field_string(text, "manifest", "path")? != MANIFEST
    {
        return Err(BundleError::Mismatch("manifest structure"));
    }
    let manifest_bytes = object_field_u64(text, "manifest", "bytes")?;
    let manifest_hash = object_field_string(text, "manifest", "sha256")?;
    if manifest_bytes != bytes.len() as u64
        || manifest_hash.len() != 64
        || !manifest_hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(BundleError::Mismatch("manifest hash"));
    }
    let canonical = canonical_manifest_bytes(text, &manifest_hash)?;
    if sha256_hex(&canonical) != manifest_hash {
        return Err(BundleError::Mismatch("manifest hash"));
    }
    for (name, key) in [
        (MESH, "mesh"),
        (GAUSSIANS, "gaussians"),
        (BINDING, "binding"),
    ] {
        let payload = fs::read(path.join(name))?;
        if object_field_u64(text, key, "bytes")? != payload.len() as u64
            || object_field_string(text, key, "sha256")? != sha256_hex(&payload)
        {
            return Err(BundleError::Mismatch("artifact hash"));
        }
    }
    Ok(())
}

fn canonical_manifest_bytes(text: &str, hash: &str) -> Result<Vec<u8>, BundleError> {
    let marker = format!(
        "\"manifest\":{{\"path\":\"{MANIFEST}\",\"bytes\":{},\"sha256\":\"{hash}\"}}",
        object_field_u64(text, "manifest", "bytes")?
    );
    let replacement = format!(
        "\"manifest\":{{\"path\":\"{MANIFEST}\",\"bytes\":{},\"sha256\":\"{}\"}}",
        object_field_u64(text, "manifest", "bytes")?,
        "0".repeat(64)
    );
    if text.matches(&marker).count() != 1 {
        return Err(BundleError::Mismatch("manifest hash"));
    }
    Ok(text.replacen(&marker, &replacement, 1).into_bytes())
}

fn verify_manifest_text(bytes: &[u8], encoded: &Encoded<'_>) -> Result<(), BundleError> {
    if bytes != encoded.manifest.bytes {
        return Err(BundleError::Mismatch("manifest"));
    }
    Ok(())
}

fn verify_binding(
    bytes: &[u8],
    expected: &ProxyBinding,
    mesh_id: &str,
    gs_id: &str,
) -> Result<(), BundleError> {
    let text = std::str::from_utf8(bytes).map_err(|_| BundleError::Mismatch("binding utf8"))?;
    if field_string(text, "schema")? != BINDING_SCHEMA
        || field_string(text, "mesh")? != mesh_id
        || field_string(text, "gaussians")? != gs_id
        || field_u64(text, "version")? != expected.version()
        || field_u64(text, "mesh_revision")? != expected.registration().mesh_rev
        || field_u64(text, "gaussians_revision")? != expected.registration().gs_rev
        || field_u64(text, "row_count")? != expected.rows().len() as u64
        || (field_f64(text, "max_distance_m")? - expected.registration().max_distance_m).abs()
            > f64::EPSILON
    {
        return Err(BundleError::Mismatch("binding metadata"));
    }
    let rows = parse_rows(text)?;
    if rows.len() != expected.rows().len() {
        return Err(BundleError::Mismatch("binding rows"));
    }
    for (actual, wanted) in rows.iter().zip(expected.rows()) {
        if actual != wanted {
            return Err(BundleError::Mismatch("binding row"));
        }
    }
    Ok(())
}

fn verify_binding_semantics(
    bytes: &[u8],
    expected: &ProxyBinding,
    mesh_id: &str,
    gs_id: &str,
    mesh: &Mesh,
    gaussians: &Gaussians,
) -> Result<(), BundleError> {
    verify_binding(bytes, expected, mesh_id, gs_id)?;
    let text = std::str::from_utf8(bytes).map_err(|_| BundleError::Mismatch("binding utf8"))?;
    let rows = parse_rows(text)?;
    if rows.len() != gaussians.active_count()? {
        return Err(BundleError::Mismatch("binding statistics"));
    }
    let active = gaussians.active().iter()?.collect::<HashSet<_>>();
    let face_count = u32::try_from(mesh.faces().count()?)
        .map_err(|_| BundleError::Mismatch("binding statistics"))?;
    let vertex_count = u32::try_from(mesh.columns().positions[0].len())
        .map_err(|_| BundleError::Mismatch("binding statistics"))?;
    let mut seen = HashSet::new();
    for row in rows {
        if !active.contains(&row.row)
            || !seen.insert(row.row)
            || row.face >= face_count
            || row.vertices.iter().any(|&vertex| vertex >= vertex_count)
            || row.barycentric.iter().any(|value| !value.is_finite())
            || row.barycentric.iter().sum::<f64>() != 1.0
            || !row.frame.is_finite()
            || !row.frame.is_orthogonal(1e-12)
            || row.frame.determinant() <= 0.0
            || row.offset_m.iter().any(|value| !value.is_finite())
            || row.offset_tail_m.iter().any(|value| !value.is_finite())
        {
            return Err(BundleError::Mismatch("binding geometry"));
        }
        if mesh.triangle(row.face)? != row.vertices {
            return Err(BundleError::Mismatch("binding triangle"));
        }
    }
    if seen.len() != active.len() {
        return Err(BundleError::Mismatch("binding rows"));
    }
    Ok(())
}

fn parse_rows(text: &str) -> Result<Vec<crate::proxy::Attachment>, BundleError> {
    let marker = "\"rows\":[";
    let start = text
        .find(marker)
        .ok_or(BundleError::Mismatch("binding rows"))?
        + marker.len();
    let end = text[start..]
        .rfind("]}")
        .map(|offset| start + offset)
        .ok_or(BundleError::Mismatch("binding rows"))?;
    let mut rows = Vec::new();
    let mut cursor = start;
    while cursor < end {
        let Some(open_offset) = text[cursor..end].find('{') else {
            break;
        };
        let open = cursor + open_offset;
        let Some(close_offset) = text[open..end].find('}') else {
            return Err(BundleError::Mismatch("binding row"));
        };
        let close = open + close_offset;
        let object = &text[open..=close];
        let vertices: [u64; 3] = field_array_u64(object, "vertices", 3)?;
        let barycentric = field_array_f64(object, "barycentric", 3)?;
        let frame_values: [f64; 9] = field_array_f64(object, "frame", 9)?;
        let frame = crate::Mat3::from_cols([
            [frame_values[0], frame_values[3], frame_values[6]],
            [frame_values[1], frame_values[4], frame_values[7]],
            [frame_values[2], frame_values[5], frame_values[8]],
        ]);
        rows.push(crate::proxy::Attachment {
            row: field_u64(object, "row")? as u32,
            face: field_u64(object, "face")? as u32,
            vertices: [vertices[0] as u32, vertices[1] as u32, vertices[2] as u32],
            barycentric,
            frame,
            offset_m: field_array_f64(object, "offset", 3)?,
            offset_tail_m: field_array_f64(object, "offset_tail", 3)?,
        });
        cursor = close + 1;
    }
    Ok(rows)
}

fn object_field_span<'a>(text: &'a str, object: &str, key: &str) -> Result<&'a str, BundleError> {
    let marker = format!("\"{object}\":{{");
    let start = text
        .find(&marker)
        .ok_or(BundleError::Mismatch("object missing"))?
        + marker.len();
    let tail = &text[start..];
    let end = tail.find('}').ok_or(BundleError::Mismatch("object end"))?;
    field_span(&tail[..end], key)
}
fn object_field_string(text: &str, object: &str, key: &str) -> Result<String, BundleError> {
    let span = object_field_span(text, object, key)?;
    if !span.starts_with('"') || !span.ends_with('"') {
        return Err(BundleError::Mismatch("object string"));
    }
    Ok(span[1..span.len() - 1]
        .replace("\\\"", "\"")
        .replace("\\\\", "\\"))
}
fn object_field_u64(text: &str, object: &str, key: &str) -> Result<u64, BundleError> {
    object_field_span(text, object, key)?
        .trim()
        .parse()
        .map_err(|_| BundleError::Mismatch("object integer"))
}
fn object_field_f64(text: &str, object: &str, key: &str) -> Result<f64, BundleError> {
    object_field_span(text, object, key)?
        .trim()
        .parse()
        .map_err(|_| BundleError::Mismatch("object float"))
}

fn field_span<'a>(text: &'a str, key: &str) -> Result<&'a str, BundleError> {
    let needle = format!("\"{key}\":");
    let start = text
        .find(&needle)
        .ok_or(BundleError::Mismatch("field missing"))?
        + needle.len();
    let tail = &text[start..];
    let end = if let Some(stripped) = tail.strip_prefix('"') {
        stripped
            .find('"')
            .map(|value| value + 2)
            .ok_or(BundleError::Mismatch("field string"))?
    } else if tail.starts_with('[') {
        tail.find(']').ok_or(BundleError::Mismatch("field array"))?
    } else {
        tail.find([',', '}']).unwrap_or(tail.len())
    };
    Ok(&tail[..end])
}
fn field_string(text: &str, key: &str) -> Result<String, BundleError> {
    let span = field_span(text, key)?;
    if !span.starts_with('"') || !span.ends_with('"') {
        return Err(BundleError::Mismatch("field string"));
    }
    Ok(span[1..span.len() - 1]
        .replace("\\\"", "\"")
        .replace("\\\\", "\\"))
}
fn field_u64(text: &str, key: &str) -> Result<u64, BundleError> {
    field_span(text, key)?
        .trim()
        .parse()
        .map_err(|_| BundleError::Mismatch("field integer"))
}
fn field_f64(text: &str, key: &str) -> Result<f64, BundleError> {
    field_span(text, key)?
        .trim()
        .parse()
        .map_err(|_| BundleError::Mismatch("field float"))
}
fn field_array_u64<const N: usize>(
    text: &str,
    key: &str,
    expected: usize,
) -> Result<[u64; N], BundleError> {
    if N != expected {
        return Err(BundleError::BadArgs);
    }
    let span = field_span(text, key)?;
    let values = span
        .trim_matches(['[', ']'])
        .split(',')
        .map(|value| {
            value
                .trim()
                .parse()
                .map_err(|_| BundleError::Mismatch("field array"))
        })
        .collect::<Result<Vec<u64>, BundleError>>()?;
    values
        .try_into()
        .map_err(|_| BundleError::Mismatch("field array"))
}
fn field_array_f64<const N: usize>(
    text: &str,
    key: &str,
    expected: usize,
) -> Result<[f64; N], BundleError> {
    if N != expected {
        return Err(BundleError::BadArgs);
    }
    let span = field_span(text, key)?;
    let values = span
        .trim_matches(['[', ']'])
        .split(',')
        .map(|value| {
            value
                .trim()
                .parse()
                .map_err(|_| BundleError::Mismatch("field array"))
        })
        .collect::<Result<Vec<f64>, BundleError>>()?;
    values
        .try_into()
        .map_err(|_| BundleError::Mismatch("field array"))
}

// Small dependency-free SHA-256 implementation for on-disk manifest hashes.
fn sha256_hex(bytes: &[u8]) -> String {
    let mut state = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    let mut block = [0u8; 64];
    let mut offset = 0;
    while offset + 64 <= bytes.len() {
        block.copy_from_slice(&bytes[offset..offset + 64]);
        sha256_block(&mut state, &block);
        offset += 64;
    }
    let remainder = &bytes[offset..];
    block.fill(0);
    block[..remainder.len()].copy_from_slice(remainder);
    block[remainder.len()] = 0x80;
    if remainder.len() >= 56 {
        sha256_block(&mut state, &block);
        block.fill(0);
    }
    block[56..].copy_from_slice(&bit_len.to_be_bytes());
    sha256_block(&mut state, &block);
    let mut output = String::with_capacity(64);
    for word in state {
        output.push_str(&format!("{word:08x}"));
    }
    output
}

fn sha256_block(state: &mut [u32; 8], block: &[u8; 64]) {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut schedule = [0u32; 64];
    for (index, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
        schedule[index] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for index in 16..64 {
        let x = schedule[index - 15];
        let y = schedule[index - 2];
        let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
        let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
        schedule[index] = schedule[index - 16]
            .wrapping_add(s0)
            .wrapping_add(schedule[index - 7])
            .wrapping_add(s1);
    }
    let mut working = *state;
    for index in 0..64 {
        let [a, b, c, d, e, f, g, h] = working;
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choice = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(choice)
            .wrapping_add(K[index])
            .wrapping_add(schedule[index]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(majority);
        working = [
            temp1.wrapping_add(temp2),
            a,
            b,
            c,
            d.wrapping_add(temp1),
            e,
            f,
            g,
        ];
    }
    for (slot, value) in state.iter_mut().zip(working) {
        *slot = slot.wrapping_add(value);
    }
}
