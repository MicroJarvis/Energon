//! X01-sized geodesic P1 field and real hidden cold SH pages.
use super::*;
use energon_domain::{
    Mesh, MeshColumns, Metadata, Object, Options, Scene, SceneStore, Step, StorageError,
};
use std::{fs, sync::Arc, time::Instant};

const N: usize = 1_000_000;
const W: usize = 401;
const TOP: usize = 250 * W;
const V: usize = TOP + W;

// Each plane and page has a distinct, exactly representable payload.
fn value(component: usize, page: usize) -> f32 {
    ((component + 1) * 512 + page) as f32 / 32768.
}

fn fixture() -> (Gaussians, Vec<Differential>) {
    let points: Vec<_> = (0..V)
        .map(|i| [(i % W) as f32 / 1000., (i / W) as f32 / 500., 0.])
        .collect();
    let triangles: Vec<_> = (0..TOP as u32)
        .filter(|&i| i as usize % W != W - 1)
        .flat_map(|i| {
            let j = i + W as u32;
            [[i, i + 1, j], [i + 1, j + 1, j]]
        })
        .collect();
    assert_eq!(triangles.len(), 200_000);
    let positions = |n| {
        from_fn(|k| {
            Column::from_slice(
                &(0..n)
                    .map(|row: usize| points[row % V][k])
                    .collect::<Vec<_>>(),
            )
        })
    };
    let mesh = Mesh::new(MeshColumns {
        positions: positions(V),
        corner_vertices: Column::from_slice(triangles.as_flattened()),
        ..Default::default()
    })
    .unwrap();
    // Share identical constant planes to stay below the 192 MiB history cap
    // while keeping all 45 directional planes physically distinct.
    let centers = positions(N);
    let zero = centers[2].clone();
    let one = Column::filled(N, 1.);
    let scale = Column::filled(N, -5.);
    let mut cols = GaussianColumns {
        centers,
        sh_dc: from_fn(|_| zero.clone()),
        rotations_wxyz: [one.clone(), zero.clone(), zero.clone(), zero],
        log_scales: from_fn(|_| scale.clone()),
        opacity_logits: one,
        sh_rest: vec![Column::default(); 45],
    };
    for (j, col) in cols.sh_rest.iter_mut().enumerate() {
        for page in 0..N.div_ceil(PAGE_LEN) {
            let len = PAGE_LEN.min(N - page * PAGE_LEN);
            col.extend_from_slice(&vec![value(j, page); len]).unwrap();
        }
    }
    let g = Gaussians::new(3, cols).unwrap();
    let controls = (TOP as u32..V as u32).collect::<Vec<_>>();
    let fixed = (0..W as u32).collect::<Vec<_>>();
    let weights = WeightField::mesh(
        &mesh,
        Constraints {
            mode: Mode::Geodesic,
            radius_m: 0.75,
            controls: &controls,
            fixed: &fixed,
        },
    )
    .unwrap();
    let (s, c) = 10_f64.to_radians().sin_cos();
    let r = Mat3::from_rows([[1., 0., 0.], [0., c, -s], [0., s, c]]);
    let field = LocalField {
        field: Field::Affine(Affine::rigid(r, [0.; 3]).unwrap()),
        weights: &weights,
    };
    // Repeated centres have identical coordinates and chart, so evaluate
    // the expensive exact differential once per distinct bound vertex.
    let samples = (0..V as u32)
        .map(|v| field.center(&g, v, Some(v)).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(samples[0], Differential::IDENTITY);
    assert_eq!(samples[TOP].f, r);
    (g, samples)
}

#[test]
#[ignore = "million SH3, 200k proxy faces, real 144 MiB cold threshold"]
fn x01_cold_sh3() {
    let start = Instant::now();
    let (g, samples) = fixture();
    let prepared = start.elapsed();
    let dir = std::env::temp_dir().join(format!("p3-cold-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut scene = Scene::default();
    let id = scene.insert(Object::Gaussians(g.clone())).unwrap();
    let store = SceneStore::new_with_spill_dir(
        scene,
        1,
        usize::MAX,
        |name| Metadata {
            name: name.into(),
            rev: 1,
        },
        Some(dir.clone()),
    )
    .unwrap();
    let mut edit = store
        .begin(
            Options {
                if_rev: Some(1),
                reserve_bytes: 0,
                budget_bytes: 0,
            },
            &[Step::On(id, 1)],
        )
        .unwrap();
    edit.step(|e| {
        e.set_visible(false);
        Ok(())
    })
    .unwrap();
    edit.commit().unwrap();
    store.flush_spills().unwrap();
    let root = store.snapshot();
    let files = store.cold_stats().0;
    let mut cold_sh = 0;
    let mut target = None;
    for file in fs::read_dir(&dir).unwrap() {
        let path = file.unwrap().path();
        let data = fs::read(&path).unwrap();
        let tag = (f32::from_ne_bytes(data[..4].try_into().unwrap()) * 32768.) as usize;
        let page = tag % 512;
        if (1..=45).contains(&(tag / 512))
            && page < N / PAGE_LEN
            && data.as_chunks::<4>().0.iter().all(|x| x == &data[..4])
        {
            cold_sh += 1;
            if page > 0 && target.as_ref().is_none_or(|&(p, _, _)| page < p) {
                target = Some((page, path, data));
            }
        }
    }
    assert!(cold_sh > 1);
    let (page, path, data) = target.unwrap();
    let mut corrupt = data.clone();
    corrupt[0] ^= 1;
    for fault in [StorageError::ColdIo, StorageError::ColdCorrupt] {
        if fault == StorageError::ColdIo {
            fs::remove_file(&path).unwrap();
        } else {
            fs::write(&path, &corrupt).unwrap();
        }
        let mut visited = 0;
        let result = rotate_sh(&g, |row| {
            visited += 1;
            Ok(samples[row as usize % V])
        });
        assert_eq!(result.err(), Some(Error::Storage(fault)));
        assert_eq!(visited, page * PAGE_LEN);
        assert!(Arc::ptr_eq(&root, &store.snapshot()));
        fs::write(&path, &data).unwrap();
        assert_eq!(g.sh_rest(TOP as u32, 0).unwrap(), value(0, TOP / PAGE_LEN));
    }
    let batch = Instant::now();
    let mut rows = 0;
    let out = rotate_sh(&g, |row| {
        rows += 1;
        Ok(samples[row as usize % V])
    })
    .unwrap();
    let elapsed = batch.elapsed();
    assert_eq!(rows, N);
    let mut changed = 0;
    for (j, col) in out.columns().sh_rest.iter().enumerate() {
        for (page, data) in col.chunks().enumerate() {
            for (offset, x) in data.unwrap().into_iter().enumerate() {
                assert!(x.is_finite());
                let differs = x != value(j, page);
                if (page * PAGE_LEN + offset) % V < W {
                    assert!(!differs);
                }
                changed += usize::from(differs);
            }
        }
    }
    assert!(changed > 30 * N);
    for row in [0, 1, TOP, TOP / 2, PAGE_LEN - 1, PAGE_LEN, N - 1] {
        let input = bits(&g, row as u32);
        let output = bits(&out, row as u32);
        assert_eq!(input[..3], output[..3]);
        let r = right_polar(&samples[row % V]).unwrap().0;
        let eval = |bits: &[u32], d| {
            bits.iter()
                .zip(basis(d))
                .map(|(&x, y)| f64::from(f32::from_bits(x)) * y)
                .sum::<f64>()
        };
        for (a, b) in input[3..]
            .as_chunks::<15>()
            .0
            .iter()
            .zip(output[3..].as_chunks::<15>().0.iter())
        {
            let d = [0., 0.6, 0.8];
            assert!((eval(a, r.transpose().mul_vec3(d)) - eval(b, d)).abs() < 2e-7);
        }
    }
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
    println!(
        "X01 rows={rows} changed_coeffs={changed} cold={files} cold_sh={cold_sh} fault_page={page} missing+corrupt+retry=ok prep={prepared:?} batch={elapsed:?} total={:?}",
        start.elapsed()
    );
    drop((out, g, root, store));
    fs::remove_dir(dir).unwrap();
}
