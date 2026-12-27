use super::*;
use crate::{
    Axis, Field, GaussianColumns, Gaussians, Object, Scene, SourceTransform, read_mesh_ply_bytes,
};
use energon_core::{
    PAGE_BYTES,
    transaction::{Metadata, Options, Step},
};
use std::{fmt::Write as _, io::Write as _, sync::Arc};

const SOURCE: &[u8] = include_bytes!("../../../../benchmarks/m0/negative/unknown_units.ply");
const PLAN: &str = include_str!("../../../../benchmarks/m0/protocol/plan.json");
const OPTIONS: Options = Options {
    if_rev: None,
    reserve_bytes: 0,
    budget_bytes: PAGE_BYTES,
};

struct Fixture {
    dir: PathBuf,
    store: SceneStore,
    at: At,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("c5-{}-{id}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        fs::write(dir.join("source.ply"), SOURCE).unwrap();
        let input = fs::read(dir.join("source.ply")).unwrap();
        let mut scene = Scene::default();
        let object = scene
            .insert(Object::Mesh(
                read_mesh_ply_bytes(&input, &SourceTransform::identity()).unwrap(),
            ))
            .unwrap();
        scene
            .insert(Object::Gaussians(
                Gaussians::new(0, GaussianColumns::default()).unwrap(),
            ))
            .unwrap();
        let store = SceneStore::new(scene, 8, usize::MAX, |id| Metadata {
            name: id.into(),
            rev: if id == "m1" { 3 } else { 7 },
        })
        .unwrap();
        let mut edit = store.begin(OPTIONS, &[Step::On(object, 3)]).unwrap();
        edit.step(|e| {
            e.rename("triangle");
            Ok(())
        })
        .unwrap();
        edit.commit().unwrap();
        Self {
            dir,
            store,
            at: At { object, rev: 4 },
        }
    }

    fn export(&self, before: impl FnMut(Phase, &Path) -> io::Result<()>) -> Receipt {
        run(
            &self.store,
            self.at,
            Format::MeshPly,
            &self.dir,
            Path::new("out.ply"),
            before,
            |_, _| {},
        )
    }

