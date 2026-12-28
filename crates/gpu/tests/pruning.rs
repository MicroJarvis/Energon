//! Independent G04 fixture. No dependency on M0 assets or labels.
use energon_core::{Column, Handle, StorageError};
use energon_domain::{
    Fault, FrameMetadata, GaussianColumns, GaussianPlyImportOptions, Gaussians, Metadata, Object,
    Options, Scene, SceneStore, Step, read_gaussian_ply_bytes, read_gaussian_ply_path,
    read_spz_path, write_spz_bytes,
};
use energon_gpu::{
    ImportanceCameraSet, compute_importance,
    pruning::{PruneError, prune_g04, prune_g04_with_frames, reference_cameras},
};
use std::{
    env, fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

fn debug(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}

fn store(g: Gaussians) -> Result<(SceneStore, Handle), String> {
    let mut scene = Scene::default();
    let id = scene.insert(Object::Gaussians(g)).map_err(debug)?;
    let s = SceneStore::new(scene, 1, usize::MAX, |name| Metadata {
        name: name.into(),
        rev: 1,
    })
    .map_err(debug)?;
    Ok((s, id))
}

fn count(s: &SceneStore, id: Handle) -> Result<usize, String> {
    s.snapshot()
        .state()
        .active_count(id)
        .map_err(debug)?
        .ok_or_else(|| "missing object".into())
}

fn write_header(out: &mut impl Write, rows: usize) -> std::io::Result<()> {
    writeln!(
        out,
        "ply\nformat binary_little_endian 1.0\nelement vertex {rows}"
    )?;
    for field in ["x", "y", "z"] {
        writeln!(out, "property float {field}")?;
    }
    for (field, n) in [
        ("f_dc", 3),
        ("f_rest", 45),
        ("opacity", 1),
        ("scale", 3),
        ("rot", 4),
    ] {
        for i in 0..n {
            if n == 1 {
                writeln!(out, "property float {field}")?;
            } else {
                writeln!(out, "property float {field}_{i}")?;
            }
        }
    }
    writeln!(out, "end_header")
}

// A textured, corrugated Fibonacci shell. Exactly three of every seven
// unique splats have a byte-for-byte duplicate, interleaved in the PLY.
fn generate(path: &Path) -> std::io::Result<()> {
    let mut out = BufWriter::new(fs::File::create(path)?);
    write_header(&mut out, 1_000_000)?;
    for i in 0..700_000 {
        let z = 1. - (2. * i as f64 + 1.) / 700_000.;
        let t = i as f64 * 2.399963229728653;
        let r = (1. - z * z).sqrt();
        let (x, y) = (r * t.cos(), r * t.sin());
        let radius = 0.75 + 0.035 * (14. * x).sin() * (16. * y).sin() * (12. * z).cos();
        let stripe = if (18. * x + 9. * y - 11. * z).sin() > 0. {
            0.42
        } else {
            -0.42
        };
        let mut row = [0f32; 59];
        row[..6].copy_from_slice(
            &[
                0.4 + radius * x,
                0.4 + radius * y,
                0.5 + radius * z,
                0.82 * x + stripe,
                0.87 * y - stripe,
                0.92 * z,
            ]
            .map(|v| v as f32),
        );
        for (k, c) in row[6..51].iter_mut().enumerate() {
            *c = (0.008 * (x * (k + 1) as f64 + y * 7. + z * 11.).sin()) as f32;
        }
        row[6] += 0.13;
        row[6 + 15 + 5] -= 0.12;
        row[6 + 30 + 12] += 0.13;
        row[51..].copy_from_slice(&[
            if y > 0.6 { -0.65 } else { 0.6 },
            -5.48,
            -5.59,
            -5.54,
            1.,
            0.,
            0.,
            0.,
        ]);
        let le = row.map(f32::to_le_bytes);
        out.write_all(le.as_flattened())?;
        if i % 7 < 3 {
            out.write_all(le.as_flattened())?;
        }
    }
    out.flush()
}

#[test]
#[ignore = "generates a million SH3 rows and requires hardware Metal or Vulkan"]
fn g04_million() -> Result<(), String> {
    let dir = env::var_os("ENERGON_L2_EVIDENCE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::temp_dir().join(format!("g04-{}", std::process::id())));
    fs::create_dir_all(&dir).map_err(debug)?;
    let input = dir.join("source.ply");
    generate(&input).map_err(debug)?;
    let bytes = fs::metadata(&input).map_err(debug)?.len();
    let opts = GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world());
    let g = read_gaussian_ply_path(&input, &opts)
        .map_err(debug)?
        .gaussians;
    assert_eq!((g.active_count(), g.sh_degree()), (Ok(1_000_000), 3));
    let (s, id) = store(g)?;
    let manifest = reference_cameras()
        .map_err(debug)?
        .to_json()
        .map_err(debug)?;
    fs::write(dir.join("cameras.json"), &manifest).map_err(debug)?;
    let cameras = ImportanceCameraSet::from_json(&manifest).map_err(debug)?;
    let mut table = Vec::new();
    writeln!(table,"view,backend,original_covered,pruned_covered,decoded_covered,prune_psnr,prune_ssim,spz_psnr,spz_ssim,total_psnr,total_ssim").map_err(debug)?;
    let mut images = Vec::new();
    let start = Instant::now();
    let result = prune_g04_with_frames(&s, id, bytes, &cameras, |v, a, b, c| {
        for (label, f) in [("original", a), ("pruned", b), ("decoded", c)] {
            println!(
                "frame {} {label} {} {} {}",
                v.id, f.active_rows, f.tile_references, f.upload_bytes
            );
            assert_eq!(f.camera, a.camera);
            assert_eq!(f.backend, a.backend);
            #[cfg(target_vendor = "apple")]
            assert_eq!(f.backend, wgpu::Backend::Metal);
            assert_eq!(
                (f.source_sh_degree, f.rendered_sh_degree, f.exposure_ev),
                (3, Some(3), 0.)
            );
            assert_eq!(
                f.active_rows,
                if label == "original" {
                    1_000_000
                } else {
                    800_000
                }
            );
            assert_eq!(f.projected_rows, f.active_rows);
            assert_eq!(f.pixels.rgba.len(), 768 * 768 * 4);
            assert!(
                f.pixels
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|p| **p != f.pixels.rgba[..4])
                    .count()
                    > 768 * 768 / 3
            );
            images.push((
                dir.join(format!("{}-{label}.rgba", v.id)),
                f.pixels.rgba.clone(),
            ));
        }
        let coverage = [a, b, c].map(|f| f.expected_depth_m.iter().filter(|&&d| d > 0.).count());
        assert!(coverage.iter().all(|&n| n > 768 * 768 / 3));
        let [x, y, z] = coverage;
        table.extend_from_slice(
            format!(
                "{},{:?},{x},{y},{z},{},{},{},{},{},{}\n",
                v.id,
                a.backend,
                v.pruning.psnr_db,
                v.pruning.ssim,
                v.encoding.psnr_db,
                v.encoding.ssim,
                v.end_to_end.psnr_db,
                v.end_to_end.ssim
            )
            .as_bytes(),
        );
    });
    println!(
        "prune elapsed {:?}\n{}",
        start.elapsed(),
        String::from_utf8_lossy(&table)
    );
    fs::write(dir.join("views.csv"), table).map_err(debug)?;
    for (path, data) in images {
        fs::write(path, data).map_err(debug)?;
    }
    let result = result.map_err(debug)?;
    println!(
        "PLY {bytes} SPZ {} batches {:?}",
        result.spz.len(),
        result.batches
    );
    assert_eq!(
        (result.original_count, result.retained_count),
        (1_000_000, 800_000)
    );
    assert_eq!(
        result.batches.iter().map(|x| x.removed).collect::<Vec<_>>(),
        [100_000, 200_000]
    );
    assert!(result.spz.len() as u64 * 10 <= bytes * 3);
    let path = dir.join("pruned.spz");
    fs::write(&path, &result.spz).map_err(debug)?;
    let decoded = read_spz_path(&path).map_err(debug)?;
    assert_eq!(
        (decoded.active_count(), decoded.sh_degree()),
        (Ok(800_000), 3)
    );
    assert_eq!(result.holdouts.len(), 6);
    for (v, expected) in result.holdouts.iter().zip(&cameras.holdout) {
        assert_eq!(v.id, expected.id);
        for q in [v.pruning, v.encoding, v.end_to_end] {
            assert!(q.psnr_db >= 32. && q.ssim >= 0.97);
        }
    }
    assert_eq!(s.snapshot().undo_len(), 1);
    assert_eq!(count(&s, id)?, 800_000);
    let root = s.snapshot();
    let Object::Gaussians(committed) = root.state().objects().get(id).map_err(debug)? else {
        return Err("missing Gaussian object".into());
    };
    assert!(write_spz_bytes(committed).map_err(debug)? == result.spz);
    let mut mask = BufWriter::new(fs::File::create(dir.join("retained.u32le")).map_err(debug)?);
    for row in committed.active().iter().map_err(debug)? {
        mask.write_all(&row.to_le_bytes()).map_err(debug)?;
    }
    mask.flush().map_err(debug)?;
    s.undo(s.snapshot().tx_id()).map_err(debug)?;
    assert_eq!(count(&s, id)?, 1_000_000);
    s.redo(s.snapshot().tx_id()).map_err(debug)?;
    assert_eq!(count(&s, id)?, 800_000);
    if env::var_os("ENERGON_L5").is_some() {
        energon_domain::write_gaussian_ply_path(
            &dir.join("decoded.ply"),
            &decoded,
            &energon_domain::SourceTransform::identity(),
            &Default::default(),
        )
        .map_err(debug)?;
        // Re-run the entire search from the original root with six unseen rays.
        s.undo(s.snapshot().tx_id()).map_err(debug)?;
        let mut rotated = cameras.clone();
        let (sin, cos) = 0.37_f64.sin_cos();
        let d = (1. - cos) / 3.;
        let t = sin / 3_f64.sqrt();
        let r = energon_domain::Mat3::from_rows([
            [d + cos, d - t, d + t],
            [d + t, d + cos, d - t],
            [d - t, d + t, d + cos],
        ]);
        for v in &mut rotated.holdout {
            let basis = v.camera.world_to_view.linear().mul_mat(&r);
            let mut shift = basis.mul_vec3([-0.4, -0.4, -0.5]);
            shift[2] -= 9.;
            v.camera.world_to_view = energon_domain::Mat4::from_linear_translation(basis, shift);
        }
        assert_eq!(rotated.statistical, cameras.statistical);
        fs::write(dir.join("rotated.json"), rotated.to_json().map_err(debug)?).map_err(debug)?;
        let again = prune_g04(&s, id, bytes, &rotated).map_err(debug)?;
        assert_eq!(again.batches, result.batches);
        assert!(again.spz == result.spz);
        let after = s.snapshot();
        let Object::Gaussians(other) = after.state().objects().get(id).map_err(debug)? else {
            return Err("missing rotated result".into());
        };
        assert!(
            other
                .active()
                .iter()
                .map_err(debug)?
                .eq(committed.active().iter().map_err(debug)?)
        );
        for v in again.holdouts {
            println!(
                "rotated {} {} {}",
                v.id, v.end_to_end.psnr_db, v.end_to_end.ssim
            );
        }
    }
    Ok(())
}

