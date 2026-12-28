//! L1 proposal, not a frozen G04 corpus. See ../IMPORTANCE.md.
use energon_core::coord::{cross3, normalize3};
use energon_domain::{FrameMetadata, GaussianPlyImportOptions, Mat3, Mat4, read_gaussian_ply_path};
use energon_gpu::{
    Camera, GaussianFrame, ImportanceCameraSet, ImportanceView, Projection, compute_importance,
    verify_spz_psnr_14_view_with_frames,
};
use std::{env, fmt::Write, fs, path::PathBuf};

const SIDE: u32 = 768;

fn camera(id: &str, direction: [i32; 3]) -> ImportanceView {
    let back = normalize3(direction.map(f64::from)).unwrap();
    let up = if back[1].abs() == 1. {
        [0., 0., 1.]
    } else {
        [0., 1., 0.]
    };
    let right = normalize3(cross3(up, back)).unwrap();
    let rotation = Mat3::from_rows([right, cross3(back, right), back]);
    let mut translation = rotation.mul_vec3([-0.4, -0.4, -0.5]);
    translation[2] -= 9.;
    ImportanceView::new(
        id,
        Camera {
            world_to_view: Mat4::from_linear_translation(rotation, translation),
            projection: Projection::Orthographic { height_m: 1.8 },
            near_m: 1.,
            far_m: 17.,
            width: SIDE,
            height: SIDE,
        },
    )
    .unwrap()
}

fn proposal() -> ImportanceCameraSet {
    let statistical = [
        ("ppp", [1, 1, 1]),
        ("ppn", [1, 1, -1]),
        ("pnp", [1, -1, 1]),
        ("pnn", [1, -1, -1]),
        ("npp", [-1, 1, 1]),
        ("npn", [-1, 1, -1]),
        ("nnp", [-1, -1, 1]),
        ("nnn", [-1, -1, -1]),
    ];
    let holdout = [
        ("px", [1, 0, 0]),
        ("nx", [-1, 0, 0]),
        ("py", [0, 1, 0]),
        ("ny", [0, -1, 0]),
        ("pz", [0, 0, 1]),
        ("nz", [0, 0, -1]),
    ];
    ImportanceCameraSet::new(
        statistical.map(|(id, dir)| camera(id, dir)).into(),
        holdout.map(|(id, dir)| camera(id, dir)).into(),
    )
    .unwrap()
}

#[test]
fn fourteen_distinct_axes_and_octants_replay_without_overlap() {
    let set = proposal();
    assert_eq!(
        ImportanceCameraSet::from_json(&set.to_json().unwrap()).unwrap(),
        set
    );
    let views: Vec<_> = set.statistical.iter().chain(&set.holdout).collect();
    assert_eq!((set.statistical.len(), set.holdout.len()), (8, 6));
    for (i, view) in views.iter().enumerate() {
        let matrix = view.camera.world_to_view;
        let direction = matrix.linear().cols.map(|column| column[2]);
        assert_eq!(
            direction.iter().filter(|&&c| c != 0.).count(),
            if i < 8 { 3 } else { 1 }
        );
        for other in &views[..i] {
            assert_ne!(matrix, other.camera.world_to_view);
            assert_ne!(
                direction,
                other
                    .camera
                    .world_to_view
                    .linear()
                    .cols
                    .map(|column| column[2])
            );
        }
    }
}

fn validate_image(frame: &GaussianFrame) -> usize {
    let n = (SIDE * SIDE) as usize;
    assert_eq!(
        (frame.source_sh_degree, frame.rendered_sh_degree),
        (3, Some(0))
    );
    assert_eq!(frame.exposure_ev, 0.);
    assert_eq!(frame.active_rows, 1_000_000);
    assert_eq!(frame.pixels.rgba.len(), 4 * n);
    assert_eq!(frame.expected_depth_m.len(), n);
    let covered = frame.expected_depth_m.iter().filter(|&&d| d > 0.).count();
    assert!(
        covered > n / 10,
        "insufficient projected content ({covered})"
    );
    let first = &frame.pixels.rgba[..4];
    assert!(
        frame
            .pixels
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| *p != first)
            .count()
            > n / 10
    );
    covered
}

