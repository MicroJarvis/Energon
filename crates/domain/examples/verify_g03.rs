//! Run `verify_g03 <verified PLY directory> < g03.tsv` after generating
//! G03-1 through G03-5 and verifying each with benchmarks/m0/verify.py.
//! File hashes, SH3 layout and canonical world metadata must be checked
//! externally before passing the frozen manifest fields on standard input.
//!
//! Supply one whitespace-separated record per case in order, with fields
//! from benchmarks/m0/manifest.json (ranges are start inclusive, end exclusive):
//!
//! ```text
//! name file.path file.sha256 file.bytes file.vertices glass.start glass.end
//! linear_red_gain alpha_gain clamp.min clamp.max max_error clamped
//! (edited.ids.start edited.ids.end edited.red edited.alpha)...
//! ```
//! Join the three lines above into one record. The digest is reported for
//! traceability. The scorer independently reads all original SH3 records.

use energon_core::{
    Column, Object,
    selection::Domain,
    transaction::{Metadata, Outcome},
};
use energon_domain::{
    FrameMetadata, GaussianColumns, GaussianPlyImportOptions, Gaussians, LocalTintConfig,
    LocalTintPreview, Scene, SceneStore, commit_local_tint, preview_local_tint,
    read_gaussian_ply_path, selection::SelectionIndex,
};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

struct Case {
    name: String,
    path: PathBuf,
    digest: String,
    rows: u32,
    glass: Range<u32>,
    config: LocalTintConfig,
    clamp: [f64; 2],
    tolerance: f64,
    clamped: usize,
    bands: Vec<(Range<u32>, f64, f64)>,
}

fn cases(inputs: &Path) -> Vec<Case> {
    let mut cases = Vec::new();
    for (index, line) in io::stdin().lock().lines().enumerate() {
        let line = line.expect("read G03 parameters from stdin");
        let mut fields = line.split_whitespace();
        let mut next = || fields.next().expect("manifest field");
        let name = next().to_owned();
        assert_eq!(name, format!("G03-{}", index + 1), "unexpected case");
        let filename = next();
        assert_eq!(filename, format!("{name}.ply"));
        let path = inputs.join(filename);
        let digest = next().to_owned();
        assert!(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()));
        let bytes: u64 = next().parse().unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), bytes);
        let rows: u32 = next().parse().unwrap();
        let glass: Range<u32> = next().parse().unwrap()..next().parse().unwrap();
        assert!(!glass.is_empty() && glass.end <= rows);
        let config = LocalTintConfig {
            linear_rgb_gain: [next().parse().unwrap(), 1.0, 1.0],
            alpha_gain: next().parse().unwrap(),
        };
        let clamp = [next().parse().unwrap(), next().parse().unwrap()];
        let tolerance: f64 = next().parse().unwrap();
        assert!(tolerance > 0.0 && tolerance <= 1e-5);
        assert_eq!(clamp, [0.0, 1.0]);
        let clamped = next().parse().unwrap();
        let mut bands = Vec::new();
        let mut cursor = glass.start;
        while let Some(start) = fields.next() {
            let range: Range<u32> = start.parse().unwrap()..fields.next().unwrap().parse().unwrap();
            assert_eq!(range.start, cursor, "gap or overlap in edited labels");
            assert!(!range.is_empty() && range.end <= glass.end);
            cursor = range.end;
            let red = fields.next().unwrap().parse().unwrap();
            let alpha = fields.next().unwrap().parse().unwrap();
            bands.push((range, red, alpha));
        }
        assert_eq!(cursor, glass.end, "incomplete edited labels");
        cases.push(Case {
            name,
            path,
            digest,
            rows,
            glass,
            config,
            clamp,
            tolerance,
            clamped,
            bands,
        });
    }
    assert_eq!(cases.len(), 5, "expected G03-1 through G03-5 on stdin");
    cases
}

