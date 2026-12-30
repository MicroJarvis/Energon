use super::*;
use crate::{
    GaussianColumns, GaussianPlyDocument, GaussianPlyImportOptions, Gaussians, Mat3, Mesh,
    MeshColumns, Metadata, Object, Scene, SceneStore, SourceTransform,
    proxy::{self, Driver, Registration},
    read_gaussian_ply_bytes, write_gaussian_ply_bytes,
};
use energon_core::{Column, transaction::Options as CoreOptions};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const OPTIONS: CoreOptions = CoreOptions {
    if_rev: None,
    reserve_bytes: 0,
    budget_bytes: usize::MAX,
};

struct Fixture {
    dir: PathBuf,
    store: SceneStore,
    spec: VersionBundleSpec<'static>,
    _doc: Box<GaussianPlyDocument>,
}

fn columns(points: &[[f32; 3]]) -> [Column<f32>; 3] {
    std::array::from_fn(|axis| {
        Column::from_slice(&points.iter().map(|p| p[axis]).collect::<Vec<_>>())
    })
}

fn fixture() -> Fixture {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "u2-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).unwrap();
    let mesh = Mesh::new(MeshColumns {
        positions: columns(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]]),
        corner_vertices: Column::from_slice(&[0, 1, 2]),
        ..Default::default()
    })
    .unwrap();
    let gaussians = Gaussians::new(
        0,
        GaussianColumns {
            centers: columns(&[[0.25, 0.25, 0.1]]),
            log_scales: [
                Column::filled(1, -2.),
                Column::filled(1, -2.),
                Column::filled(1, -2.),
            ],
            rotations_wxyz: [
                Column::filled(1, 1.),
                Column::filled(1, 0.),
                Column::filled(1, 0.),
                Column::filled(1, 0.),
            ],
            opacity_logits: Column::filled(1, 0.),
            sh_dc: [
                Column::filled(1, 0.),
                Column::filled(1, 0.),
                Column::filled(1, 0.),
            ],
            sh_rest: vec![],
        },
    )
    .unwrap();
    let input = write_gaussian_ply_bytes(
        &gaussians,
        &SourceTransform::identity(),
        &Default::default(),
    )
    .unwrap();
    let doc = read_gaussian_ply_bytes(&input, &GaussianPlyImportOptions::default()).unwrap();
    let mut scene = Scene::default();
    let mesh_id = scene.insert(Object::Mesh(mesh)).unwrap();
    let gs_id = scene
        .insert(Object::Gaussians(doc.gaussians.clone()))
        .unwrap();
    let store = SceneStore::new(scene, 1, usize::MAX, |id| Metadata {
        name: id.into(),
        rev: 1,
    })
    .unwrap();
    let registration = Registration {
        mesh: mesh_id,
        mesh_rev: 1,
        gs: gs_id,
        gs_rev: 1,
        max_distance_m: 1.,
    };
    let binding = proxy::bind(&store.snapshot(), registration).unwrap();
    let followed = proxy::follow(
        &store,
        Some(&binding),
        binding.version(),
        Driver::Rigid {
            rotation: Mat3::IDENTITY,
            translation: [0.; 3],
        },
        OPTIONS,
    )
    .unwrap();
    let doc = Box::new(doc);
    let spec = VersionBundleSpec {
        mesh: At {
            object: mesh_id,
            rev: 1,
        },
        gaussians: At {
            object: gs_id,
            rev: 1,
        },
        document: Box::leak(doc.clone()),
        binding: Box::leak(Box::new(binding)),
        report: Box::leak(Box::new(followed.report)),
        package_version: 1,
        package_revision: 1,
    };
    Fixture {
        dir,
        store,
        spec,
        _doc: doc,
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn publish(fixture: &Fixture, version: u32, revision: u64) -> VersionBundleReceipt {
    publish_version_bundle(
        &fixture.store,
        VersionBundleSpec {
            package_version: version,
            package_revision: revision,
            ..fixture.spec
        },
        &fixture.dir,
    )
}

fn current_bytes(dir: &Path) -> Vec<u8> {
    fs::read(dir.join(CURRENT)).unwrap()
}

fn rewrite_package_hashes(package: &Path) {
    let mut manifest = fs::read_to_string(package.join(MANIFEST)).unwrap();
    for (key, name) in [
        ("mesh", MESH),
        ("gaussians", GAUSSIANS),
        ("binding", BINDING),
    ] {
        let object = format!("\"{key}\":{{\"path\":\"{name}\",\"bytes\":");
        let start = manifest.find(&object).unwrap();
        let hash = start + manifest[start..].find("\"sha256\":\"").unwrap() + 10;
        let value = sha256_hex(&fs::read(package.join(name)).unwrap());
        manifest.replace_range(hash..hash + 64, &value);
    }
    let self_marker = "\"manifest\":{\"path\":\"manifest.json\",\"bytes\":";
    let start = manifest.find(self_marker).unwrap();
    let hash = start + manifest[start..].find("\"sha256\":\"").unwrap() + 10;
    let canonical = format!(
        "{}{}{}",
        &manifest[..hash],
        "0".repeat(64),
        &manifest[hash + 64..]
    );
    let value = sha256_hex(canonical.as_bytes());
    manifest.replace_range(hash..hash + 64, &value);
    fs::write(package.join(MANIFEST), manifest).unwrap();
}

fn mutate_artifact(package: &Path, name: &str) {
    let path = package.join(name);
    let mut bytes = fs::read(&path).unwrap();
    if name == MESH {
        let index = bytes
            .windows(b"end_header\n".len())
            .position(|window| window == b"end_header\n")
            .unwrap()
            + b"end_header\n".len();
        bytes[index] ^= 1;
    } else if name == GAUSSIANS {
        let index = bytes
            .windows(5)
            .position(|window| window == b"end_h")
            .unwrap();
        let index = bytes[index..]
            .windows(b"end_header\n".len())
            .position(|window| window == b"end_header\n")
            .unwrap()
            + index
            + b"end_header\n".len();
        bytes[index] ^= 1;
    } else {
        let mut text = String::from_utf8(bytes).unwrap();
        let marker = "\"max_distance_m\":";
        let start = text.find(marker).unwrap() + marker.len();
        let end = start + text[start..].find(',').unwrap();
        text.replace_range(start..end, "2.00000000000000000e+00");
        bytes = text.into_bytes();
    }
    fs::write(path, bytes).unwrap();
    rewrite_package_hashes(package);
}

fn truncate_artifact(package: &Path, name: &str) {
    let path = package.join(name);
    let mut bytes = fs::read(&path).unwrap();
    if name == BINDING {
        let mut text = String::from_utf8(bytes).unwrap();
        let marker = "\"frame\":[";
        let start = text.find(marker).unwrap() + marker.len();
        let end = start + text[start..].find(']').unwrap();
        text.replace_range(start..end, "1.0");
        bytes = text.into_bytes();
    } else {
        let end_header = bytes
            .windows(b"end_header\n".len())
            .position(|window| window == b"end_header\n")
            .unwrap()
            + b"end_header\n".len();
        bytes.truncate(end_header + 1);
    }
    fs::write(path, bytes).unwrap();
    rewrite_package_hashes(package);
}

#[test]
fn first_publish_and_upgrade_keep_four_files_and_manifest_hashes() {
    let fixture = fixture();
    let first = publish(&fixture, 1, 1);
    assert_eq!(first.state, BundleState::Published, "receipt={first:?}");
    assert_eq!(first.staged_readback, BundleReadback::Passed);
    assert_eq!(first.readback, BundleReadback::Passed);
    let current = current_bytes(&fixture.dir);
    let package = fixture.dir.join(String::from_utf8(current).unwrap().trim());
    for name in [MESH, GAUSSIANS, BINDING, MANIFEST] {
        assert!(package.join(name).is_file(), "missing {name}");
    }
    let manifest = fs::read_to_string(package.join(MANIFEST)).unwrap();
    assert!(manifest.contains("energon.dual-asset.v1"));
    assert!(manifest.contains("m2-p5"));
    for artifact in [MESH, GAUSSIANS, BINDING, MANIFEST] {
        assert!(manifest.contains(&format!("\"path\":\"{artifact}\",\"bytes\":")));
        assert!(manifest.contains(&format!(
            "\"path\":\"{artifact}\",\"bytes\":{},\"sha256\":\"",
            fs::metadata(package.join(artifact)).unwrap().len()
        )));
    }
    let original_manifest = fs::read(package.join(MANIFEST)).unwrap();
    let mut corrupted = original_manifest.clone();
    let manifest_start = corrupted
        .windows(b"\"manifest\":{".len())
        .position(|window| window == b"\"manifest\":{")
        .unwrap();
    let hash_marker = b"\"sha256\":\"";
    let hash_start = corrupted[manifest_start..]
        .windows(hash_marker.len())
        .position(|window| window == hash_marker)
        .unwrap()
        + manifest_start
        + hash_marker.len();
    corrupted[hash_start] = if corrupted[hash_start] == b'0' {
        b'1'
    } else {
        b'0'
    };
    fs::write(package.join(MANIFEST), corrupted).unwrap();
    assert!(verify_manifest_and_hashes(&package).is_err());
    fs::write(package.join(MANIFEST), original_manifest).unwrap();
    let retry = publish(&fixture, 1, 1);
    assert_eq!(retry.state, BundleState::Published);
    assert_eq!(retry.staged_readback, BundleReadback::Passed);
    assert_eq!(retry.readback, BundleReadback::Passed);
    let old = snapshot(&fixture.dir);
    let second = publish(&fixture, 2, 2);
    assert_eq!(second.state, BundleState::Published);
    assert_ne!(old.current, current_bytes(&fixture.dir));
    assert_eq!(old.package_files.len(), 4);
    assert!(
        fs::read_to_string(fixture.dir.join(CURRENT))
            .unwrap()
            .contains("v2-2")
    );
    assert!(fs::read_dir(&fixture.dir).unwrap().flatten().all(|entry| {
        !entry
            .file_name()
            .to_string_lossy()
            .starts_with(".energon-u2-")
    }));
}

#[test]
fn each_of_four_writes_fails_without_a_staging_residue_or_pointer() {
    for fault in [
        BundlePhase::WriteMesh,
        BundlePhase::WriteGaussians,
        BundlePhase::WriteBinding,
        BundlePhase::WriteManifest,
    ] {
        let fixture = fixture();
        let receipt = run_for_test(&fixture.store, fixture.spec, &fixture.dir, |phase, _| {
            if phase == fault {
                return Err(ErrorKind::StorageFull.into());
            }
            Ok(())
        });
        assert!(receipt.error.is_some());
        assert_eq!(receipt.state, BundleState::Absent);
        assert!(receipt.staging_clean);
        assert!(!fixture.dir.join(CURRENT).exists());
        assert!(fs::read_dir(&fixture.dir).unwrap().flatten().all(|entry| {
            !entry
                .file_name()
                .to_string_lossy()
                .starts_with(".energon-u2-")
        }));
    }
}

#[test]
fn staged_hash_failure_and_switch_failure_leave_v1_byte_for_byte_intact() {
    let fixture = fixture();
    publish(&fixture, 1, 1);
    let before = snapshot(&fixture.dir);
    let bad_readback = run_for_test(
        &fixture.store,
        VersionBundleSpec {
            package_version: 2,
            package_revision: 2,
            ..fixture.spec
        },
        &fixture.dir,
        |phase, path| {
            if phase == BundlePhase::IndependentReadback
                && path.file_name().and_then(|n| n.to_str()) == Some("package")
            {
                fs::write(path.join(MESH), b"corrupt")?;
            }
            Ok(())
        },
    );
    assert_eq!(bad_readback.state, BundleState::Published);
    assert_eq!(bad_readback.current, Some(PathBuf::from("versions/v1-1")));
    assert!(bad_readback.bytes_equal);
    assert_eq!(before, snapshot(&fixture.dir));
    let switch = run_for_test(
        &fixture.store,
        VersionBundleSpec {
            package_version: 2,
            package_revision: 2,
            ..fixture.spec
        },
        &fixture.dir,
        |phase, _| {
            if phase == BundlePhase::Switch {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    );
    assert_eq!(switch.state, BundleState::Published);
    assert_eq!(switch.current, Some(PathBuf::from("versions/v1-1")));
    assert!(switch.bytes_equal);
    assert_eq!(before, snapshot(&fixture.dir));
}

#[test]
fn semantic_asset_tampering_with_rehashed_manifest_never_advances_current() {
    for artifact in [MESH, GAUSSIANS, BINDING] {
        let fixture = fixture();
        publish(&fixture, 1, 1);
        let before = snapshot(&fixture.dir);
        let receipt = run_for_test(
            &fixture.store,
            VersionBundleSpec {
                package_version: 2,
                package_revision: 2,
                ..fixture.spec
            },
            &fixture.dir,
            |phase, path| {
                if phase == BundlePhase::IndependentReadback
                    && path.file_name().and_then(|name| name.to_str()) == Some("package")
                {
                    mutate_artifact(path, artifact);
                }
                Ok(())
            },
        );
        assert_eq!(receipt.state, BundleState::Published, "artifact={artifact}");
        assert_eq!(receipt.current, Some(PathBuf::from("versions/v1-1")));
        assert!(receipt.bytes_equal);
        assert_eq!(before, snapshot(&fixture.dir), "artifact={artifact}");
    }
}

#[test]
fn truncation_and_binding_parse_mismatch_never_advance_current() {
    for artifact in [MESH, GAUSSIANS, BINDING] {
        let fixture = fixture();
        publish(&fixture, 1, 1);
        let before = snapshot(&fixture.dir);
        let receipt = run_for_test(
            &fixture.store,
            VersionBundleSpec {
                package_version: 2,
                package_revision: 2,
                ..fixture.spec
            },
            &fixture.dir,
            |phase, path| {
                if phase == BundlePhase::IndependentReadback
                    && path.file_name().and_then(|name| name.to_str()) == Some("package")
                {
                    truncate_artifact(path, artifact);
                }
                Ok(())
            },
        );
        assert_eq!(receipt.state, BundleState::Published, "artifact={artifact}");
        assert_eq!(receipt.current, Some(PathBuf::from("versions/v1-1")));
        assert!(receipt.bytes_equal);
        assert_eq!(before, snapshot(&fixture.dir), "artifact={artifact}");
    }
}

#[test]
fn symlinked_target_package_is_rejected_without_a_current_pointer() {
    let fixture = fixture();
    fs::create_dir(fixture.dir.join(VERSIONS)).unwrap();
    let outside = fixture.dir.join("outside-package");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, fixture.dir.join(VERSIONS).join("v1-1")).unwrap();
    let receipt = publish(&fixture, 1, 1);
    assert_eq!(receipt.state, BundleState::Absent);
    assert_eq!(receipt.code(), Some("bad_args"));
    assert!(!fixture.dir.join(CURRENT).exists());
}

#[test]
fn interrupted_switch_reuses_valid_orphan_and_keeps_v1_until_retry() {
    let fixture = fixture();
    publish(&fixture, 1, 1);
    let before = snapshot(&fixture.dir);
    let interrupted = run_for_test(
        &fixture.store,
        VersionBundleSpec {
            package_version: 2,
            package_revision: 2,
            ..fixture.spec
        },
        &fixture.dir,
        |phase, path| {
            if phase == BundlePhase::Switch
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".energon-current-"))
            {
                return Err(ErrorKind::Interrupted.into());
            }
            Ok(())
        },
    );
    assert_eq!(interrupted.state, BundleState::Published);
    assert_eq!(interrupted.current, Some(PathBuf::from("versions/v1-1")));
    assert!(interrupted.bytes_equal);
    assert_eq!(before, snapshot(&fixture.dir));
    assert!(fixture.dir.join(VERSIONS).join("v2-2").is_dir());
    let stale = fixture.dir.join(".energon-u2-v2-2-stale");
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("partial"), b"partial").unwrap();
    let retry = publish(&fixture, 2, 2);
    assert_eq!(retry.state, BundleState::Published, "receipt={retry:?}");
    assert_eq!(retry.readback, BundleReadback::Passed);
    assert!(
        fs::read_to_string(fixture.dir.join(CURRENT))
            .unwrap()
            .contains("v2-2")
    );
    assert!(!stale.exists());
}

