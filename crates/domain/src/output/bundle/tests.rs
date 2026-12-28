use super::*;
use crate::{
    Material, MaterialLibrary, MeshObjError, Metadata, ObjProblem, Object, Options, Scene,
    SourceTransform, Step, TextureRef,
    output::{At, Format, publish, run},
    read_mesh_obj_bytes, write_mesh_obj_bytes,
};
use energon_core::Column;
use std::{
    os::unix::fs::symlink,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

const INPUT: &str = "mtllib lib/a.mtl\n\
    v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\n\
    vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nvt 0.125 0.25\n\
    vn 0 0 1\nvn 0 1 2\no panel\ng front\ns 1\n\
    usemtl red\nf 1/1/1 2/2/1 3/3/1\n\
    usemtl blue\nf 1/5/2 3/3/2 4/4/2\n";
const LIB: &str = "newmtl red\nKa 0 0 0\nKd 1 0 0\nKs .2 .2 .2\nNs 42\nNi 1.5\nd .9\nillum 2\n\
    map_Kd img/r.png\nmap_Ks -s 1 2 -o -1 -clamp on img/b.png\nnewmtl blue\nKd 0 0 1\nmap_Kd img/b.png\n";
const RED: &[u8] = b"\x89PNG\x00\xff\n";
const BLUE: &[u8] = b"\x00\xff\x01\x02";

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "bundle-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }

    fn source() -> Self {
        let dir = Self::new();
        fs::create_dir_all(dir.0.join("lib/img")).unwrap();
        for (name, bytes) in [
            ("in.obj", INPUT.as_bytes()),
            ("lib/a.mtl", LIB.as_bytes()),
            ("lib/img/r.png", RED),
            ("lib/img/b.png", BLUE),
        ] {
            fs::write(dir.0.join(name), bytes).unwrap();
        }
        dir
    }

    fn load(&self) -> Result<(Mesh, ObjBundle), MeshObjError> {
        read_obj_bundle(&self.0.join("in.obj"), &SourceTransform::identity())
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn scene(mesh: Mesh) -> (SceneStore, At) {
    let mut scene = Scene::default();
    let object = scene.insert(Object::Mesh(mesh)).unwrap();
    let store = SceneStore::new(scene, 0, usize::MAX, |id| Metadata {
        name: id.into(),
        rev: 1,
    })
    .unwrap();
    (store, At { object, rev: 1 })
}

fn export(mesh: Mesh, bundle: &ObjBundle, dir: &Dir) -> Receipt {
    let (store, at) = scene(mesh);
    publish(
        &store,
        at,
        Format::ObjBundle(bundle),
        &dir.0,
        Path::new("out"),
    )
}

fn passed(receipt: Receipt) {
    assert_eq!(receipt.code(), None, "{receipt:?}");
    assert_eq!(receipt.file, FileState::Published);
    assert_eq!(receipt.staged_readback, Readback::Passed);
    assert_eq!(receipt.readback, Readback::Passed);
}

#[test]
fn relocated_after_deleting_both_roots_preserves_exact_geometry_bindings_and_bytes() {
    let src = Dir::source();
    let (mesh, bundle) = src.load().unwrap();
    let dst = Dir::new();
    passed(export(mesh.clone(), &bundle, &dst));
    let fresh = Dir::new();
    fs::rename(dst.0.join("out"), fresh.0.join("moved")).unwrap();
    let roots = [src.0.clone(), dst.0.clone()];
    drop((src, dst));
    assert!(roots.iter().all(|p| !p.exists()));
    let entry = fresh.0.join("moved/model.obj");
    assert_eq!(
        fs::read_to_string(&entry).unwrap(),
        INPUT.replace("lib/a.mtl", MTL)
    );
    let (live, reopened) = read_obj_bundle(&entry, &SourceTransform::identity()).unwrap();
    for i in 0..4 {
        assert_eq!(
            mesh.position(i).unwrap().map(f32::to_bits),
            live.position(i).unwrap().map(f32::to_bits)
        );
    }
    for f in 0..2 {
        assert_eq!(mesh.triangle(f), live.triangle(f));
        assert_eq!(mesh.obj_names(f), live.obj_names(f));
        assert_eq!(live.face_material(f), Ok(Some(f)));
    }
    for c in 0..6 {
        assert_eq!(mesh.obj_corner_indices(c), live.obj_corner_indices(c));
        assert_eq!(
            mesh.corner_uv(0, c).unwrap().map(f32::to_bits),
            live.corner_uv(0, c).unwrap().map(f32::to_bits)
        );
        assert_eq!(
            mesh.corner_normal(c).unwrap().unwrap().map(f32::to_bits),
            live.corner_normal(c).unwrap().unwrap().map(f32::to_bits)
        );
    }
    assert_eq!(mesh.materials(), live.materials());
    assert_eq!(
        reopened.material_bytes(),
        LIB.replace("img/", "textures/").as_bytes()
    );
    assert_eq!(
        reopened.textures().collect::<Vec<_>>(),
        [("textures/r.png", RED), ("textures/b.png", BLUE)]
    );
    passed(export(live, &reopened, &fresh));
    for file in [
        "model.obj",
        "materials.mtl",
        "textures/r.png",
        "textures/b.png",
    ] {
        assert_eq!(
            fs::read(fresh.0.join("moved").join(file)).unwrap(),
            fs::read(fresh.0.join("out").join(file)).unwrap()
        );
    }
}

#[test]
fn live_material_edits_and_uv_splits_survive_while_bare_obj_still_refuses_materials() {
    let src = Dir::source();
    let (mut mesh, bundle) = src.load().unwrap();
    assert!(read_mesh_obj_bytes(INPUT.as_bytes(), &SourceTransform::identity()).is_err());
    assert!(write_mesh_obj_bytes(&mesh).is_err());
    mesh.set_face_material(0, Some(1)).unwrap();
    mesh.set_corner_uv(0, 4, [0.75, 0.5]).unwrap();
    let dst = Dir::new();
    passed(export(mesh, &bundle, &dst));
    let (live, _) =
        read_obj_bundle(&dst.0.join("out/model.obj"), &SourceTransform::identity()).unwrap();
    assert_eq!(live.face_material(0), Ok(Some(1)));
    assert_eq!(live.corner_uv(0, 4), Ok([0.75, 0.5]));
    assert_eq!(live.corner_uv(0, 2), Ok([1., 1.]));
}

#[test]
fn reject_unbound_missing_indices_and_nonfinite_attributes() {
    for (from, to) in [
        ("usemtl red", "usemtl missing"),
        ("usemtl red", ""),
        ("1/1/1", "1/9/1"),
        ("1/1/1", "1/1/-3"),
        ("1/1/1", "1//1"),
        ("vn 0 0 1", "vn 0 NaN 1"),
        ("vt 1 1", "vt Inf 1"),
        ("v 0 1 0", "v 0 -inf 0"),
    ] {
        let src = Dir::source();
        fs::write(src.0.join("in.obj"), INPUT.replace(from, to)).unwrap();
        assert!(
            matches!(src.load(), Err(MeshObjError::Input { .. })),
            "{to}"
        );
    }
    for extra in [
        "Kd NaN 0 0",
        "Ks 1 1 inf",
        "Ns 1e999",
        "newmtl red",
        "map_Kd -bm inf img/r.png",
        "map_Kd -clamp yes img/r.png",
        "illum 1.5",
        "Kd .5 .5",
        "unhandled 0",
    ] {
        let src = Dir::source();
        fs::write(
            src.0.join("lib/a.mtl"),
            format!("{LIB}newmtl extra\n{extra}\n"),
        )
        .unwrap();
        assert!(src.load().is_err(), "{extra}");
    }
    let src = Dir::source();
    fs::write(
        src.0.join("in.obj"),
        "mtllib lib/a.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl red\nf 1 2 3\n",
    )
    .unwrap();
    assert!(matches!(src.load(), Err(MeshObjError::Unsupported(_))));
}

#[test]
fn reject_unsafe_paths_in_both_reference_levels_before_opening() {
    let src = Dir::source();
    for bad in [
        "",
        ".",
        "../x",
        "a/../x",
        "/tmp/file",
        "a//b",
        "a/",
        "./x",
        "C:/x",
        "a\\b",
        "x\0y",
        "x\ry",
        "x\ty",
        "-o NaN x",
        "-unknown x",
    ] {
        for (name, text, good) in [
            ("in.obj", INPUT, "lib/a.mtl"),
            ("lib/a.mtl", LIB, "img/r.png"),
        ] {
            fs::write(src.0.join(name), text.replace(good, bad)).unwrap();
            assert!(
                matches!(src.load(), Err(MeshObjError::Input { .. })),
                "{name} {bad:?}"
            );
            fs::write(src.0.join(name), text).unwrap();
        }
    }
}

#[test]
fn reject_resource_aliases_links_and_same_leaf_even_for_identical_bytes() {
    let src = Dir::source();
    for name in ["r.png", "R.png"] {
        fs::write(src.0.join("lib").join(name), RED).unwrap();
        fs::write(src.0.join("lib/a.mtl"), LIB.replace("img/b.png", name)).unwrap();
        assert!(matches!(
            src.load(),
            Err(MeshObjError::Input {
                problem: ObjProblem::InvalidRecord("texture filename collision"),
                ..
            })
        ));
    }
    let outside = Dir::source();
    fs::write(src.0.join("lib/a.mtl"), LIB).unwrap();
    for file in ["lib/img/r.png", "lib/img", "lib/a.mtl"] {
        let path = src.0.join(file);
        fs::rename(&path, src.0.join("backup")).unwrap();
        symlink(outside.0.join(file), &path).unwrap();
        assert!(matches!(src.load(), Err(MeshObjError::Unsupported(_))));
        fs::remove_file(&path).unwrap();
        fs::rename(src.0.join("backup"), path).unwrap();
    }
}

#[test]
fn missing_replaced_or_unreadable_texture_fails_before_stage() {
    let src = Dir::source();
    let (mesh, bundle) = src.load().unwrap();
    let dst = Dir::new();
    let path = src.0.join("lib/img/b.png");
    fs::remove_file(&path).unwrap();
    assert!(matches!(src.load(), Err(MeshObjError::Io(_))));
    for case in 0..3 {
        if case == 1 {
            fs::write(&path, [0; 4]).unwrap();
        } else if case == 2 {
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
        }
        let receipt = export(mesh.clone(), &bundle, &dst);
        assert!(matches!(receipt.error, Some((Phase::Encode, _))));
        assert_eq!(fs::read_dir(&dst.0).unwrap().count(), 0);
    }
}

#[test]
fn i1_library_rejects_injection_mismatched_sidecars_and_unassigned_faces() {
    let src = Dir::source();
    let (mut mesh, old) = src.load().unwrap();
    let dst = Dir::new();
    let bind = |mesh: &mut Mesh, name: &str, path: &str| {
        mesh.bind_materials(
            MaterialLibrary {
                textures: vec![path.into()],
                materials: vec![Material {
                    name: Some(name.into()),
                    base_color: Some(TextureRef {
                        texture: 0,
                        uv_set: 0,
                    }),
                }],
            },
            Column::from_slice(&[0, 0]),
        )
        .unwrap();
    };
    let file = "lib/img/r.png";
    for (name, path) in [
        ("red\nusemtl b", file),
        ("red#bad", file),
        ("a", "x\nmap_d evil"),
        ("a", "/tmp/r"),
        ("a", "../r"),
        ("a", "x\ty"),
    ] {
        bind(&mut mesh, name, path);
        assert!(matches!(
            ObjBundle::from_materials(&mesh, &src.0),
            Err(MeshObjError::Input { .. })
        ));
    }
    bind(&mut mesh, "color", file);
    let bundle = ObjBundle::from_materials(&mesh, &src.0).unwrap();
    assert!(matches!(
        export(mesh.clone(), &old, &dst).error,
        Some((Phase::Encode, _))
    ));
    mesh.set_face_material(0, None).unwrap();
    assert!(matches!(
        export(mesh.clone(), &bundle, &dst).error,
        Some((Phase::Encode, _))
    ));
    assert_eq!(fs::read_dir(&dst.0).unwrap().count(), 0);
    mesh.set_face_material(0, Some(0)).unwrap();
    passed(export(mesh, &bundle, &dst));
    assert_eq!(
        fs::read_to_string(dst.0.join("out/materials.mtl")).unwrap(),
        "newmtl color\nmap_Kd textures/r.png\n"
    );
}

#[test]
fn failure_at_each_resource_readback_or_publish_leaves_old_file_directory_or_absence_intact() {
    let src = Dir::source();
    let (mesh, bundle) = src.load().unwrap();
    let (store, at) = scene(mesh);
    for old in ["absent", "file", "directory"] {
        let dir = Dir::new();
        let target = dir.0.join("out");
        if old == "file" {
            fs::write(&target, b"previous").unwrap();
        } else if old == "directory" {
            fs::create_dir(&target).unwrap();
            fs::write(target.join("keep"), b"previous").unwrap();
        }
        let check = || match old {
            "file" => assert_eq!(fs::read(&target).unwrap(), b"previous"),
            "directory" => {
                assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
                assert_eq!(fs::read(target.join("keep")).unwrap(), b"previous");
            }
            _ => assert!(!target.exists()),
        };
        for (fault, suffix) in [
            (Phase::Write, OBJ),
            (Phase::Write, MTL),
            (Phase::Write, "r.png"),
            (Phase::Write, "b.png"),
            (Phase::Sync, "b.png"),
            (Phase::StagedRead, ""),
            (Phase::Publish, ""),
        ] {
            let mut hit = false;
            let r = run(
                &store,
                at,
                Format::ObjBundle(&bundle),
                &dir.0,
                Path::new("out"),
                |phase, path| {
                    check();
                    if phase == fault && (suffix.is_empty() || path.ends_with(suffix)) {
                        hit = true;
                        if fault == Phase::Write {
                            fs::write(path, b"partial")?;
                        }
                        return Err(ErrorKind::StorageFull.into());
                    }
                    Ok(())
                },
                |_, _| {},
            );
            assert!(hit);
            assert_eq!(
                r.error,
                Some((
                    if fault == Phase::Write {
                        Phase::PartialWrite
                    } else {
                        fault
                    },
                    Cause::Io(ErrorKind::StorageFull)
                ))
            );
            assert_eq!(r.file, FileState::Failed);
            assert_eq!(r.cleanup_error, None);
            check();
            assert_eq!(
                fs::read_dir(&dir.0).unwrap().count(),
                usize::from(old != "absent")
            );
        }
        if old != "absent" {
            let r = publish(
                &store,
                at,
                Format::ObjBundle(&bundle),
                &dir.0,
                Path::new("out"),
            );
            assert_eq!(
                r.error,
                Some((Phase::Publish, Cause::Io(ErrorKind::AlreadyExists)))
            );
            check();
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        }
    }
}

#[test]
fn staged_byte_tampering_and_surplus_entries_cannot_publish() {
    let src = Dir::source();
    let (mesh, bundle) = src.load().unwrap();
    let (store, at) = scene(mesh);
    let dir = Dir::new();
    for name in [OBJ, MTL, "textures/r.png", "textures/b.png", "extra"] {
        let r = run(
            &store,
            at,
            Format::ObjBundle(&bundle),
            &dir.0,
            Path::new("out"),
            |phase, path| {
                if phase == Phase::StagedRead {
                    let file = path.join(name);
                    let mut bytes = if name == "extra" {
                        vec![0]
                    } else {
                        fs::read(&file)?
                    };
                    bytes[0] ^= 1;
                    fs::write(file, bytes)?;
                }
                Ok(())
            },
            |_, _| {},
        );
        assert!(matches!(
            r.error,
            Some((Phase::StagedRead, Cause::Mismatch(_)))
        ));
        assert_eq!(r.staged_readback, Readback::Failed);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
    }
}

#[test]
fn empty_target_dangling_link_and_revision_change_at_publish_are_rejected() {
    use std::os::unix::fs::MetadataExt;
    let src = Dir::source();
    let (mesh, bundle) = src.load().unwrap();
    let (store, at) = scene(mesh);
    let dir = Dir::new();
    let target = dir.0.join("out");
    fs::create_dir(&target).unwrap();
    for i in 0..2 {
        let ino = target.symlink_metadata().unwrap().ino();
        let r = publish(
            &store,
            at,
            Format::ObjBundle(&bundle),
            &dir.0,
            Path::new("out"),
        );
        assert_eq!(
            r.error,
            Some((Phase::Publish, Cause::Io(ErrorKind::AlreadyExists)))
        );
        assert_eq!(ino, target.symlink_metadata().unwrap().ino());
        if i == 0 {
            fs::remove_dir(&target).unwrap();
            symlink("missing", &target).unwrap();
        } else {
            fs::remove_file(&target).unwrap();
        }
    }
    let r = run(
        &store,
        at,
        Format::ObjBundle(&bundle),
        &dir.0,
        Path::new("out"),
        |phase, _| {
            if phase == Phase::Publish {
                let mut tx = store
                    .begin(
                        Options {
                            if_rev: None,
                            reserve_bytes: 0,
                            budget_bytes: usize::MAX,
                        },
                        &[Step::On(at.object, 1)],
                    )
                    .unwrap();
                tx.step(|e| {
                    e.rename("new");
                    Ok(())
                })
                .unwrap();
                tx.commit().unwrap();
            }
            Ok(())
        },
        |_, _| {},
    );
    assert_eq!(r.error, Some((Phase::Publish, Cause::StaleRev)));
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}