fn cloud(n: usize) -> Result<Gaussians, String> {
    let col = |v| Column::filled(n, v);
    Gaussians::new(
        3,
        GaussianColumns {
            centers: [col(0.4), col(0.4), col(0.5)],
            log_scales: std::array::from_fn(|_| col(-3.)),
            rotations_wxyz: [col(1.), col(0.), col(0.), col(0.)],
            sh_dc: std::array::from_fn(|_| col(0.)),
            sh_rest: (0..45).map(|_| col(0.)).collect(),
            opacity_logits: col(4.),
        },
    )
    .map_err(debug)
}

#[test]
fn small_batch_rejects_nine_active_rows_without_touching_history() -> Result<(), String> {
    let cameras = reference_cameras().map_err(debug)?;
    for n in [9, 11] {
        let mut g = cloud(n)?;
        for row in 9..n {
            g.delete(row as u32).map_err(debug)?;
        }
        let (s, id) = store(g)?;
        rename(&s, id)?;
        s.undo(s.snapshot().tx_id()).map_err(debug)?;
        let root = s.snapshot();
        let usage = s.usage();
        let mut visited = 0;
        let result = prune_g04_with_frames(&s, id, 3596, &cameras, |_, _, _, _| visited += 1);
        assert!(
            matches!(
                result,
                Err(PruneError::Count {
                    original: 9,
                    retained: 9
                })
            ),
            "{:?}",
            result.err()
        );
        assert_eq!(visited, 0);
        assert!(Arc::ptr_eq(&root, &s.snapshot()));
        assert_eq!((root.undo_len(), root.redo_len()), (0, 1));
        assert_eq!(s.usage(), usage);
        assert_eq!(count(&s, id)?, 9);
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn small_batch_caps_eleven_at_one_row_per_check() -> Result<(), String> {
    let (s, id) = store(cloud(11)?)?;
    let cameras = reference_cameras().map_err(debug)?;
    let result = prune_g04(&s, id, 4069, &cameras).map_err(debug)?;
    assert_eq!(
        result.batches.iter().map(|b| b.removed).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(count(&s, id)?, 8);
    assert_eq!(result.holdouts.len(), 6);
    assert_eq!(s.snapshot().undo_len(), 1);
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn small_batch_signed_zero_preserves_colored_rows_and_spz() -> Result<(), String> {
    let cameras = reference_cameras().map_err(debug)?;
    let opts = GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world());
    let mut outputs = Vec::new();
    for signed in [false, true] {
        let mut ply = Vec::new();
        write_header(&mut ply, 20).map_err(debug)?;
        for i in 0..20 {
            let mut row = [0f32; 59];
            let x = if signed && i % 2 == 1 { -0.0 } else { 0.0 };
            row[..3].copy_from_slice(&[x, 0.4, 0.5]);
            if matches!(i, 8 | 9) {
                row[3] = 0.6;
            }
            row[51..56].copy_from_slice(&[4., -3., -3., -3., 1.]);
            ply.extend_from_slice(row.map(f32::to_le_bytes).as_flattened());
        }
        let g = read_gaussian_ply_bytes(&ply, &opts)
            .map_err(debug)?
            .gaussians;
        assert_eq!(g.center(1).map_err(debug)?[0].is_sign_negative(), signed);
        let scores = compute_importance(&g, &cameras)
            .map_err(debug)?
            .gaussians
            .iter()
            .map(|v| (v.row, v.score.to_bits()))
            .collect::<Vec<_>>();
        let (s, id) = store(g)?;
        let result = prune_g04(&s, id, ply.len() as u64, &cameras).map_err(debug)?;
        let root = s.snapshot();
        let Object::Gaussians(committed) = root.state().objects().get(id).map_err(debug)? else {
            return Err("missing Gaussian object".into());
        };
        let kept = committed
            .active()
            .iter()
            .map_err(debug)?
            .collect::<Vec<_>>();
        let removed = (0..20).filter(|i| !kept.contains(i)).collect::<Vec<_>>();
        assert_eq!(removed, [8, 9, 18, 19]);
        outputs.push((scores, kept, result.spz));
    }
    assert_eq!(outputs[0], outputs[1]);
    Ok(())
}

#[test]
fn alias_or_reduced_resolution_never_reaches_hardware() -> Result<(), String> {
    let (s, id) = store(cloud(10)?)?;
    let root = s.snapshot();
    let mut cameras = reference_cameras().map_err(debug)?;
    cameras.holdout[0].camera.width = 512;
    assert!(matches!(
        prune_g04(&s, id, 2360, &cameras),
        Err(PruneError::InvalidInput(_))
    ));
    cameras.holdout[0].camera = cameras.statistical[1].camera;
    assert!(matches!(
        prune_g04(&s, id, 2360, &cameras),
        Err(PruneError::Evaluation(_))
    ));
    cameras.holdout[0].camera.world_to_view.cols[3][2] += 0.1;
    assert!(matches!(
        prune_g04(&s, id, 2360, &cameras),
        Err(PruneError::InvalidInput(_))
    ));
    cameras.holdout.pop();
    assert!(matches!(
        prune_g04(&s, id, 2360, &cameras),
        Err(PruneError::InvalidInput(_))
    ));
    assert!(Arc::ptr_eq(&root, &s.snapshot()));
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn high_detail_stops_before_holdout_and_preserves_redo() -> Result<(), String> {
    let cameras = reference_cameras().map_err(debug)?;
    let mut g = cloud(100)?;
    for row in 0..100 {
        g.set_center(
            row,
            [
                (row % 10) as f32 * 0.14 - 0.23,
                (row / 10) as f32 * 0.14 - 0.23,
                0.5,
            ],
        )
        .map_err(debug)?;
        g.set_sh_dc(
            row,
            if row % 2 == 0 {
                [1.7, -1.7, 1.7]
            } else {
                [-1.7, 1.7, -1.7]
            },
        )
        .map_err(debug)?;
    }
    let (s, id) = store(g)?;
    rename(&s, id)?;
    s.undo(s.snapshot().tx_id()).map_err(debug)?;
    let root = s.snapshot();
    let usage = s.usage();
    let mut visited = 0;
    let result = prune_g04_with_frames(&s, id, 23600, &cameras, |_, _, _, _| visited += 1);
    assert!(
        matches!(result, Err(PruneError::Batch { .. })),
        "{:?}",
        result.err()
    );
    assert_eq!(visited, 0);
    assert!(Arc::ptr_eq(&root, &s.snapshot()));
    assert_eq!(s.usage(), usage);
    assert_eq!((root.undo_len(), root.redo_len()), (0, 1));
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn oversize_or_clipped_sh_fails_without_publication() -> Result<(), String> {
    let cameras = reference_cameras().map_err(debug)?;
    let mut g = cloud(100)?;
    for row in 0..100 {
        g.set_log_scale(row, [-2.5; 3]).map_err(debug)?;
        g.set_sh_dc(row, [-1.6; 3]).map_err(debug)?;
        // Saturation in the first-band SPZ bucket changes the +X image.
        for channel in 0..3 {
            g.set_sh_rest(row, channel * 15 + 2, 3.).map_err(debug)?;
        }
    }
    let (s, id) = store(g)?;
    let root = s.snapshot();
    assert!(matches!(
        prune_g04(&s, id, 1, &cameras),
        Err(PruneError::Size { .. })
    ));
    let mut visited = 0;
    let result = prune_g04_with_frames(&s, id, 23600, &cameras, |_, _, _, _| visited += 1);
    let Err(PruneError::Holdout { loss, .. }) = result else {
        return Err(format!("expected holdout failure, got {:?}", result.err()));
    };
    assert!(
        loss.pruning.psnr_db >= 32. && loss.encoding.psnr_db < 32.,
        "{loss:?}"
    );
    assert_eq!(visited, 1);
    assert!(Arc::ptr_eq(&root, &s.snapshot()));
    Ok(())
}

fn rename(s: &SceneStore, id: Handle) -> Result<(), String> {
    let mut tx = s
        .begin(
            Options {
                if_rev: Some(1),
                reserve_bytes: 0,
                budget_bytes: 0,
            },
            &[Step::On(id, 1)],
        )
        .map_err(debug)?;
    tx.step(|e| {
        e.rename("concurrent");
        Ok(())
    })
    .map_err(debug)?;
    tx.commit().map_err(debug)?;
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn racing_edit_wins_without_a_partial_prune() -> Result<(), String> {
    let (s, id) = store(cloud(100)?)?;
    let cameras = reference_cameras().map_err(debug)?;
    let mut edit = None;
    let result = prune_g04_with_frames(&s, id, 23600, &cameras, |v, _, _, _| {
        if v.id == "nz" {
            edit = Some(rename(&s, id));
        }
    });
    assert_eq!(edit, Some(Ok(())));
    assert!(matches!(result, Err(PruneError::Transaction(e)) if e.fault==Fault::StaleRev));
    assert_eq!(count(&s, id)?, 100);
    assert_eq!(s.snapshot().undo_len(), 1);
    Ok(())
}

#[test]
#[ignore = "real hidden SH3 pages above the 144 MiB spill threshold"]
fn corrupt_cold_page_is_a_storage_error_before_render() -> Result<(), String> {
    let dir = env::temp_dir().join(format!("prune-spill-{}", std::process::id()));
    fs::create_dir(&dir).map_err(debug)?;
    let mut scene = Scene::default();
    let id = scene
        .insert(Object::Gaussians(cloud(650_000)?))
        .map_err(debug)?;
    let s = SceneStore::new_with_spill_dir(
        scene,
        1,
        usize::MAX,
        |name| Metadata {
            name: name.into(),
            rev: 1,
        },
        Some(dir.clone()),
    )
    .map_err(debug)?;
    let mut tx = s
        .begin(
            Options {
                if_rev: Some(1),
                reserve_bytes: 0,
                budget_bytes: 0,
            },
            &[Step::On(id, 1)],
        )
        .map_err(debug)?;
    tx.step(|e| {
        e.set_visible(false);
        Ok(())
    })
    .map_err(debug)?;
    tx.commit().map_err(debug)?;
    s.flush_spills().map_err(debug)?;
    let root = s.snapshot();
    let file = fs::read_dir(&dir)
        .map_err(debug)?
        .next()
        .ok_or("no spill file")?
        .map_err(debug)?
        .path();
    fs::write(file, [0]).map_err(debug)?;
    let cameras = reference_cameras().map_err(debug)?;
    assert!(matches!(
        prune_g04(&s, id, 650_000 * 236, &cameras),
        Err(PruneError::Storage(StorageError::ColdCorrupt))
    ));
    assert!(Arc::ptr_eq(&root, &s.snapshot()));
    drop(root);
    drop(s);
    fs::remove_dir(dir).map_err(debug)?;
    Ok(())
}