#[test]
fn directory_sync_failure_before_switch_preserves_v1_receipt_and_bytes() {
    let fixture = fixture();
    publish(&fixture, 1, 1);
    let before = snapshot(&fixture.dir);
    let receipt = run_for_test(
        &fixture.store,
        VersionBundleSpec {
            package_version: 2,
            package_revision: 2,
            ..fixture.spec
        },
        &fixture.dir,
        |phase, path| {
            if phase == BundlePhase::DirectorySync && path.ends_with(VERSIONS) {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    );
    assert_eq!(receipt.state, BundleState::Published);
    assert_eq!(receipt.current, Some(PathBuf::from("versions/v1-1")));
    assert!(receipt.bytes_equal);
    assert_eq!(before, snapshot(&fixture.dir));
    assert!(!fixture.dir.join(VERSIONS).join("v2-2").exists());
}

#[test]
fn first_publish_versions_directory_sync_failure_leaves_no_current_or_directory() {
    let fixture = fixture();
    let receipt = run_for_test(
        &fixture.store,
        VersionBundleSpec {
            package_version: 1,
            package_revision: 1,
            ..fixture.spec
        },
        &fixture.dir,
        |phase, path| {
            if phase == BundlePhase::DirectorySync && path.ends_with(VERSIONS) {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    );
    assert_eq!(receipt.state, BundleState::Absent);
    assert_eq!(receipt.current, None);
    assert!(receipt.bytes_equal);
    assert!(!fixture.dir.join(CURRENT).exists());
    assert!(!fixture.dir.join(VERSIONS).exists());
}

#[test]
fn directory_sync_failure_after_switch_rolls_back_first_publish_and_upgrade() {
    let first = fixture();
    let first_receipt = run_for_test(
        &first.store,
        VersionBundleSpec {
            package_version: 1,
            package_revision: 1,
            ..first.spec
        },
        &first.dir,
        |phase, path| {
            if phase == BundlePhase::DirectorySync
                && path == first.dir.canonicalize().unwrap().as_path()
            {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    );
    assert_eq!(first_receipt.state, BundleState::Absent);
    assert_eq!(first_receipt.current, None);
    assert!(first_receipt.bytes_equal);
    assert!(!first.dir.join(CURRENT).exists());
    assert!(!first.dir.join(VERSIONS).join("v1-1").exists());

    let upgrade = fixture();
    publish(&upgrade, 1, 1);
    let before = snapshot(&upgrade.dir);
    let receipt = run_for_test(
        &upgrade.store,
        VersionBundleSpec {
            package_version: 2,
            package_revision: 2,
            ..upgrade.spec
        },
        &upgrade.dir,
        |phase, path| {
            if phase == BundlePhase::DirectorySync
                && path == upgrade.dir.canonicalize().unwrap().as_path()
            {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    );
    assert_eq!(receipt.state, BundleState::Published);
    assert_eq!(receipt.current, Some(PathBuf::from("versions/v1-1")));
    assert!(receipt.bytes_equal);
    assert_eq!(before, snapshot(&upgrade.dir));
    assert!(!upgrade.dir.join(VERSIONS).join("v2-2").exists());
}

#[test]
fn rollback_failure_reports_actual_v2_and_idempotent_retry_reuses_it() {
    let fixture = fixture();
    publish(&fixture, 1, 1);
    let mut parent_failed = false;
    let failed = run_for_test(
        &fixture.store,
        VersionBundleSpec {
            package_version: 2,
            package_revision: 2,
            ..fixture.spec
        },
        &fixture.dir,
        |phase, path| {
            if phase == BundlePhase::DirectorySync
                && path == fixture.dir.canonicalize().unwrap().as_path()
            {
                parent_failed = true;
                return Err(ErrorKind::PermissionDenied.into());
            }
            if parent_failed
                && phase == BundlePhase::Switch
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".energon-current-"))
            {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    );
    assert_eq!(failed.state, BundleState::Published);
    assert_eq!(
        failed.current,
        Some(PathBuf::from("versions/v2-2")),
        "receipt={failed:?}"
    );
    assert!(!failed.bytes_equal);
    assert!(fixture.dir.join(VERSIONS).join("v2-2").is_dir());
    let retry = publish(&fixture, 2, 2);
    assert_eq!(retry.state, BundleState::Published, "receipt={retry:?}");
    assert_eq!(retry.current, Some(PathBuf::from("versions/v2-2")));
    assert!(retry.bytes_equal);
    assert_eq!(retry.error, None);
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    current: Vec<u8>,
    package_files: Vec<Vec<u8>>,
}

fn snapshot(dir: &Path) -> Snapshot {
    let current = fs::read(dir.join(CURRENT)).unwrap();
    let package = dir.join(String::from_utf8(current.clone()).unwrap().trim());
    let mut package_files = [MESH, GAUSSIANS, BINDING, MANIFEST]
        .into_iter()
        .map(|name| fs::read(package.join(name)).unwrap())
        .collect::<Vec<_>>();
    package_files.sort();
    Snapshot {
        current,
        package_files,
    }
}
