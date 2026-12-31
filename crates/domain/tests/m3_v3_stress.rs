use energon_core::{Column, PAGE_BYTES};
use energon_domain::{
    Axis, Field, Mesh, MeshColumns, Metadata, Object, Options, Scene, SceneStore, Step,
};
use std::time::Instant;

const GRID_X: usize = 2_500;
const GRID_Y: usize = 2_000;

fn percentile_ns(samples: &mut [u128], percentile: usize) -> u128 {
    samples.sort_unstable();
    let index = (samples.len() * percentile / 100).min(samples.len().saturating_sub(1));
    samples[index]
}

fn duplicate_mesh(faces: usize) -> Mesh {
    let corners: Vec<u32> = (0..faces).flat_map(|_| [0_u32, 1, 2]).collect();
    Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[0., 0., 0., 1.]),
            Column::from_slice(&[0., 1., 0., 0.]),
            Column::from_slice(&[0., 0., 1., 0.]),
        ],
        corner_vertices: Column::from_slice(&corners),
        ..Default::default()
    })
    .unwrap()
}

fn grid_mesh() -> Mesh {
    let vertices = (GRID_X + 1) * (GRID_Y + 1);
    let faces = GRID_X * GRID_Y * 2;
    let mut x = Vec::with_capacity(vertices);
    let mut y = Vec::with_capacity(vertices);
    let z = vec![0.0_f32; vertices];
    for row in 0..=GRID_Y {
        for column in 0..=GRID_X {
            x.push(column as f32);
            y.push(row as f32);
        }
    }
    x[0] -= 0.125;
    let mut corners = Vec::with_capacity(faces * 3);
    for row in 0..GRID_Y {
        let base = row * (GRID_X + 1);
        for column in 0..GRID_X {
            let a = (base + column) as u32;
            let b = a + 1;
            let c = a + (GRID_X + 1) as u32;
            let d = c + 1;
            corners.extend_from_slice(&[a, b, d, a, d, c]);
        }
    }
    debug_assert_eq!(corners.len() / 3, faces);
    Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&x),
            Column::from_slice(&y),
            Column::from_slice(&z),
        ],
        corner_vertices: Column::from_slice(&corners),
        ..Default::default()
    })
    .unwrap()
}

fn make_mesh(fixture: &str, faces: usize) -> Mesh {
    match fixture {
        "grid" | "regular-grid" => grid_mesh(),
        "duplicate" | "four-vertex" => duplicate_mesh(faces),
        other => panic!("unknown M3_FIXTURE {other:?}, expected duplicate or grid"),
    }
}

#[test]
fn percentile_is_computed_per_column() {
    let paired = [(1_u128, 2_u128), (2, 1)];
    let mut undo: Vec<_> = paired.iter().map(|pair| pair.0).collect();
    let mut redo: Vec<_> = paired.iter().map(|pair| pair.1).collect();
    assert_eq!(percentile_ns(&mut undo, 95), 2);
    assert_eq!(percentile_ns(&mut redo, 95), 2);
}

#[test]
#[ignore]
fn m3_hot_undo_probe() {
    let faces: usize = std::env::var("M3_FACES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000_000);
    let fixture = std::env::var("M3_FIXTURE").unwrap_or_else(|_| "duplicate".into());
    let warm: usize = std::env::var("M3_WARMUP")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let samples: usize = std::env::var("M3_SAMPLES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    assert!(samples > 0, "M3_SAMPLES must be positive");
    if fixture == "grid" || fixture == "regular-grid" {
        println!(
            "grid_definition=cells:{}x{} shared_vertices={} triangles={} first_point_x_delta=-0.125",
            GRID_X,
            GRID_Y,
            (GRID_X + 1) * (GRID_Y + 1),
            GRID_X * GRID_Y * 2
        );
    }
    let mesh = make_mesh(&fixture, faces);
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
    let baseline_usage = store.usage();
    let mut paired = Vec::with_capacity(samples);
    let mut head = commit;
    for i in 0..(warm + samples) {
        let start = Instant::now();
        let undo = store.undo(Some(head)).unwrap();
        let undo_ns = start.elapsed().as_nanos();
        head = undo.tx_id;
        let start = Instant::now();
        let redo = store.redo(Some(head)).unwrap();
        let redo_ns = start.elapsed().as_nanos();
        head = redo.tx_id;
        if i >= warm {
            assert_eq!(
                store.usage(),
                baseline_usage,
                "hot history must not grow storage"
            );
            let index = i - warm;
            println!("sample fixture={fixture} index={index} undo_ns={undo_ns} redo_ns={redo_ns}");
            paired.push((undo_ns, redo_ns));
        }
    }
    let mut undo_samples: Vec<_> = paired.iter().map(|pair| pair.0).collect();
    let mut redo_samples: Vec<_> = paired.iter().map(|pair| pair.1).collect();
    let undo_p50 = percentile_ns(&mut undo_samples, 50);
    let undo_p95 = percentile_ns(&mut undo_samples, 95);
    let redo_p50 = percentile_ns(&mut redo_samples, 50);
    let redo_p95 = percentile_ns(&mut redo_samples, 95);
    let undo_max = paired.iter().map(|pair| pair.0).max().unwrap();
    let redo_max = paired.iter().map(|pair| pair.1).max().unwrap();
    println!(
        "faces={faces} fixture={fixture} warmup_pairs={warm} measured_pairs={samples} undo_us_p50={} undo_us_p95={} undo_us_max={} redo_us_p50={} redo_us_p95={} redo_us_max={} usage={:?} usage_stable=true path=root_switch_incremental_cow",
        undo_p50 as f64 / 1000.,
        undo_p95 as f64 / 1000.,
        undo_max as f64 / 1000.,
        redo_p50 as f64 / 1000.,
        redo_p95 as f64 / 1000.,
        redo_max as f64 / 1000.,
        store.usage()
    );
}