    fn assert_files(&self, expected: Option<&[u8]>) {
        assert_eq!(fs::read(self.dir.join("source.ply")).unwrap(), SOURCE);
        assert_eq!(fs::read(self.dir.join("out.ply")).ok().as_deref(), expected);
        assert_eq!(
            fs::read_dir(&self.dir).unwrap().count(),
            1 + usize::from(expected.is_some())
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::new();
    for b in bytes {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

#[test]
fn pv8_five_frozen_vectors_with_real_files() {
    use FileState::{Failed, Published};
    use Readback::{NotRequested, Passed};
    // Keep JSON lines separate from the single-threaded test harness prefix.
    println!();
    let mut count = 0;
    for line in PLAN.lines().filter(|s| s.contains("\"id\":\"PV8.")) {
        count += 1;
        let case = line
            .split_once("PV8.")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        assert!(line.contains(&format!("\"source\":\"{}\"", hex(SOURCE))));
        let f = Fixture::new();
        let pinned = f.store.snapshot();
        assert_eq!(pinned.tx_id().unwrap().to_string(), "t9");
        assert_eq!(pinned.state().rev(), 9);
        assert_eq!(
            pinned
                .state()
                .metadata(pinned.state().objects().resolve("g1").unwrap())
                .unwrap()
                .rev,
            7
        );
        let mut staged = None;
        let mut reopened = None;
        let mut lost = SOURCE.to_vec();
        lost[SOURCE.len() - 70] = 0;
        let receipt = run(
            &f.store,
            f.at,
            Format::MeshPly,
            &f.dir,
            Path::new("out.ply"),
            |phase, path| match (case, phase) {
                ("disk_full", Phase::Write) => Err(ErrorKind::StorageFull.into()),
                ("truncate", Phase::StagedRead) => OpenOptions::new()
                    .write(true)
                    .open(path)?
                    .set_len(SOURCE.len() as u64 - 1),
                ("attribute_loss", Phase::Reopen) => fs::write(path, &lost),
                ("reopen", Phase::Reopen) => Err(ErrorKind::PermissionDenied.into()),
                _ => Ok(()),
            },
            |phase, bytes| match phase {
                Phase::StagedRead => staged = Some(bytes.to_vec()),
                Phase::Reopen => reopened = Some(bytes.to_vec()),
                _ => unreachable!(),
            },
        );
        let (file, first, last, error) = match case {
            "success" => (Published, Passed, Passed, None),
            "disk_full" => (
                Failed,
                NotRequested,
                NotRequested,
                Some((Phase::Write, Cause::Io(ErrorKind::StorageFull))),
            ),
            "truncate" => (
                Failed,
                Readback::Failed,
                NotRequested,
                Some((Phase::StagedRead, Cause::Mismatch("length"))),
            ),
            "attribute_loss" => (
                Published,
                Passed,
                Readback::Failed,
                Some((Phase::Reopen, Cause::Mismatch("RGB"))),
            ),
            "reopen" => (
                Published,
                Passed,
                Readback::Failed,
                Some((Phase::Reopen, Cause::Io(ErrorKind::PermissionDenied))),
            ),
            _ => panic!("unexpected case {case}"),
        };
        assert_eq!(receipt.at, f.at);
        assert_eq!(
            (receipt.file, receipt.staged_readback, receipt.readback),
            (file, first, last),
            "{receipt:?}"
        );
        assert_eq!(receipt.error, error);
        assert_eq!(receipt.cleanup_error, None);
        assert_eq!(receipt.directory_sync_error, None);
        if let Some(code) = receipt.code() {
            assert!(line.contains(&format!("\"error\":{{\"code\":\"{code}\",\"step\":1}}")));
        }
        let published = (file == Published).then_some(if case == "attribute_loss" {
            lost.as_slice()
        } else {
            SOURCE
        });
        f.assert_files(published);
        assert_eq!(
            staged.as_deref(),
            (first != NotRequested).then_some(if case == "truncate" {
                &SOURCE[..SOURCE.len() - 1]
            } else {
                SOURCE
            })
        );
        assert_eq!(
            reopened.as_deref(),
            if case == "reopen" { None } else { published }
        );
        assert!(Arc::ptr_eq(&pinned, &f.store.snapshot()));
        // Only the host session, camera and selection are fixture constants.
        // The judge checks this exact record against the frozen transition.
        let root = f.store.snapshot();
        let state = root.state();
        let revision = |id: &str| {
            state
                .metadata(state.objects().resolve(id).unwrap())
                .unwrap()
                .rev
        };
        let bytes =
            |value: Option<&[u8]>| value.map_or("null".into(), |b| format!(r#""{}""#, hex(b)));
        let status = |r| match r {
            Passed => "passed",
            NotRequested => "not_requested",
            Readback::Failed => "failed",
        };
        let file = if receipt.file == Published {
            "published"
        } else {
            "failed"
        };
        let error = receipt.code().map_or(String::new(), |code| {
            format!(r#","error":{{"code":"{code}","step":1}}"#)
        });
        let result = format!(
            r#"{{"scene":"unchanged","changed":0,"at":{{"m1":{}}},"file":"{file}","staged_readback":"{}","readback":"{}"{error}}}"#,
            receipt.at.rev,
            status(receipt.staged_readback),
            status(receipt.readback)
        );
        let after = format!(
            r#"{{"session":"u1","base_rev":{},"rev":{{"m1":{},"g1":{}}},"camera":"c1","view_rev":1,"user_selection":"s9","history":["{}"]}}"#,
            state.rev(),
            revision("m1"),
            revision("g1"),
            root.tx_id().unwrap()
        );
        let record = format!(
            r#"{{"id":"PV8.{case}","result":{result},"evidence":{{"after":{after},"source":"{}","staged":{},"published":{},"reopened":{},"edits":[],"source_category":"controlled_test_process"}}}}"#,
            hex(&fs::read(f.dir.join("source.ply")).unwrap()),
            bytes(staged.as_deref()),
            bytes(fs::read(f.dir.join("out.ply")).ok().as_deref()),
            bytes(reopened.as_deref())
        );
        println!("{record}");
        if let Ok(path) = std::env::var("ENERGON_H1_PV8_EVIDENCE") {
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap();
            writeln!(file, "{record}").unwrap();
        }
    }
    assert_eq!(count, 5);
}

#[test]
fn partial_write_sync_and_staged_read_errors_clean_up() {
    for fault in [Phase::Write, Phase::Sync, Phase::StagedRead] {
        let f = Fixture::new();
        let report = f.export(|phase, path| {
            if phase == fault {
                if phase == Phase::Write {
                    fs::write(path, &SOURCE[..12])?;
                }
                return Err(ErrorKind::StorageFull.into());
            }
            Ok(())
        });
        let expected = if fault == Phase::Write {
            Phase::PartialWrite
        } else {
            fault
        };
        assert_eq!(
            report.error,
            Some((expected, Cause::Io(ErrorKind::StorageFull)))
        );
        assert_eq!(
            report.staged_readback,
            if fault == Phase::StagedRead {
                Readback::Failed
            } else {
                Readback::NotRequested
            }
        );
        assert_eq!(report.readback, Readback::NotRequested);
        assert_eq!(report.file, FileState::Failed);
        f.assert_files(None);
    }
}

#[test]
fn real_commit_between_verification_and_link_invalidates_only_its_object() {
    for same in [true, false] {
        let f = Fixture::new();
        let report = f.export(|phase, _| {
            if phase == Phase::Publish {
                let id = if same {
                    f.at.object
                } else {
                    f.store.snapshot().state().objects().resolve("g1").unwrap()
                };
                let mut tx = f
                    .store
                    .begin(OPTIONS, &[Step::On(id, if same { 4 } else { 7 })])
                    .unwrap();
                tx.step(|e| {
                    if same {
                        e.write(Field::Position(Axis::X), 0, 2.)
                    } else {
                        e.rename("other");
                        Ok(())
                    }
                })
                .unwrap();
                tx.commit().unwrap();
            }
            Ok(())
        });
        assert_eq!(report.staged_readback, Readback::Passed);
        assert_eq!(f.store.snapshot().state().rev(), 10);
        if same {
            assert_eq!(report.error, Some((Phase::Publish, Cause::StaleRev)));
            assert_eq!(report.readback, Readback::NotRequested);
            assert_eq!(
                f.export(|_, _| unreachable!()).error,
                Some((Phase::Pin, Cause::StaleRev))
            );
            f.assert_files(None);
        } else {
            assert_eq!(report.code(), None);
            f.assert_files(Some(SOURCE));
        }
    }
}

#[test]
fn late_destination_wins_and_private_stage_is_removed() {
    let f = Fixture::new();
    let report = f.export(|phase, path| {
        match phase {
            Phase::Write => {
                assert_eq!(path.metadata()?.mode() & 0o777, 0o600);
                assert_eq!(path.parent().unwrap().metadata()?.mode() & 0o777, 0o700);
                assert_eq!(path.metadata()?.dev(), f.dir.metadata()?.dev());
            }
            Phase::Publish => fs::write(path, b"winner")?,
            _ => {}
        }
        Ok(())
    });
    assert_eq!(
        report.error,
        Some((Phase::Publish, Cause::Io(ErrorKind::AlreadyExists)))
    );
    f.assert_files(Some(b"winner"));
}

#[test]
fn directory_sync_and_cleanup_failures_do_not_erase_publication_or_first_error() {
    for reopen in [true, false] {
        let f = Fixture::new();
        let report = f.export(|phase, path| match phase {
            Phase::Sync => fs::write(path.parent().unwrap().join("unowned"), b"keep"),
            Phase::Reopen if reopen => Err(ErrorKind::PermissionDenied.into()),
            Phase::DirectorySync => Err(ErrorKind::StorageFull.into()),
            _ => Ok(()),
        });
        assert_eq!(report.file, FileState::Published);
        assert_eq!(report.code(), Some("io_failed"));
        assert_eq!(
            report.error,
            reopen.then_some((Phase::Reopen, Cause::Io(ErrorKind::PermissionDenied)))
        );
        assert_eq!(
            report.readback,
            if reopen {
                Readback::Failed
            } else {
                Readback::Passed
            }
        );
        assert_eq!(report.directory_sync_error, Some(ErrorKind::StorageFull));
        let (dir, kind) = report.cleanup_error.unwrap();
        assert_eq!(kind, ErrorKind::DirectoryNotEmpty);
        assert_eq!(fs::read(dir.join("unowned")).unwrap(), b"keep");
        assert!(!dir.join("payload").exists());
        assert_eq!(fs::read(f.dir.join("out.ply")).unwrap(), SOURCE);
    }
}

#[test]
fn verify_rejects_replaced_target_and_even_sub_tolerance_byte_changes() {
    for replacement in [true, false] {
        let f = Fixture::new();
        let report = f.export(|phase, path| {
            if phase == Phase::Reopen {
                if replacement {
                    fs::remove_file(path)?;
                    fs::write(path, SOURCE)?;
                } else {
                    // One bit of a normal. Within 0.1 degrees but no longer the
                    // verified representation. Do not allow a silent rewrite.
                    let mut bytes = SOURCE.to_vec();
                    bytes[SOURCE.len() - 74] ^= 1;
                    fs::write(path, bytes)?;
                }
            }
            Ok(())
        });
        let reason = if replacement {
            "directory entry"
        } else {
            "encoded bytes"
        };
        assert_eq!(report.error, Some((Phase::Reopen, Cause::Mismatch(reason))));
        assert_eq!(report.file, FileState::Published);
        assert_eq!(report.readback, Readback::Failed);
        assert_eq!(fs::read(f.dir.join("source.ply")).unwrap(), SOURCE);
        assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 2);
    }
}
