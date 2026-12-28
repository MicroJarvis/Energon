//! True G2/G3 replay on hardware. The separate Python judge knows only A3
//! geometry, labels, the published PNG and raw readbacks from the new passes.
use energon_core::{Column, Handle, PAGE_BYTES};
use energon_domain::{
    Axis, Field, FrameMetadata, GaussianColumns, GaussianPlyImportOptions, Gaussians, Mat3, Mat4,
    Mesh, MeshColumns, Metadata, Object, Options, Scene, SceneStore, SourceTransform, Step,
    read_gaussian_ply_path, read_mesh_ply_bytes,
    selection::{Domain, FrozenSelection, SelectionIndex},
};
use energon_gpu::{
    GaussianMode, GaussianRequest, Headless, Projection,
    four_view::{Limits, Manifest, Request, Views, x02_cameras},
};
use std::{fs, path::PathBuf, process::Command};

const LIMITS: Limits = Limits {
    upload_bytes: 32_000_000,
    tile_references: 1_000_000,
};

struct Samples(PathBuf);

impl Drop for Samples {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn store(mesh: Mesh, g: Gaussians) -> (SceneStore, Handle, Handle) {
    let mut scene = Scene::default();
    let m = scene.insert(Object::Mesh(mesh)).unwrap();
    let g = scene.insert(Object::Gaussians(g)).unwrap();
    let store = SceneStore::new(scene, 9, 256 << 20, |id| Metadata {
        name: id.into(),
        rev: if id == "m1" { 4 } else { 7 },
    })
    .unwrap();
    (store, m, g)
}

fn request(mesh: Handle, selection: &FrozenSelection) -> Request<'_> {
    Request {
        scene_rev: 9,
        mesh,
        mesh_rev: 4,
        selection,
        cameras: x02_cameras(),
    }
}

fn edit(store: &SceneStore, id: Handle, rev: u64) {
    let mut batch = store
        .begin(
            Options {
                if_rev: Some(9),
                reserve_bytes: PAGE_BYTES,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(id, rev)],
        )
        .unwrap();
    batch
        .step(|e| {
            let field = Field::Position(Axis::X);
            let x = e.read(field, 0)?;
            e.write(field, 0, x + 0.01)
        })
        .unwrap();
    batch.commit().unwrap();
    assert_eq!(store.snapshot().state().metadata(id).unwrap().rev, rev + 1);
}

fn rejected(views: &Views<'_>, old: &Manifest, code: &str) -> usize {
    let mut count = 0;
    for slot in 0..4 {
        let x = slot % 2 * 384;
        let y = slot / 2 * 384;
        let reference = old.reference(slot).unwrap();
        assert_eq!(
            views
                .select(reference, [x, y, x + 384, y + 384])
                .unwrap_err()
                .code(),
            code
        );
        assert_eq!(
            views
                .pixel(reference, [x + 192, y + 192])
                .unwrap_err()
                .code(),
            code
        );
        count += 2;
    }
    count
}