fn foliage() -> Result<energon_domain::Gaussians, String> {
    let root = PathBuf::from(
        env::var_os("ENERGON_M0_CORPUS_DIR")
            .ok_or_else(|| "ENERGON_M0_CORPUS_DIR is not set".to_owned())?,
    );
    let g = read_gaussian_ply_path(
        &root.join("G01-1.ply"),
        &GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world()),
    )
    .map_err(|error| format!("{error:?}"))?
    .gaussians;
    let active_count = g.active_count().map_err(|error| format!("{error:?}"))?;
    if (active_count, g.sh_degree()) != (1_000_000, 3) {
        return Err(format!(
            "unexpected Gaussian shape ({active_count}, {})",
            g.sh_degree()
        ));
    }
    Ok(g)
}

#[test]
#[ignore = "requires frozen G01-1 via ENERGON_M0_CORPUS_DIR"]
fn full_scene_reduction_accounts_for_every_active_row() -> Result<(), String> {
    let set = proposal();
    let g = foliage()?;
    let report = compute_importance(&g, &set).map_err(|error| format!("{error:?}"))?;
    assert_eq!(report.gaussians.len(), 1_000_000);
    let mut mass = [0.; 8];
    for (i, row) in report.gaussians.iter().enumerate() {
        assert_eq!(row.row as usize, i);
        assert_eq!(row.per_view.len(), mass.len());
        assert_eq!(
            row.score.to_bits(),
            row.per_view.iter().sum::<f64>().to_bits()
        );
        for (total, &term) in mass.iter_mut().zip(&row.per_view) {
            assert!(term.is_finite() && term >= 0.);
            *total += term;
        }
    }
    for (view, total) in set.statistical.iter().zip(mass) {
        println!("{} total contribution {total:.12}", view.id);
        assert!((0.1..=1.).contains(&(total / f64::from(SIDE * SIDE))));
    }
    Ok(())
}

#[test]
#[ignore = "requires frozen G01-1 via ENERGON_M0_CORPUS_DIR and hardware Metal or Vulkan"]
fn pure_spz_v2_every_view_at_least_42_db() -> Result<(), String> {
    let g = foliage()?;
    let manifest = proposal().to_json().unwrap();
    let set = ImportanceCameraSet::from_json(&manifest).unwrap();
    let evidence = env::var_os("ENERGON_L1_EVIDENCE_DIR").map(PathBuf::from);
    if let Some(dir) = &evidence {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("cameras.json"), &manifest).unwrap();
    }
    let mut table = String::from(
        "id,group,backend,original_covered,decoded_covered,original_projected,decoded_projected,mse_linear_rgb,psnr_db\n",
    );
    let report = verify_spz_psnr_14_view_with_frames(&g, &set, |view, source, decoded| {
        assert_eq!(source.camera, decoded.camera);
        assert_eq!(source.backend, decoded.backend);
        let a = validate_image(source);
        let b = validate_image(decoded);
        let group = if view.holdout {
            "holdout"
        } else {
            "statistical"
        };
        writeln!(
            table,
            "{},{group},{:?},{a},{b},{},{},{:.17e},{:.15}",
            view.id,
            source.backend,
            source.projected_rows,
            decoded.projected_rows,
            view.mse,
            view.psnr_db
        )
        .unwrap();
        if let Some(dir) = &evidence {
            for (label, frame) in [("source", source), ("decoded", decoded)] {
                fs::write(
                    dir.join(format!("{}-{label}.rgba", view.id)),
                    &frame.pixels.rgba,
                )
                .unwrap();
            }
        }
    })
    .map_err(|error| format!("{error:?}"))?;
    println!(
        "G01-1.ply SH3 1000000 SPZ v2 {} bytes, G3 Color/DC 768x768 0 EV linear background 0.125 inverse-sRGB8 RGB peak 1\n{table}",
        report.encoded_bytes
    );
    if let Some(dir) = &evidence {
        fs::write(dir.join("views.csv"), table).unwrap();
    }
    assert_eq!(report.views.len(), 14);
    for (view, expected) in report
        .views
        .iter()
        .zip(set.statistical.iter().chain(&set.holdout))
    {
        assert_eq!(view.id, expected.id);
        assert!(view.psnr_db >= 42., "{}: {} dB", view.id, view.psnr_db);
    }
    Ok(())
}
