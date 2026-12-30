use energon_core::{Column, PAGE_BYTES};
use energon_domain::{
    Axis, Field, Mesh, MeshColumns, Metadata, Object, Options, Scene, SceneStore, Step,
};
use std::time::Instant;

#[test]
#[ignore]
fn m3_hot_undo_probe() {
    let faces: usize = std::env::var("M3_FACES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000_000);
    let corners: Vec<u32> = (0..faces).flat_map(|_| [0u32, 1, 2]).collect();
    let mesh = Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[0., 0., 0., 1.]),
            Column::from_slice(&[0., 1., 0., 0.]),
            Column::from_slice(&[0., 0., 1., 0.]),
        ],
        corner_vertices: Column::from_slice(&corners),
        ..Default::default()
    })
    .unwrap();
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(mesh)).unwrap();
    let store = SceneStore::new(scene, 0, usize::MAX, |name| Metadata {
        name: name.into(),
        rev: 1,
    })
    .unwrap();
    let mut batch = store
        .begin(
            Options {
                if_rev: Some(0),
                reserve_bytes: PAGE_BYTES,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(id, 1)],
        )
        .unwrap();
    batch
        .step(|e| {
            let x = e.read(Field::Position(Axis::X), 0)?;
            e.write(Field::Position(Axis::X), 0, x + 1.)
        })
        .unwrap();
    let commit = batch.commit_with_id().unwrap().1.unwrap();
    let warm = 10usize;
    let samples = 100usize;
    let baseline_usage = store.usage();
    let mut times = Vec::with_capacity(samples);
    let mut head = commit;
    for i in 0..(warm + samples) {
        let start = Instant::now();
        let undo = store.undo(Some(head)).unwrap();
        let elapsed = start.elapsed().as_nanos();
        head = undo.tx_id;
        let start = Instant::now();
        let redo = store.redo(Some(head)).unwrap();
        let elapsed2 = start.elapsed().as_nanos();
        head = redo.tx_id;
        if i >= warm {
            assert_eq!(
                store.usage(),
                baseline_usage,
                "hot history must not grow storage"
            );
            times.push((elapsed, elapsed2));
        }
    }
    times.sort_unstable();
    let p = |q: usize| times[(times.len() * q / 100).min(times.len() - 1)];
    println!(
        "faces={faces} undo_us_p50={} undo_us_p95={} undo_us_max={} redo_us_p95={} usage={:?} usage_stable=true path=root_switch_incremental_cow",
        times[times.len() / 2].0 as f64 / 1000.,
        p(95).0 as f64 / 1000.,
        times.iter().map(|x| x.0).max().unwrap() as f64 / 1000.,
        p(95).1 as f64 / 1000.,
        store.usage()
    );
}
