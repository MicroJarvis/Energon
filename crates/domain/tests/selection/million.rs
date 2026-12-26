use super::*;
use std::time::Instant;

// Recreate just the G02-1 centers from generate.py (room s=1), in canonical
// meters. The oracle below uses manifest.json ID ranges, never a position test.
fn point(id: usize) -> [f32; 3] {
    let [x, y, z] = match id {
        0..=7 => [
            [-200, 0, 0],
            [0, 0, 0],
            [-100, -100, 0],
            [-100, 100, 0],
            [-100, 0, -100],
            [-100, 0, 100],
            [1, 0, 0],
            [-201, 0, 0],
        ][id],
        8..=15 => [
            [-200, 0][id / 4 % 2],
            [-100, 100][id / 2 % 2],
            [-100, 100][id % 2],
        ],
        _ => {
            let n = (id - 16) as i32;
            [
                -243 + 3 * (n % 100),
                -150 + 3 * (n / 100 % 100),
                -150 + 3 * (n / 10000),
            ]
        }
    };
    [(100 + x) as f32 / 100., z as f32 / 100., -y as f32 / 100.]
}

#[test]
fn g02_million_exact_ids_and_g01_protected_range() {
    const N: usize = 1_000_000;
    let mut columns = gs_columns(N);
    // G01-5 manifest labels: dim canopy [930000,940000), protected
    // [940000,950000), noise / allowed manual IDs [950000,1000000).
    // Overlay synthetic low logits for all three bands on the G02 centers.
    for start in (0..N).step_by(PAGE_LEN) {
        let end = (start + PAGE_LEN).min(N);
        for (axis, column) in columns.centers.iter_mut().enumerate() {
            let page: Vec<_> = (start..end).map(|i| point(i)[axis]).collect();
            column.write(start, &page).unwrap();
        }
        let logits: Vec<_> = (start..end)
            .map(|i| if i >= 930000 { -4. } else { 0. })
            .collect();
        columns.opacity_logits.write(start, &logits).unwrap();
    }
    let mut scene = Scene::default();
    let g = scene
        .insert(Object::Gaussians(Gaussians::new(0, columns).unwrap()))
        .unwrap();
    let store = store(scene);
    let root = store.snapshot();
    let usage = store.usage();
    let mut idx = SelectionIndex::at(&root, g, Gaussian).unwrap();
    let pages = N.div_ceil(PAGE_LEN);
    let mask = N.div_ceil(64) * 8;
    assert_eq!(
        usage,
        ((14 * pages + N.div_ceil(32 * PAGE_LEN)) * PAGE_BYTES, 0)
    );
    for run in ["cold", "warm"] {
        let start = Instant::now();
        let keep = idx.preview(&unit_box()).unwrap();
        let elapsed = start.elapsed();
        let expected = (0..1_000_000u32).filter(|&id| {
            if id < 16 {
                return !matches!(id, 6 | 7);
            }
            let n = id - 16;
            (15..82).contains(&(n % 100))
                && (17..84).contains(&(n / 100 % 100))
                && (17..84).contains(&(n / 10000))
        });
        assert!(keep.members().iter().eq(expected));
        assert_eq!(keep.members().len(), 300777);
        assert_eq!(idx.index_payload_bytes(), pages * 48);
        assert_eq!(keep.members().payload_bytes(), mask);
        eprintln!(
            "G02-1 {run} {elapsed:?} rows={} input_pages_bytes={} index_bytes={} result_bytes={mask}",
            keep.members().len(),
            usage.0,
            idx.index_payload_bytes()
        );
    }
    let protected = And(
        Compare(Row, Ge, 940000.).into(),
        Compare(Row, Lt, 950000.).into(),
    );
    let low = Compare(Opacity, Lt, 0.05);
    // The explicit ID restriction exercises the manual boundary, not F4 detection.
    let restricted = And(low.clone().into(), Compare(Row, Ge, 940000.).into());
    let pred = Difference(restricted.into(), protected.clone().into());
    let start = Instant::now();
    let selected = idx.preview(&pred).unwrap();
    let elapsed = start.elapsed();
    assert!(selected.members().iter().eq(950000..1000000));
    assert_eq!(selected.members().payload_bytes(), 0); // inline span
    let protection = idx.preview(&protected).unwrap();
    assert!(protection.members().iter().eq(940000..950000));
    let broad = idx
        .preview(&Difference(low.into(), protected.into()))
        .unwrap();
    assert!(
        broad
            .members()
            .iter()
            .eq((930000..940000).chain(950000..1000000))
    );
    let overlap = idx
        .combine(&selected, SetOp::Intersection, &protection)
        .unwrap();
    assert!(matches!(
        idx.resolve(&overlap, Write::RequireNonEmpty),
        Err(EmptySelection)
    ));
    let manual = idx.explicit(950000..1000000).unwrap();
    assert!(matches!(
        idx.explicit([1000000]),
        Err(Storage(StorageError::OutOfBounds))
    ));
    assert!(manual.members().iter().eq(selected.members().iter()));
    assert_eq!(manual.members().payload_bytes(), 0);
    assert_eq!(idx.explicit(0..50001).unwrap().members().len(), 50001);
    assert_eq!(idx.index_payload_bytes(), pages * (48 + 16 + 16));
    eprintln!(
        "G01-5 synthetic {elapsed:?} rows={} index_bytes={} query_mask_bound_bytes={}",
        selected.members().len(),
        idx.index_payload_bytes(),
        3 * mask
    );
    assert_eq!(store.usage(), usage);
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
}
