//! M2-U3 X01 witness. This example is deliberately small, but it drives the
//! production proxy binding, weighted deformation, Gaussian pose update and
//! SH1-SH3 rotation before writing a fresh dual asset pair.
use energon_domain::{
    FrameMetadata, GaussianPlyExportOptions, GaussianPlyImportOptions, Mat3, Metadata, Object,
    Options, PlyShPolicy, Scene, SceneStore, SourceTransform,
    deform::{Affine, Field},
    proxy::{self, Driver, Registration},
    read_gaussian_ply_path, read_mesh_ply_bytes,
    weight_field::{Constraints, Mode},
    write_gaussian_ply_path, write_mesh_ply_bytes,
};
use std::{env, fs, path::PathBuf};

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("m2_u3_x01_driver: {message}");
    std::process::exit(1);
}

fn main() {
    let mut args = env::args_os().skip(1);
    let input_mesh = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| fail("missing input mesh"));
    let input_gs = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| fail("missing input gaussian"));
    let output_mesh = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| fail("missing output mesh"));
    let output_gs = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| fail("missing output gaussian"));
    if args.next().is_some() {
        fail("unexpected argument");
    }

    let mesh_bytes = fs::read(&input_mesh).unwrap_or_else(|e| fail(format!("mesh read: {e}")));
    let mesh = read_mesh_ply_bytes(&mesh_bytes, &SourceTransform::identity())
        .unwrap_or_else(|e| fail(format!("mesh decode: {e:?}")));
    let doc = read_gaussian_ply_path(
        &input_gs,
        &GaussianPlyImportOptions::default()
            .with_frame(FrameMetadata::canonical_world())
            .with_sh_policy(PlyShPolicy::CompleteSh0ToSh3),
    )
    .unwrap_or_else(|e| fail(format!("gaussian decode: {e:?}")));
    let gs = doc.gaussians.clone();

    let mut scene = Scene::default();
    let mesh_id = scene
        .insert(Object::Mesh(mesh))
        .unwrap_or_else(|e| fail(format!("mesh insert: {e:?}")));
    let gs_id = scene
        .insert(Object::Gaussians(gs))
        .unwrap_or_else(|e| fail(format!("gaussian insert: {e:?}")));
    let store = SceneStore::new(scene, 1, usize::MAX, |id| Metadata {
        name: id.into(),
        rev: 1,
    })
    .unwrap_or_else(|e| fail(format!("store: {e:?}")));
    let root = store.snapshot();
    let registration = Registration {
        mesh: mesh_id,
        mesh_rev: 1,
        gs: gs_id,
        gs_rev: 1,
        max_distance_m: 0.3,
    };
    let binding = proxy::bind(&root, registration).unwrap_or_else(|e| fail(format!("bind: {e:?}")));

    // Rotate only the handle region around its lower edge. The N1 controls
    // are the final four handle vertices and the first four rows are fixed
    // chair structure. This is a non-zero weighted field, so P2/P3 receive
    // the real deformation gradient and SH rotation.
    let angle = 12f64.to_radians();
    let (s, c) = angle.sin_cos();
    let rotation = Mat3::from_rows([[1., 0., 0.], [0., c, -s], [0., s, c]]);
    let pivot = [0.66, 1.5, 0.];
    let translation = [
        pivot[0]
            - rotation.at(0, 0) * pivot[0]
            - rotation.at(0, 1) * pivot[1]
            - rotation.at(0, 2) * pivot[2],
        pivot[1]
            - rotation.at(1, 0) * pivot[0]
            - rotation.at(1, 1) * pivot[1]
            - rotation.at(1, 2) * pivot[2],
        pivot[2]
            - rotation.at(2, 0) * pivot[0]
            - rotation.at(2, 1) * pivot[1]
            - rotation.at(2, 2) * pivot[2],
    ];
    let affine =
        Affine::rigid(rotation, translation).unwrap_or_else(|e| fail(format!("affine: {e:?}")));
    let controls: Vec<u32> = (4..8).collect();
    let fixed: Vec<u32> = (0..4).collect();
    let constraints = Constraints {
        mode: Mode::Euclidean,
        radius_m: 0.5,
        controls: &controls,
        fixed: &fixed,
    };
    let followed = proxy::follow_checked(
        &store,
        Some(&binding),
        binding.version(),
        Driver::Weighted {
            field: Field::Affine(affine),
            constraints,
        },
        proxy::Fixed::default(),
        Options {
            if_rev: Some(1),
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
    )
    .unwrap_or_else(|e| fail(format!("follow: {:?}", e.cause)));
    if followed
        .report
        .coverage
        .iter()
        .any(|row| row.status != proxy::Status::Checked || row.checked != row.required)
    {
        fail("incomplete P5 coverage");
    }
    if followed.report.fixed_vertices == 0 || followed.report.fixed_gaussians == 0 {
        fail("fixed-region witness missing");
    }

    let root = store.snapshot();
    let Object::Mesh(mesh) = root
        .state()
        .objects()
        .get(mesh_id)
        .unwrap_or_else(|e| fail(format!("mesh snapshot: {e:?}")))
    else {
        fail("mesh object mismatch")
    };
    let Object::Gaussians(gs) = root
        .state()
        .objects()
        .get(gs_id)
        .unwrap_or_else(|e| fail(format!("gaussian snapshot: {e:?}")))
    else {
        fail("gaussian object mismatch")
    };
    let mesh_out =
        write_mesh_ply_bytes(mesh).unwrap_or_else(|e| fail(format!("mesh encode: {e:?}")));
    fs::write(&output_mesh, mesh_out).unwrap_or_else(|e| fail(format!("mesh write: {e}")));
    write_gaussian_ply_path(
        &output_gs,
        gs,
        &SourceTransform::identity(),
        &GaussianPlyExportOptions::default().with_sh_policy(PlyShPolicy::CompleteSh0ToSh3),
    )
    .unwrap_or_else(|e| fail(format!("gaussian write: {e:?}")));
    let moved = followed.report.coverage[1].checked;
    let sh_rows = followed.report.coverage[6].checked;
    println!(
        "{{\"ok\":true,\"changed_vertices\":{moved},\"sh_rows\":{sh_rows},\"fixed_vertices\":{},\"fixed_gaussians\":{},\"max_error_m\":{:.17e}}}",
        followed.report.fixed_vertices, followed.report.fixed_gaussians, followed.max_error_m
    );
}