fn ply_columns(c: &GaussianColumns) -> Vec<&Column<f32>> {
    c.centers
        .iter()
        .chain(&c.sh_dc)
        .chain(&c.sh_rest)
        .chain([&c.opacity_logits])
        .chain(&c.log_scales)
        .chain(&c.rotations_wxyz)
        .collect()
}

#[derive(Default)]
struct Score {
    changed: usize,
    clipped: usize,
    clipped_rgba: [usize; 4],
    max_error: [f64; 4],
    outside_bits: u64,
    rest_bits: u64,
    forbidden_inside_bits: u64,
}

fn score(case: &Case, before: &Gaussians, after: &Gaussians, preview: &LocalTintPreview) -> Score {
    // Binary SH3 property order is frozen in benchmarks/m0/README.md.
    const WIDTH: usize = 59;
    const RED: usize = 3;
    const OPACITY: usize = 51;
    let mut record = [0u8; WIDTH * 4];
    let mut file = BufReader::new(File::open(&case.path).unwrap());
    file.seek(SeekFrom::End(-i64::from(case.rows) * record.len() as i64))
        .unwrap();
    let original = ply_columns(before.columns());
    let result = ply_columns(after.columns());
    assert_eq!((original.len(), result.len()), (WIDTH, WIDTH));
    assert!(
        before
            .active()
            .words()
            .chunks()
            .eq(after.active().words().chunks())
    );
    assert_eq!(after.active_count().unwrap(), case.rows as usize);
    let mut score = Score::default();
    let norm = (4.0 * std::f64::consts::PI).sqrt();
    let mut edits = preview.edits().iter();
    for row in 0..case.rows {
        file.read_exact(&mut record).unwrap();
        let selected = case.glass.contains(&row);
        let mut changed = false;
        let mut raw = [0.0; 4];
        let mut actual = [0.0; 4];
        for (i, bytes) in record.as_chunks::<4>().0.iter().enumerate() {
            let source = f32::from_le_bytes(*bytes);
            let old = original[i].get(row as usize).unwrap();
            let new = result[i].get(row as usize).unwrap();
            assert_eq!(
                source.to_bits(),
                old.to_bits(),
                "source mismatch row={row} column={i}"
            );
            let bits = u64::from((old.to_bits() ^ new.to_bits()).count_ones());
            changed |= bits != 0;
            if !selected {
                score.outside_bits += bits;
            } else if i != RED && i != OPACITY {
                score.forbidden_inside_bits += bits;
            }
            if (6..OPACITY).contains(&i) {
                score.rest_bits += bits;
            }
            if (RED..RED + 3).contains(&i) || i == OPACITY {
                let channel = if i == OPACITY { 3 } else { i - RED };
                raw[channel] = source;
                actual[channel] = new;
            }
        }
        if !selected {
            continue;
        }
        score.changed += usize::from(changed);
        let edit = edits.next().unwrap();
        assert_eq!(edit.row, row);
        for (i, value) in edit
            .sh_dc
            .into_iter()
            .chain([edit.opacity_logit])
            .enumerate()
        {
            assert_eq!(value.unwrap_or(raw[i]).to_bits(), actual[i].to_bits());
        }

        // Independent oracle: no domain color, activation or tint helpers.
        let base = |dc: f32| 0.5 + f64::from(dc) / norm;
        let red = base(raw[0]) * case.config.linear_rgb_gain[0];
        let clipped = red < case.clamp[0] || red > case.clamp[1];
        score.clipped += usize::from(clipped);
        score.clipped_rgba[0] += usize::from(clipped);
        assert_eq!(edit.clamped_rgb, [clipped, false, false]);
        let expected = [
            red.clamp(case.clamp[0], case.clamp[1]),
            base(raw[1]),
            base(raw[2]),
            case.config.alpha_gain / (1.0 + (-f64::from(raw[3])).exp()),
        ];
        let (_, label_red, label_alpha) = case
            .bands
            .iter()
            .find(|(ids, _, _)| ids.contains(&row))
            .unwrap();
        assert!(
            (expected[0] - label_red).abs() < 1e-12 && (expected[3] - label_alpha).abs() < 1e-12
        );
        let observed = [
            base(actual[0]),
            base(actual[1]),
            base(actual[2]),
            1.0 / (1.0 + (-f64::from(actual[3])).exp()),
        ];
        for (i, (want, got)) in expected.into_iter().zip(observed).enumerate() {
            let error = (want - got).abs();
            assert!(
                error <= case.tolerance,
                "row={row} channel={i} error={error}"
            );
            score.max_error[i] = score.max_error[i].max(error);
        }
    }
    assert!(edits.next().is_none());
    assert_eq!(score.clipped, case.clamped);
    assert_eq!(
        (
            score.outside_bits,
            score.rest_bits,
            score.forbidden_inside_bits
        ),
        (0, 0, 0)
    );
    score
}