#[test]
#[ignore = "requires Python 3 and hardware Metal or Vulkan"]
fn x02_published_manifest_replay() {
    let mut gpu = Headless::open().unwrap();
    for variant in 1..=5 {
        let name = format!("X02-{variant}");
        let dir = std::env::temp_dir().join(format!("energon-g4-{}-{variant}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let samples = Samples(dir.clone());
        let judge = |action: &str| {
            let result = Command::new("python3")
                .args(["-I", "-B", "tests/four_view.py", action])
                .arg(&dir)
                .arg(&name)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8(result.stdout).unwrap()
        };
        let labels: Vec<u32> = judge("generate")
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        let mesh = read_mesh_ply_bytes(
            &fs::read(dir.join(format!("{name}-mesh.ply"))).unwrap(),
            &SourceTransform::identity(),
        )
        .unwrap();
        let gs = read_gaussian_ply_path(
            &dir.join(format!("{name}.ply")),
            &GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world()),
        )
        .unwrap()
        .gaussians;
        assert_eq!(
            (
                mesh.faces().iter().unwrap().count(),
                gs.active_count().unwrap()
            ),
            (100_000, 300_000)
        );
        let (store, m, g) = store(mesh, gs);
        let root = store.snapshot();
        let index = SelectionIndex::at(&root, g, Domain::Gaussian).unwrap();
        let selection = index.explicit(labels[0]..labels[1]).unwrap();
        let marker = index.explicit([labels[2]]).unwrap();
        let mut views = Views::new(&store).unwrap();
        let req = request(m, &selection);
        let original = views.render(&mut gpu, req, LIMITS).unwrap();
        let path = dir.join("out.png");
        let written = original.write_png(&path).unwrap();
        assert_eq!(written as u64, fs::metadata(&path).unwrap().len());
        fs::write(dir.join("original.rgba"), &original.rgba).unwrap();
        print!("{}", judge("decode"));
        let saved =
            Manifest::from_json(&fs::read_to_string(dir.join("decoded.json")).unwrap()).unwrap();
        assert_eq!(saved, original.manifest);
        let replay = views.replay(&mut gpu, &saved, LIMITS).unwrap();
        assert_eq!(fs::read(dir.join("decoded.rgba")).unwrap(), replay.rgba);
        for (i, layer) in replay.layers.iter().enumerate() {
            let mesh = &layer.mesh.pixels;
            let gauss = &layer.gaussians;
            assert_eq!(layer.mesh.camera, gauss.camera);
            let mask: Vec<_> = mesh.depth.iter().map(|&z| u8::from(z < 1.)).collect();
            fs::write(dir.join(format!("{i}.mesh")), mask).unwrap();
            fs::write(
                dir.join(format!("{i}.selection")),
                gauss.selection_mask.as_ref().unwrap(),
            )
            .unwrap();
            // Only change selection membership to isolate the labelled point.
            let single = gpu
                .render_gaussians_root(
                    &root,
                    GaussianRequest {
                        revision: 9,
                        object: "g1",
                        camera: saved.cameras()[i],
                        mode: GaussianMode::Selection,
                        selection: Some(&marker),
                        heatmap: None,
                        upload_budget: LIMITS.upload_bytes,
                        max_tile_references: LIMITS.tile_references,
                    },
                )
                .unwrap();
            fs::write(
                dir.join(format!("{i}.marker")),
                single.selection_mask.unwrap(),
            )
            .unwrap();
        }
        print!("{}", judge("verify"));
        let live = replay.manifest.clone();
        let front = live.reference(0).unwrap();
        let hits = views.select(front, [0, 0, 384, 384]).unwrap();
        assert!(!hits.members().is_empty());
        assert!(
            hits.members()
                .iter()
                .all(|v| (labels[0]..labels[1]).contains(&v))
        );
        let mut count = rejected(&views, &saved, "stale_view");
        let mut turned = req;
        turned.cameras.rotate_left(1);
        let next = views
            .render(&mut gpu, turned, LIMITS)
            .unwrap()
            .manifest
            .clone();
        count += rejected(&views, &live, "stale_view");
        if variant % 2 == 0 {
            edit(&store, g, 7);
        } else {
            edit(&store, m, 4);
        }
        count += rejected(&views, &next, "stale_rev");
        assert_eq!(
            views.replay(&mut gpu, &next, LIMITS).err().unwrap().code(),
            "stale_rev"
        );
        assert_eq!(count, 24);
        drop(samples);
        assert!(!dir.exists());
        println!(
            "{name} fresh={} stale={count}/24 cleaned=true",
            hits.members().len()
        );
    }
}

// Rotate the world about the optical axis, then project into a 90 degree
// perspective tile. Mesh at d=8, splat layers at d=7,8,9. Row 0 is dead.
#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn rotated_perspective_depth_picking_and_seams() {
    let mut camera = x02_cameras()[0];
    camera.projection = Projection::Perspective {
        fov_y_radians: std::f64::consts::FRAC_PI_2,
    };
    camera.world_to_view = Mat4::from_linear_translation(
        Mat3::from_rows([[0.8, 0.6, 0.], [-0.6, 0.8, 0.], [0., 0., 1.]]),
        [0., 0., -8.],
    );
    let point = |x: f32, y: f32, d: f32| {
        let u = (x + 0.5 - 192.) * d / 192.;
        let v = (192. - y - 0.5) * d / 192.;
        [0.8 * u - 0.6 * v, 0.6 * u + 0.8 * v, 8. - d]
    };
    let columns = |points: &[[f32; 3]]| {
        std::array::from_fn(|axis| {
            Column::from_slice(&points.iter().map(|p| p[axis]).collect::<Vec<_>>())
        })
    };
    let mesh = Mesh::new(MeshColumns {
        positions: columns(&[
            point(100., 100., 8.),
            point(100., 284., 8.),
            point(284., 284., 8.),
            point(284., 100., 8.),
        ]),
        corner_vertices: Column::from_slice(&[0, 1, 2, 0, 2, 3]),
        ..Default::default()
    })
    .unwrap();
    let points = [
        point(0., 0., 7.),
        point(192., 192., 7.),
        point(192., 192., 9.),
        point(224., 192., 8.),
        point(256., 192., 9.),
        point(383., 192., 7.),
        point(0., 192., 7.),
        point(288., 192., 8.),
    ];
    let col = |v| Column::filled(points.len(), v);
    let mut logits = [10.; 8];
    logits[1] = 3f32.ln(); // 0.75 red in front of the blue-tinted mesh
    let mut cloud = Gaussians::new(
        0,
        GaussianColumns {
            centers: columns(&points),
            log_scales: std::array::from_fn(|_| col(-3.5)),
            rotations_wxyz: [col(1.), col(0.), col(0.), col(0.)],
            opacity_logits: Column::from_slice(&logits),
            sh_dc: std::array::from_fn(|_| col(0.)),
            ..Default::default()
        },
    )
    .unwrap();
    cloud.delete(0).unwrap();
    let mut scene = Scene::default();
    let unrelated = scene.insert(Object::Mesh(mesh.clone())).unwrap();
    let m = scene.insert(Object::Mesh(mesh)).unwrap();
    let g = scene.insert(Object::Gaussians(cloud)).unwrap();
    let store = SceneStore::new(scene, 9, 32 << 20, |id| Metadata {
        name: id.into(),
        rev: 4,
    })
    .unwrap();
    let root = store.snapshot();
    let selection = SelectionIndex::at(&root, g, Domain::Gaussian)
        .unwrap()
        .explicit([7, 6, 5, 4, 3, 1])
        .unwrap();
    let mut views = Views::new(&store).unwrap();
    let mut gpu = Headless::open().unwrap();
    let req = Request {
        cameras: [camera; 4],
        ..request(m, &selection)
    };
    let frame = views.render(&mut gpu, req, LIMITS).unwrap();
    let manifest = Manifest::from_json(&frame.manifest.to_json()).unwrap();
    let a = manifest.reference(0).unwrap();
    let mut expired = a;
    expired.instance ^= 1;
    let mut foreign = a;
    foreign.session += 1;
    let b = manifest.reference(1).unwrap();
    let pixel = |x: usize| &frame.rgba[(192 * 768 + x) * 4..(192 * 768 + x + 1) * 4];
    // Linear (0.875,0.125,0.25) converted to sRGB. The opaque gray
    // unselected point behind the mesh must contribute nothing.
    for (&channel, want) in pixel(192).iter().zip([240, 99, 137, 255]) {
        assert!(channel.abs_diff(want) <= 1, "{:?}", pixel(192));
    }
    for x in [224, 256] {
        let i = 192 * 384 + x;
        assert_eq!(
            pixel(x),
            &frame.layers[0].mesh.pixels.rgba[i * 4..i * 4 + 4]
        );
        assert_eq!(
            frame.layers[0].gaussians.selection_mask.as_ref().unwrap()[i],
            1
        );
    }
    for old in [expired, foreign] {
        assert_eq!(
            views.pixel(old, [192, 192]).unwrap_err().code(),
            "stale_view"
        );
    }
    assert_eq!(views.pixel(a, [192, 192]).unwrap(), Some(1));
    assert_eq!(views.pixel(a, [224, 192]).unwrap(), None);
    assert_eq!(views.pixel(a, [256, 192]).unwrap(), None);
    assert_eq!(views.pixel(a, [288, 192]).unwrap(), Some(7));
    assert_eq!(views.pixel(a, [383, 192]).unwrap(), Some(5));
    assert_eq!(views.pixel(b, [384, 192]).unwrap(), Some(6));
    assert!(views.pixel(a, [384, 192]).is_err());
    assert!(views.pixel(a, [usize::MAX, 0]).is_err());
    for rect in [
        [383, 191, 385, 193],
        [0, 383, 1, 385],
        [0, 0, 0, 1],
        [5, 0, 1, 1],
    ] {
        assert!(views.select(a, rect).is_err());
    }
    let selected = views.select(a, [0, 0, 384, 384]).unwrap();
    assert_eq!(selected.members().iter().collect::<Vec<_>>(), [1, 5, 6, 7]);
    assert_eq!(selected.view().unwrap().view_rev, a.view_rev);
    // A failed update publishes neither pixels nor a revision.
    let mut bad = req;
    bad.cameras[3].width = 383;
    assert_eq!(
        views.render(&mut gpu, bad, LIMITS).err().unwrap().code(),
        "invalid_camera"
    );
    assert_eq!(views.pixel(a, [192, 192]).unwrap(), Some(1));
    for key in ["mesh_rev", "gaussian_rev"] {
        let changed = manifest
            .to_json()
            .replace(&format!("\"{key}\":4"), &format!("\"{key}\":5"));
        let mismatched = Manifest::from_json(&changed).unwrap();
        assert_eq!(
            views
                .replay(&mut gpu, &mismatched, LIMITS)
                .err()
                .unwrap()
                .code(),
            "stale_rev"
        );
    }
    let mut other = Views::new(&store).unwrap();
    let imported = other.replay(&mut gpu, &manifest, LIMITS).unwrap();
    assert_ne!(imported.manifest.reference(0).unwrap().camera, a.camera);
    assert_eq!(rejected(&other, &manifest, "stale_view"), 8);
    edit(&store, unrelated, 4);
    assert_eq!(rejected(&views, &manifest, "stale_rev"), 8);
}
