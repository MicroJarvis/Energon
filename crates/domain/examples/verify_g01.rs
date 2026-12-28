//! Reproducible single-case G01 verifier.
//!
//! The noise and protected ranges are supplied by the external frozen-score
//! harness.  The cleanup implementation itself receives only the protection
//! selection and never reads labels, names, or row ranges.

use energon_core::transaction::Metadata;
use energon_core::{Object, selection::Domain};
use energon_domain::selection::SelectionIndex;
use energon_domain::{
    FloaterCleanupConfig, GaussianPlyImportOptions, Object as DomainObject, Scene, SceneStore,
    commit_floating_cleanup, preview_floating_cleanup_at, read_gaussian_ply_path,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let path = PathBuf::from(args.next().expect("PLY path"));
    let noise_start: u32 = args
        .next()
        .expect("noise start")
        .to_string_lossy()
        .parse()
        .expect("noise start integer");
    let protected_start: u32 = args
        .next()
        .expect("protected start")
        .to_string_lossy()
        .parse()
        .expect("protected start integer");
    let started = Instant::now();
    let document = read_gaussian_ply_path(
        &path,
        &GaussianPlyImportOptions::default()
            .with_requirement(energon_domain::FrameRequirement::ImportOnly),
    )
    .unwrap_or_else(|error| panic!("import {}: {error:?}", path.display()));
    let input_count = document.active_count().unwrap();
    let mut scene = Scene::default();
    let handle = scene
        .insert(DomainObject::Gaussians(document.gaussians.clone()))
        .unwrap();
    let store = SceneStore::new(scene, 1, usize::MAX, |id| Metadata {
        name: id.to_owned(),
        rev: 1,
    })
    .unwrap();
    let root = store.snapshot();
    let Object::Gaussians(gaussians) = root.state().objects().get(handle).unwrap() else {
        unreachable!()
    };
    let mut index = SelectionIndex::at(&root, handle, Domain::Gaussian).unwrap();
    let protected_ids = (protected_start..noise_start).collect::<Vec<_>>();
    let protected = index.explicit(protected_ids).unwrap();
    let preview_started = Instant::now();
    let preview = preview_floating_cleanup_at(
        &mut index,
        gaussians,
        Some(&protected),
        root.state().rev(),
        FloaterCleanupConfig::default(),
    )
    .unwrap_or_else(|error| panic!("preview failed: {error:?}"));
    let preview_ids = preview.members().collect::<Vec<_>>();
    let preview_elapsed = preview_started.elapsed();
    let commit_started = Instant::now();
    let committed = commit_floating_cleanup(&store, handle, &preview)
        .unwrap_or_else(|error| panic!("commit failed: {error:?}"));
    let commit_elapsed = commit_started.elapsed();
    let preview_set = preview_ids.iter().copied().collect::<HashSet<_>>();
    let actual_set = committed.deleted.iter().copied().collect::<HashSet<_>>();
    let noise_set = (noise_start..input_count as u32).collect::<HashSet<_>>();
    let protected_set = (protected_start..noise_start).collect::<HashSet<_>>();
    let tp = actual_set.intersection(&noise_set).count();
    let fp = actual_set.difference(&noise_set).count();
    let fn_count = noise_set.difference(&actual_set).count();
    let precision = tp as f64 / (tp + fp).max(1) as f64;
    let recall = tp as f64 / (tp + fn_count).max(1) as f64;
    let protected_errors = actual_set.intersection(&protected_set).count();
    let preview_actual_diff = preview_set.symmetric_difference(&actual_set).count();
    println!(
        "input={input_count},tp={tp},fp={fp},fn={fn_count},precision={precision:.6},recall={recall:.6},protected_errors={protected_errors},preview_actual_diff={preview_actual_diff},preview_ms={:.3},commit_ms={:.3},total_ms={:.3}",
        preview_elapsed.as_secs_f64() * 1000.0,
        commit_elapsed.as_secs_f64() * 1000.0,
        started.elapsed().as_secs_f64() * 1000.0,
    );
}