fn millis(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn run(case: &Case) {
    let start = Instant::now();
    let options = GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world());
    let doc = read_gaussian_ply_path(&case.path, &options).unwrap();
    assert_eq!(doc.gaussians.sh_degree(), 3);
    assert_eq!(doc.active_count().unwrap(), case.rows as usize);
    let mut scene = Scene::default();
    let id = scene.insert(Object::Gaussians(doc.gaussians)).unwrap();
    let store = SceneStore::new(scene, 1, usize::MAX, |name| Metadata {
        name: name.into(),
        rev: 1,
    })
    .unwrap();
    let before = store.snapshot();
    let Object::Gaussians(original) = before.state().objects().get(id).unwrap() else {
        unreachable!()
    };
    let import_ms = millis(start);
    let start = Instant::now();
    let selection = SelectionIndex::at(&before, id, Domain::Gaussian)
        .unwrap()
        .explicit(case.glass.clone())
        .unwrap();
    let select_ms = millis(start);
    let start = Instant::now();
    let preview = preview_local_tint(&store, id, &selection, case.config).unwrap();
    let preview_ms = millis(start);
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    let start = Instant::now();
    let commit = commit_local_tint(&store, id, &preview).unwrap();
    let commit_ms = millis(start);
    let start = Instant::now();
    let after = store.snapshot();
    let Object::Gaussians(result) = after.state().objects().get(id).unwrap() else {
        unreachable!()
    };
    let stats = commit.stats;
    assert_eq!(stats, preview.stats());
    assert_eq!(stats.selected, case.glass.len());
    assert!(matches!(commit.outcome, Outcome::Committed { .. }));
    let s = score(case, original, result, &preview);
    assert_eq!(s.changed, stats.changed);
    assert_eq!(s.clipped, stats.clamped);
    assert_eq!(s.clipped_rgba, stats.clamped_rgba);
    let score_ms = millis(start);
    println!(
        "{} expected_ply_sha256={} rows={} selected={} changed={} max_error_rgba={:?} expected_clamped={} actual_clamped={} expected_rgba={:?} actual_rgba={:?} outside_bits={} rest_bits={} forbidden_inside_bits={} preview_commit=match import_ms={import_ms:.3} select_ms={select_ms:.3} preview_ms={preview_ms:.3} commit_ms={commit_ms:.3} score_ms={score_ms:.3}",
        case.name,
        case.digest,
        case.rows,
        stats.selected,
        s.changed,
        s.max_error,
        s.clipped,
        stats.clamped,
        s.clipped_rgba,
        stats.clamped_rgba,
        s.outside_bits,
        s.rest_bits,
        s.forbidden_inside_bits
    );
}

fn main() {
    let inputs = std::env::args_os()
        .nth(1)
        .expect("usage: verify_g03 <verified PLY directory> < g03.tsv");
    for case in cases(Path::new(&inputs)) {
        run(&case);
    }
}
