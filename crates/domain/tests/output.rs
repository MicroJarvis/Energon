#![cfg(unix)]

use energon_core::{
    Column, PAGE_BYTES,
    transaction::{Metadata, Options, Step},
};
use energon_domain::{
    Axis, AxisConvention, Field, FrameMetadata, GaussianColumns, GaussianPlyDocument,
    GaussianPlyImportOptions, Gaussians, LengthUnit, Mat3, Mat4, Mesh, Object, Scene, SceneStore,
    SignedAxis, SourceTransform,
    output::{At, Cause, FileState, Format, Phase, Readback, Receipt, publish},
    read_gaussian_ply_bytes, read_mesh_obj_bytes, read_mesh_ply_bytes, write_gaussian_ply_bytes,
    write_gaussian_ply_document_bytes,
};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::{Arc, Barrier},
    thread,
};

const TRI: &[u8] = include_bytes!("../../../benchmarks/m0/negative/unknown_units.ply");

struct Case {
    dir: PathBuf,
    store: SceneStore,
    at: At,
}

impl Case {
    fn new(asset: Object<Mesh, Gaussians>) -> Self {
        let mut scene = Scene::default();
        let object = scene.insert(asset).unwrap();
        let store = SceneStore::new(scene, 10, usize::MAX, |id| Metadata {
            name: id.to_owned(),
            rev: 7,
        })
        .unwrap();
        let dir = std::env::temp_dir().join(format!(
            "c5-publish-{}-{}",
            std::process::id(),
            object.generation()
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self {
            dir,
            store,
            at: At { object, rev: 7 },
        }
    }

    fn edit(&mut self, gaussian: bool) {
        let mut batch = self
            .store
            .begin(
                Options {
                    if_rev: None,
                    reserve_bytes: 0,
                    budget_bytes: 3 * PAGE_BYTES,
                },
                &[Step::On(self.at.object, self.at.rev)],
            )
            .unwrap();
        batch
            .step(|editor| {
                if gaussian {
                    editor.delete_splat(1)?;
                    editor.write(Field::OpacityLogit, 2, -2.)?;
                }
                editor.write(Field::Position(Axis::X), 0, 0.25)
            })
            .unwrap();
        batch.commit().unwrap();
        self.at.rev += 1;
    }

    fn export(&self, format: Format<'_>, name: &str) -> Receipt {
        publish(&self.store, self.at, format, &self.dir, Path::new(name))
    }

    fn output(&self, format: Format<'_>, name: &str) -> Vec<u8> {
        let before = self.store.snapshot();
        let report = self.export(format, name);
        assert_eq!(report.at, self.at);
        assert_eq!(report.code(), None, "{report:?}");
        assert_eq!(report.file, FileState::Published);
        assert_eq!(report.staged_readback, Readback::Passed);
        assert_eq!(report.readback, Readback::Passed);
        assert!(Arc::ptr_eq(&before, &self.store.snapshot()));
        assert_eq!(fs::read_dir(&self.dir).unwrap().count(), 1);
        fs::read(self.dir.join(name)).unwrap()
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn frame() -> SourceTransform {
    SourceTransform::from_convention(
        AxisConvention::Z_UP_RH,
        LengthUnit::Centimeter,
        [1., 0., 0.],
    )
    .unwrap()
    .with_origin_shift([1., 0., 0.])
    .unwrap()
}

#[test]
fn mesh_ply_committed_vertex_is_restored_to_source_centimeters() {
    let mesh = read_mesh_ply_bytes(TRI, &frame()).unwrap();
    let mut case = Case::new(Object::Mesh(mesh));
    case.edit(false);
    let bytes = case.output(Format::MeshPly, "mesh.ply");
    let local = read_mesh_ply_bytes(&bytes, &SourceTransform::identity()).unwrap();
    assert_eq!(local.position(0), Ok([25., 0., 0.]));
    assert_eq!(local.vertex_rgb(0), Ok(Some([12, 34, 56])));
    assert_eq!(local.triangle(0), Ok([0, 1, 2]));
    assert_eq!(local.vertex_normal(0), Ok(Some([0., 0., 1.])));
}

#[test]
fn obj_preserves_group_normal_and_split_uv_in_the_edited_snapshot() {
    let input = b"v 0 0 0\nv 100 0 0\nv 0 100 0\nvt 0 0\nvt 1 0\nvt 0 1\nvn 0 0 1\ng a\nf 1/1/1 2/2/1 3/3/1\ng b\nf 1/1/1 3/3/1 2/2/1\n";
    let mut mesh = read_mesh_obj_bytes(input, &frame()).unwrap();
    mesh.set_corner_uv(0, 3, [0.5, 0.25]).unwrap();
    mesh.set_corner_normal(3, [1., 0., 0.]).unwrap();
    let mut case = Case::new(Object::Mesh(mesh));
    case.edit(false);
    let wrong = case.export(Format::MeshPly, "lossy.ply");
    assert!(matches!(
        wrong.error,
        Some((Phase::Encode, Cause::Unsupported(_)))
    ));
    let bytes = case.output(Format::MeshObj, "out.obj");
    let result = read_mesh_obj_bytes(&bytes, &frame()).unwrap();
    assert_eq!(result.position(0), Ok([0.25, 0., 0.]));
    assert_eq!(result.obj_names(1).unwrap().unwrap().groups.as_ref(), "b");
    assert_eq!(result.corner_normal(0), Ok(Some([0., 1., 0.])));
    assert_eq!(result.corner_normal(3), Ok(Some([1., 0., 0.])));
    assert_ne!(
        result.obj_corner_indices(0).unwrap().1,
        result.obj_corner_indices(3).unwrap().1
    );
    assert_eq!(result.corner_uv(0, 3), Ok([0.5, 0.25]));
    assert_ne!(result.obj_corner_indices(0), result.obj_corner_indices(3));
}

fn splats(x: [f32; 3], degree: u8, rest: usize) -> Gaussians {
    let col = |x| Column::filled(3, x);
    Gaussians::new(
        degree,
        GaussianColumns {
            centers: [Column::from_slice(&x), col(0.), col(0.)],
            log_scales: [col(-2.), col(-1.), col(0.)],
            rotations_wxyz: [col(1.), col(0.), col(0.), col(0.)],
            opacity_logits: col(0.5),
            sh_dc: [col(0.), col(0.25), col(0.5)],
            sh_rest: (0..rest).map(|i| col(i as f32 / 64.)).collect(),
        },
    )
    .unwrap()
}

fn import_splats(tx: &SourceTransform, x: [f32; 3]) -> GaussianPlyDocument {
    let bytes = write_gaussian_ply_bytes(
        &splats(x, 0, 0),
        &SourceTransform::identity(),
        &Default::default(),
    )
    .unwrap();
    let options = GaussianPlyImportOptions::default().with_frame(FrameMetadata {
        unit: Some(tx.unit()),
        source_up: Some(tx.source_up()),
        source_to_canonical: Some(tx.source_to_canonical()),
        canonical_to_source: Some(tx.canonical_to_source()),
        origin_shift: tx.origin_shift(),
    });
    read_gaussian_ply_bytes(&bytes, &options).unwrap()
}

#[test]
fn gaussian_sh0_and_sh3_use_the_import_frame_with_current_values_and_deletions() {
    for (degree, rest) in [(0, 0), (3, 45)] {
        let g = splats([0., 1., 2.], degree, rest);
        let input = write_gaussian_ply_bytes(&g, &frame(), &Default::default()).unwrap();
        let import = || read_gaussian_ply_bytes(&input, &Default::default()).unwrap();
        let doc = import();
        let mut case = Case::new(Object::Gaussians(doc.gaussians.clone()));
        case.edit(true);
        let wrong = case.export(Format::GaussianPly(&import()), "other.ply");
        assert_eq!(wrong.error, Some((Phase::Encode, Cause::BadArgs)));
        let bytes = case.output(Format::GaussianPly(&doc), "g.ply");
        let output = read_gaussian_ply_bytes(&bytes, &Default::default()).unwrap();
        assert_eq!(output.source_transform(), Some(&frame()));
        assert_eq!(output.active_count().unwrap(), 2);
        assert_eq!(output.gaussians.sh_degree(), degree);
        assert_eq!(output.gaussians.center(0), Ok([0.25, 0., 0.]));
        assert_eq!(output.gaussians.center(1), Ok([2., 0., 0.]));
        assert_eq!(output.gaussians.opacity_logit(1), Ok(-2.));
        assert_eq!(doc.gaussians.opacity_logit(2), Ok(0.5));
        assert_eq!(doc.active_count().unwrap(), 3);
        if degree == 3 {
            assert!((output.gaussians.sh_rest(1, 44).unwrap() - 44. / 64.).abs() < 1e-5);
        }
    }
}

fn triangle() -> Case {
    Case::new(Object::Mesh(
        read_mesh_ply_bytes(TRI, &SourceTransform::identity()).unwrap(),
    ))
}

#[test]
fn one_winner_even_with_concurrent_publishers() {
    let case = triangle();
    let barrier = Barrier::new(2);
    let race = || {
        barrier.wait();
        case.export(Format::MeshPly, "same.ply")
    };
    let results = thread::scope(|scope| {
        let other = scope.spawn(race);
        [race(), other.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|r| r.code().is_none()).count(), 1);
    let loser = results
        .iter()
        .find(|r| r.file == FileState::Failed)
        .unwrap();
    assert_eq!(
        loser.error,
        Some((Phase::Publish, Cause::Io(ErrorKind::AlreadyExists)))
    );
    assert_eq!(fs::read_dir(&case.dir).unwrap().count(), 1);
    assert_eq!(fs::read(case.dir.join("same.ply")).unwrap(), TRI);
}

#[test]
fn source_aliases_and_paths_outside_authorized_directory_are_refused() {
    let case = triangle();
    let source = case.dir.join("source.ply");
    fs::write(&source, b"original").unwrap();
    symlink(&source, case.dir.join("alias")).unwrap();
    symlink("absent", case.dir.join("dangling")).unwrap();
    fs::hard_link(&source, case.dir.join("hard")).unwrap();
    for name in ["source.ply", "alias", "hard", "dangling"] {
        let report = case.export(Format::MeshPly, name);
        assert_eq!(
            report.error,
            Some((Phase::Publish, Cause::Io(ErrorKind::AlreadyExists)))
        );
        assert_eq!(report.readback, Readback::NotRequested);
    }
    for name in ["", ".", "..", "../out.ply", "sub/out.ply", "/out.ply"] {
        assert_eq!(case.export(Format::MeshPly, name).code(), Some("bad_args"));
    }
    fs::set_permissions(&case.dir, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(
        case.export(Format::MeshPly, "out.ply").code(),
        Some("bad_args")
    );
    assert_eq!(fs::read_dir(&case.dir).unwrap().count(), 4);
    assert_eq!(fs::read(source).unwrap(), b"original");
}

#[test]
fn gaussian_extra_scalars_are_not_silently_dropped() {
    // C4 accepts extra scalar properties but does not store their values.
    let bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 0\n\
property float x\nproperty float y\nproperty float z\nproperty float f_dc_0\n\
property float f_dc_1\nproperty float f_dc_2\nproperty float opacity\n\
property float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
property uchar label\nend_header\n";
    let options = energon_domain::GaussianPlyImportOptions::default()
        .with_frame(energon_domain::FrameMetadata::canonical_world());
    let mut doc = read_gaussian_ply_bytes(bytes, &options).unwrap();
    let case = Case::new(Object::Gaussians(doc.gaussians.clone()));
    let receipt = case.export(Format::GaussianPly(&doc), "lossy.ply");
    assert!(
        matches!(receipt.error,Some((Phase::Encode,Cause::Unsupported(message))) if message.contains("label"))
    );
    doc.header.elements[0].properties.pop();
    assert_eq!(
        case.export(Format::GaussianPly(&doc), "hidden.ply").error,
        Some((Phase::Encode, Cause::BadArgs))
    );
    assert!(write_gaussian_ply_document_bytes(&doc, &Default::default()).is_err());
    assert_eq!(fs::read_dir(&case.dir).unwrap().count(), 0);
}

#[test]
fn public_document_swaps_never_rebind_scene_rows_or_affine_cache() {
    let shear = SourceTransform::from_matrix(
        Mat4::from_linear_translation(
            Mat3::from_cols([[1., 0.25, 0.], [0.25, 2., 0.], [0., 0., 1.]]),
            [0.; 3],
        ),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    for tx in [SourceTransform::identity(), shear] {
        let original = import_splats(&tx, [0., 1., 2.]);
        let mut case = Case::new(Object::Gaussians(original.gaussians.clone()));
        let mut foreign = import_splats(&frame(), [4., 5., 6.]);
        let mut frame_swap = original.clone();
        frame_swap.frame = foreign.frame.clone();
        frame_swap.source_transform = foreign.source_transform.clone();
        foreign.gaussians = original.gaussians.clone();
        // Even identical metadata and identical values belong to separate imports.
        let mut duplicate = import_splats(&tx, [0., 1., 2.]);
        duplicate.gaussians = original.gaussians.clone();
        let mut reverse = original.clone();
        reverse.gaussians = import_splats(&tx, [0., 1., 2.]).gaussians;
        for edited in [false, true] {
            if edited {
                case.edit(true);
            }
            let root = case.store.snapshot();
            for mixed in [&frame_swap, &foreign, &duplicate, &reverse] {
                let r = case.export(Format::GaussianPly(mixed), "mixed.ply");
                assert_eq!(r.error, Some((Phase::Encode, Cause::BadArgs)));
                assert_eq!(r.staged_readback, Readback::NotRequested);
                assert!(write_gaussian_ply_document_bytes(mixed, &Default::default()).is_err());
            }
            assert!(Arc::ptr_eq(&root, &case.store.snapshot()));
            assert_eq!(fs::read_dir(&case.dir).unwrap().count(), 0);
            let bytes = case.output(Format::GaussianPly(&original), "correct.ply");
            let output = read_gaussian_ply_bytes(&bytes, &Default::default()).unwrap();
            let expected = if edited { 0.25 } else { 0. };
            // The inverse shear rounds back to source f32.
            assert!((output.world_center(0).unwrap()[0] - expected).abs() <= 1e-8);
            fs::remove_file(case.dir.join("correct.ply")).unwrap();
        }
    }
}

#[test]
fn crop_before_insertion_preserves_source_centers_even_when_local_columns_collide() {
    let tx = frame().with_origin_shift([-0.99, 0., 0.]).unwrap();
    let original = import_splats(&tx, [0.000001, 0., -100.]);
    let mut cropped = original.clone();
    assert_eq!(cropped.gaussians.center(0), cropped.gaussians.center(1));
    assert!(cropped.world_center(0).unwrap()[0] > 1.);
    assert_eq!(cropped.crop_world_box([-1.; 3], [1.; 3]), Ok(1));
    let case = Case::new(Object::Gaussians(cropped.gaussians));
    assert!(case.store.snapshot().history().is_empty());
    let bytes = case.output(Format::GaussianPly(&original), "cropped.ply");
    let mut read = read_gaussian_ply_bytes(&bytes, &Default::default()).unwrap();
    assert_eq!(read.frame, original.frame);
    assert_eq!(read.active_count().unwrap(), 2);
    assert_eq!(read.crop_world_box([-1.; 3], [1.; 3]), Ok(0));
    for i in 0..2 {
        assert_eq!(read.world_center(i), original.world_center(i + 1));
    }
}

#[test]
fn import_survives_undo_redo_and_a_fresh_store_with_no_history() {
    let source = import_splats(&frame(), [0., 100., 200.]);
    let mut case = Case::new(Object::Gaussians(source.gaussians.clone()));
    let format = Format::GaussianPly(&source);
    case.edit(true);
    let edited = case.output(format, "edited.ply");
    fs::remove_file(case.dir.join("edited.ply")).unwrap();
    let undo = case.store.undo(case.store.snapshot().tx_id()).unwrap();
    assert_eq!(case.export(format, "stale.ply").code(), Some("stale_rev"));
    case.at.rev = undo.revisions[&case.at.object];
    let bytes = case.output(format, "undo.ply");
    assert_eq!(
        read_gaussian_ply_bytes(&bytes, &Default::default())
            .unwrap()
            .active_count()
            .unwrap(),
        3
    );
    fs::remove_file(case.dir.join("undo.ply")).unwrap();
    let redo = case.store.redo(Some(undo.tx_id)).unwrap();
    case.at.rev = redo.revisions[&case.at.object];
    assert_eq!(case.output(format, "redo.ply"), edited);

    let current = case
        .store
        .snapshot()
        .state()
        .objects()
        .get(case.at.object)
        .unwrap()
        .clone();
    drop(case);
    let fresh = Case::new(current);
    assert!(fresh.store.snapshot().history().is_empty());
    assert_eq!(fresh.output(format, "restored.ply"), edited);
}

#[test]
fn trailing_slashes_and_dots_cannot_hide_a_directory_symlink() {
    let case = triangle();
    let real = case.dir.join("real");
    fs::DirBuilder::new().mode(0o700).create(&real).unwrap();
    symlink("real", case.dir.join("alias")).unwrap();
    for spelling in ["alias", "alias/", "alias/.", "alias//", "alias/.//./"] {
        let r = publish(
            &case.store,
            case.at,
            Format::MeshPly,
            &case.dir.join(spelling),
            Path::new("out.ply"),
        );
        assert_eq!(r.error, Some((Phase::Create, Cause::BadArgs)), "{spelling}");
    }
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    let r = publish(
        &case.store,
        case.at,
        Format::MeshPly,
        &real.join("./"),
        Path::new("out.ply"),
    );
    assert_eq!(r.code(), None);
}

#[test]
fn modified_document_cannot_relax_world_precision_or_hide_lost_edits() {
    for start in [1e8_f32, 1e20] {
        let tx = SourceTransform::identity()
            .with_origin_shift([f64::from(start), 0., 0.])
            .unwrap();
        let mut doc = import_splats(&tx, [start, start + 8., start + 16.]);
        let mut case = Case::new(Object::Gaussians(doc.gaussians.clone()));
        case.edit(true); // The 0.25 m displacement cannot survive source f32.
        doc.gaussians.set_center(2, [1e12, 0., 0.]).unwrap();
        let r = case.export(Format::GaussianPly(&doc), "lossy.ply");
        assert_eq!(
            r.error,
            Some((Phase::StagedRead, Cause::Mismatch("center")))
        );
        assert_eq!(r.file, FileState::Failed);
        assert_eq!(r.readback, Readback::NotRequested);
        assert_eq!(fs::read_dir(&case.dir).unwrap().count(), 0);
    }
}

#[test]
fn render_uses_only_live_edited_corners_without_relaxing_export()
-> Result<(), Box<dyn std::error::Error>> {
    let obj = b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv -1 0 0\nvn 0 0 1\nf 1//1 2//1 3//1\nf 1//1 3//1 4//1\nf 1//1 4//1 5//1\n";
    let frame = SourceTransform::identity();
    let mut mesh = read_mesh_obj_bytes(obj, &frame)?;
    assert_eq!(mesh.delete_vertex(1), Ok(true));
    assert_eq!(mesh.delete_face(2), Ok(true));
    assert_eq!(mesh.set_position(0, [-0.5, 0., 0.]), Ok(()));
    let case = Case::new(Object::Mesh(mesh));
    let receipt = publish(
        &case.store,
        case.at,
        Format::MeshPly,
        &case.dir,
        Path::new("export.ply"),
    );
    assert_eq!(receipt.code(), Some("unsupported"));
    let receipt = publish(
        &case.store,
        case.at,
        Format::RenderMesh { shaded: true },
        &case.dir,
        Path::new("render.ply"),
    );
    assert_eq!(receipt.code(), None);
    assert_eq!(receipt.readback, Readback::Passed);
    let live = read_mesh_ply_bytes(&fs::read(case.dir.join("render.ply"))?, &frame)?;
    assert_eq!(live.faces().count(), Ok(1));
    assert_eq!(live.vertices().count(), Ok(3));
    assert_eq!(live.position(0), Ok([-0.5, 0., 0.]));
    assert_eq!(live.vertex_normal(2), Ok(Some([0., 0., 1.])));
    Ok(())
}

#[test]
fn ascii_and_binary_double_uv_color_have_identical_validated_geometry()
-> Result<(), Box<dyn std::error::Error>> {
    let frame = SourceTransform::identity();
    let h = "ply\nformat ascii 1.0\nelement vertex 3\nproperty double x\nproperty uchar blue\nproperty float texture_v\nproperty double y\nproperty uchar red\nproperty float texture_u\nproperty uchar green\nproperty double z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n";
    let rows = "0 3 0 0 1 0 2 0\n1 3 0 0 1 1 2 0\n0 3 1 1 1 0 2 0\n3 0 1 2\n";
    let ascii = format!("{h}{rows}");
    let mut binary = h.replace("ascii", "binary_little_endian").into_bytes();
    for (x, y) in [(0_f64, 0_f64), (1., 0.), (0., 1.)] {
        binary.extend(x.to_le_bytes());
        binary.push(3);
        binary.extend((y as f32).to_le_bytes());
        binary.extend(y.to_le_bytes());
        binary.push(1);
        binary.extend((x as f32).to_le_bytes());
        binary.push(2);
        binary.extend(0_f64.to_le_bytes());
    }
    binary.push(3);
    for i in 0_i32..3 {
        binary.extend(i.to_le_bytes());
    }
    for bytes in [ascii.as_bytes(), &binary] {
        let mesh = read_mesh_ply_bytes(bytes, &frame)?;
        assert_eq!(mesh.vertex_rgb(1), Ok(Some([1, 2, 3])));
        assert_eq!(mesh.position(2), Ok([0., 1., 0.]));
        assert_eq!(mesh.corner_uv(0, 1), Ok([1., 0.]));
        assert_eq!(mesh.corner_uv(0, 2), Ok([0., 1.]));
        let case = Case::new(Object::Mesh(mesh));
        let receipt = publish(
            &case.store,
            case.at,
            Format::RenderMesh { shaded: false },
            &case.dir,
            Path::new("mesh.ply"),
        );
        assert_eq!(receipt.readback, Readback::Passed);
    }
    binary.pop();
    assert!(read_mesh_ply_bytes(&binary, &frame).is_err());
    for bad in [
        ascii.replace("3 0 1 2", "3 0 1 -1"),
        ascii.replace("0 3 1", "0 3 NaN"),
        ascii.replace("texture_v", "u"),
        ascii.replace("0 3 0", "0 256 0"),
        format!("{ascii}0\n"),
    ] {
        assert!(read_mesh_ply_bytes(bad.as_bytes(), &frame).is_err());
    }
    Ok(())
}

#[test]
fn staged_import_accounts_for_undo_pages_and_refunds_aborts() -> Result<(), String> {
    let mesh = || {
        read_mesh_ply_bytes(TRI, &SourceTransform::identity())
            .map(Object::Mesh)
            .map_err(|e| e.to_string())
    };
    let mut case = Case::new(mesh()?);
    let before = case.store.spill_stats();
    let pinned = case.store.snapshot();
    {
        let provisional = case
            .store
            .stage_imports(vec![mesh()?])
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(provisional.names(), ["m2"]);
        assert_eq!(
            provisional.store().spill_stats().active_bytes,
            2 * before.active_bytes
        );
        assert!(pinned.state().objects().resolve("m2").is_err());
    }
    assert_eq!(case.store.spill_stats().active_bytes, before.active_bytes);
    assert_eq!(case.store.usage(), (before.active_bytes, 0));
    assert!(
        case.store
            .snapshot()
            .state()
            .objects()
            .resolve("m2")
            .is_err()
    );
    let append = case
        .store
        .stage_imports(vec![mesh()?])
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(append.names(), ["m3"]);
    append.finish().map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        case.store.spill_stats().active_bytes,
        2 * before.active_bytes
    );
    let mut limited = SceneStore::new(Scene::default(), 0, PAGE_BYTES, |id| Metadata {
        name: id.into(),
        rev: 1,
    })
    .map_err(|e| format!("{e:?}"))?;
    assert!(matches!(
        limited.stage_imports(vec![mesh()?]),
        Err(energon_domain::Fault::ResourceLimit)
    ));
    assert_eq!(limited.usage(), (0, 0));
    Ok(())
}

#[test]
fn publish_with_overwrite_reports_already_exists_and_replaces_atomically()
-> Result<(), Box<dyn std::error::Error>> {
    let frame = SourceTransform::identity();
    let mesh = read_mesh_ply_bytes(TRI, &frame)?;
    let case = Case::new(Object::Mesh(mesh));
    let target = case.dir.join("out.ply");
    fs::write(&target, b"sentinel")?;

    let blocked = energon_domain::output::publish_with_overwrite(
        &case.store,
        case.at,
        Format::MeshPly,
        &case.dir,
        Path::new("out.ply"),
        false,
    );
    assert_eq!(blocked.code(), Some("already_exists"));
    assert_eq!(blocked.file, FileState::Failed);
    assert_eq!(fs::read(&target)?, b"sentinel");

    let replaced = energon_domain::output::publish_with_overwrite(
        &case.store,
        case.at,
        Format::MeshPly,
        &case.dir,
        Path::new("out.ply"),
        true,
    );
    assert_eq!(replaced.code(), None);
    assert_eq!(replaced.file, FileState::Published);
    assert_eq!(replaced.staged_readback, Readback::Passed);
    assert_eq!(replaced.readback, Readback::Passed);
    let roundtrip = read_mesh_ply_bytes(&fs::read(&target)?, &frame)?;
    assert_eq!(roundtrip.faces().count(), Ok(1));
    Ok(())
}

#[test]
fn shaded_render_mesh_derives_normals_when_source_has_none()
-> Result<(), Box<dyn std::error::Error>> {
    let frame = SourceTransform::identity();
    let plain_ply = b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n";
    let mesh = read_mesh_ply_bytes(plain_ply, &frame)?;
    assert!(mesh.columns().vertex_normals.is_none());
    let case = Case::new(Object::Mesh(mesh));
    let receipt = publish(
        &case.store,
        case.at,
        Format::RenderMesh { shaded: true },
        &case.dir,
        Path::new("derived.ply"),
    );
    assert_eq!(receipt.code(), None);
    assert_eq!(receipt.readback, Readback::Passed);
    let live = read_mesh_ply_bytes(&fs::read(case.dir.join("derived.ply"))?, &frame)?;
    assert_eq!(live.faces().count(), Ok(1));
    assert!(live.columns().vertex_normals.is_some());
    assert!(live.vertex_normal(0).unwrap().is_some());
    Ok(())
}
