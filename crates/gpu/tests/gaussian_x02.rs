//! Frozen A3 selection union, independent of opacity early termination.
use energon_domain::{
    FrameMetadata, GaussianPlyImportOptions, Mat4, Object, Scene, SceneSnapshot,
    read_gaussian_ply_bytes,
    selection::{Domain, SelectionIndex},
};
use energon_gpu::{
    Camera, Headless, Projection,
    gaussian::{GaussianMode, GaussianRequest},
};
use std::process::Command;

#[test]
#[ignore = "requires Python 3 and a hardware Metal or Vulkan adapter"]
fn x02_sh3_selection_and_landmark() {
    let mut gpu = Headless::open().unwrap();
    for variant in 1..=5 {
        let output = Command::new("python3")
            .args(["-I", "-B", "tests/gaussian_x02.py", &variant.to_string()])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut rows = output.stdout.splitn(5, |b| *b == b'\n');
        let views: [_; 4] = std::array::from_fn(|_| {
            let values: Vec<f64> = std::str::from_utf8(rows.next().unwrap())
                .unwrap()
                .split_whitespace()
                .map(|v| v.parse().unwrap())
                .collect();
            let world_to_view = Mat4::from_cols(std::array::from_fn(|i| {
                std::array::from_fn(|j| values[i * 4 + j])
            }));
            let camera = Camera {
                width: 384,
                height: 384,
                near_m: 1.,
                far_m: 17.,
                world_to_view,
                projection: Projection::Orthographic { height_m: 6. },
            };
            let labels: [f64; 6] = values[16..].try_into().unwrap();
            (camera, labels)
        });
        let doc = read_gaussian_ply_bytes(
            rows.next().unwrap(),
            &GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world()),
        )
        .unwrap();
        drop(output);
        let origin_m = doc.source_transform.unwrap().origin_shift();
        let mut scene = Scene::default();
        let id = scene.insert(Object::Gaussians(doc.gaussians)).unwrap();
        let index = SelectionIndex::new(&scene, id, Domain::Gaussian).unwrap();
        let selection = index.explicit(0..100_000).unwrap();
        let landmark = index.explicit([0]).unwrap();
        let snapshot = SceneSnapshot::new(7, scene);
        for ((camera, [l, t, r, b, mx, my]), name) in
            views.into_iter().zip(["front", "right", "back", "left"])
        {
            let request = GaussianRequest {
                revision: 7,
                object: "g1",
                camera,
                mode: GaussianMode::Selection,
                heatmap: None,
                selection: Some(&selection),
                upload_budget: 24_000_000,
                max_tile_references: 1_000_000,
            };
            let frame = gpu.render_gaussians(&snapshot, request).unwrap();
            assert_eq!(frame.origin_m, origin_m);
            assert_eq!(
                (
                    frame.source_sh_degree,
                    frame.active_rows,
                    frame.projected_rows
                ),
                (3, 300_000, 300_000)
            );
            let refs = match name {
                "left" | "right" => 587_700,
                _ if variant % 2 == 0 => 530_760,
                _ => 524_200,
            };
            assert_eq!(frame.tile_references, refs);
            assert_eq!(
                frame.upload_bytes,
                80 + 64 * 300_000 + 4 * (24 * 24 + 1 + u64::from(refs))
            );
            let mask = frame.selection_mask.unwrap();
            let mut intersection = 0;
            let mut union = 0;
            for (i, &hit) in mask.iter().enumerate() {
                let x = (i % 384) as f64;
                let y = (i / 384) as f64;
                let expected = (l..r).contains(&x) && (t..b).contains(&y);
                intersection += u32::from(expected && hit == 1);
                union += u32::from(expected || hit == 1);
            }
            let iou = f64::from(intersection) / f64::from(union);
            assert!(iou >= 0.98);
            let p = (my as usize * 384 + mx as usize) * 4;
            let rgb = &frame.pixels.rgba[p..p + 3];
            assert!(rgb[0] >= 254 && rgb[1] < 10 && rgb[2] < 10, "{rgb:?}");
            let single = gpu
                .render_gaussians(
                    &snapshot,
                    GaussianRequest {
                        selection: Some(&landmark),
                        ..request
                    },
                )
                .unwrap();
            let hits: Vec<_> = single
                .selection_mask
                .unwrap()
                .into_iter()
                .enumerate()
                .filter_map(|(i, hit)| (hit == 1).then_some(i))
                .collect();
            assert_eq!(hits.len(), 9);
            let x = hits.iter().map(|i| i % 384).sum::<usize>() as f64 / 9. + 0.5;
            let y = hits.iter().map(|i| i / 384).sum::<usize>() as f64 / 9. + 0.5;
            let error = (x - mx).hypot(y - my);
            assert!(error <= 1.);
            println!(
                "X02-{variant} {name} {:?} refs={} mask={intersection}/{union} IoU={iou} landmark={error}px bytes={} full_us={} single_us={}",
                frame.backend,
                frame.tile_references,
                frame.upload_bytes,
                frame.elapsed.as_micros(),
                single.elapsed.as_micros()
            );
        }
    }
}
