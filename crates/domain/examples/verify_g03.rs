//! Offline full-scale G03 verification against the frozen five-case generator contract.
//!
//! Run with `cargo run --release --offline -p energon-domain --example verify_g03`.
//! The example allocates one 500,000-row case at a time and reports measured
//! values rather than embedding expected output rows or benchmark timings.

use energon_core::{Column, Object, PAGE_BYTES, selection::Domain, transaction::Metadata};
use energon_domain::{
    GaussianColumns, Gaussians, LocalTintConfig, Scene, SceneStore, commit_local_tint,
    dc_from_linear_base_color, linear_base_color_from_dc, preview_local_tint,
    selection::SelectionIndex, sigmoid,
};
use std::{fs, path::PathBuf, time::Instant};

fn manifest_cases() -> Vec<(String, usize, usize)> {
    let path = std::env::var_os("ENERGON_G03_MANIFEST")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/m0/manifest.json")
        });
    let text = fs::read_to_string(path).expect("read frozen benchmarks/m0/manifest.json");
    let mut offset = text.find("\"cases\":").expect("manifest cases") + "\"cases\":".len();
    let mut cases = Vec::new();
    while let Some(relative) = text[offset..].find("\"G03-") {
        let start = offset + relative + 1;
        let name_end = text[start..].find('\"').expect("close G03 case name") + start;
        let name = text[start..name_end].to_owned();
        let section_end = text[name_end..]
            .find("\n    },\n    \"G03-")
            .map_or(text.len(), |end| name_end + end);
        let section = &text[name_end..section_end];
        let rows = number_after(section, "\"vertices\":");
        let selected = number_after(section, "\"glass\": [0,");
        cases.push((name, rows, selected));
        offset = section_end;
    }
    cases
}

fn number_after(section: &str, key: &str) -> usize {
    let start = section.find(key).expect("manifest key") + key.len();
    section[start..]
        .split(|c: char| !c.is_ascii_digit())
        .find(|part| !part.is_empty())
        .expect("manifest integer")
        .parse()
        .expect("manifest integer parse")
}

fn input_columns(rows: usize, selected: usize) -> GaussianColumns {
    let red_dc = [
        dc_from_linear_base_color([0.2, 0.35, 0.5]).unwrap()[0] as f32,
        dc_from_linear_base_color([0.6, 0.35, 0.5]).unwrap()[0] as f32,
        dc_from_linear_base_color([0.95, 0.35, 0.5]).unwrap()[0] as f32,
    ];
    let opacity = [-2.0_f32, 0.0, 6.0];
    let mut red = vec![red_dc[2]; rows];
    let mut alpha_logit = vec![1.0_f32; rows];
    for row in 0..selected {
        let band = row / (selected / 3);
        red[row] = red_dc[band];
        alpha_logit[row] = opacity[band];
    }
    GaussianColumns {
        centers: std::array::from_fn(|_| Column::filled(rows, 0.0)),
        log_scales: std::array::from_fn(|_| Column::filled(rows, -4.0)),
        rotations_wxyz: std::array::from_fn(|axis| {
            Column::filled(rows, if axis == 0 { 1.0 } else { 0.0 })
        }),
        opacity_logits: Column::from_slice(&alpha_logit),
        sh_dc: [
            Column::from_slice(&red),
            Column::filled(
                rows,
                dc_from_linear_base_color([0.4, 0.4, 0.5]).unwrap()[1] as f32,
            ),
            Column::filled(
                rows,
                dc_from_linear_base_color([0.4, 0.35, 0.5]).unwrap()[2] as f32,
            ),
        ],
        sh_rest: (0..45)
            .map(|component| Column::filled(rows, component as f32 + 0.125))
            .collect(),
    }
}

fn verify_case(name: &str, rows: usize, selected: usize) {
    let gs = Gaussians::new(3, input_columns(rows, selected)).unwrap();
    let mut scene = Scene::default();
    let handle = scene.insert(Object::Gaussians(gs)).unwrap();
    let store = SceneStore::new(scene, 1, 8_000 * PAGE_BYTES, |id| Metadata {
        name: id.to_owned(),
        rev: 7,
    })
    .unwrap();
    let started = Instant::now();
    let before = store.snapshot();
    let before_gs = match before.state().objects().get(handle).unwrap() {
        Object::Gaussians(gs) => gs,
        Object::Mesh(_) => unreachable!(),
    };
    let before_centers: Vec<_> = before_gs.columns().centers[0].page_ids().collect();
    let before_rest: Vec<_> = before_gs.columns().sh_rest[44].page_ids().collect();
    let mut index = SelectionIndex::at(&before, handle, Domain::Gaussian).unwrap();
    let selection = index.explicit(0..selected as u32).unwrap();
    let preview = preview_local_tint(
        &mut index,
        before_gs,
        &selection,
        before.state().rev(),
        LocalTintConfig::default(),
    )
    .unwrap();
    assert_eq!(preview.selected(), selected);
    assert_eq!(preview.changed(), selected);
    let commit = commit_local_tint(&store, handle, &preview).unwrap();
    assert_eq!(commit.changed, selected);
    assert_eq!(commit.red_clamped, selected / 3);
    let after = store.snapshot();
    let after_gs = match after.state().objects().get(handle).unwrap() {
        Object::Gaussians(gs) => gs,
        Object::Mesh(_) => unreachable!(),
    };
    assert_eq!(
        after_gs.columns().centers[0].page_ids().collect::<Vec<_>>(),
        before_centers
    );
    assert_eq!(
        after_gs.columns().sh_rest[44]
            .page_ids()
            .collect::<Vec<_>>(),
        before_rest
    );
    let mut max_color_error = 0.0_f64;
    let mut max_alpha_error = 0.0_f64;
    for row in 0..selected as u32 {
        let band = row as usize / (selected / 3);
        let source_red = [0.2_f64, 0.6, 0.95][band];
        let expected_red = (source_red * 1.1).min(1.0);
        let actual_red =
            linear_base_color_from_dc(after_gs.sh_dc(row).unwrap().map(f64::from)).unwrap()[0];
        max_color_error = max_color_error.max((actual_red - expected_red).abs());
        let expected_alpha = sigmoid(f64::from([-2.0_f32, 0.0, 6.0][band])).unwrap() * 0.8;
        let actual_alpha = sigmoid(f64::from(after_gs.opacity_logit(row).unwrap())).unwrap();
        max_alpha_error = max_alpha_error.max((actual_alpha - expected_alpha).abs());
    }
    assert!(max_color_error <= 1e-5);
    assert!(max_alpha_error <= 1e-5);
    assert_eq!(
        after_gs.sh_dc(rows as u32 - 1).unwrap(),
        before_gs.sh_dc(rows as u32 - 1).unwrap()
    );
    assert_eq!(
        after_gs.opacity_logit(rows as u32 - 1).unwrap().to_bits(),
        before_gs.opacity_logit(rows as u32 - 1).unwrap().to_bits()
    );
    println!(
        "{name} rows={rows} selected={selected} changed={} clamped={} max_color_error={max_color_error:.3e} max_alpha_error={max_alpha_error:.3e} elapsed_ms={}",
        commit.changed,
        commit.red_clamped,
        started.elapsed().as_secs_f64() * 1_000.0,
    );
}

fn main() {
    let cases = manifest_cases();
    assert_eq!(cases.len(), 5, "manifest must contain all frozen G03 cases");
    for (name, rows, selected) in cases {
        verify_case(&name, rows, selected);
    }
}
