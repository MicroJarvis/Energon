//! G04's full-SH production render, with an independent PNG decoder.
use crate::{Camera, Headless, Projection, four_view};
use energon_core::Column;
use energon_domain::{
    GaussianColumns, Gaussians, Mat3, Mat4, Object, QuaternionWxyz, Scene,
    deform::{Affine, Field, sh_rotation::rotate_sh},
    eval_sh_basis,
    weight_field::Sample,
};
use std::{env, fs, path::PathBuf, process::Command};

const N: usize = 23 * 23;

fn turn([x, y, z]: [f64; 3], degrees: f64) -> Mat3 {
    let (s, c) = (degrees.to_radians() / 2.).sin_cos();
    let t = s / x.hypot(y).hypot(z);
    QuaternionWxyz::from_raw([c, t * x, t * y, t * z])
        .unwrap()
        .to_rotation_matrix()
}

// The addition theorem gives a bright directional lobe about each local
// axis. Vary the axes across the grid, per asset and per colour channel.
fn highlights(seed: usize) -> Gaussians {
    let mut cols = GaussianColumns {
        sh_rest: vec![Column::default(); 45],
        ..Default::default()
    };
    let mut energy = [[0.; 3]; 3];
    for i in 0..N {
        let x = (i % 23) as f64 / 11. - 1.;
        let y = (i / 23) as f64 / 11. - 1.;
        let z = i as f64 * 0.0003 + 0.06 * (x * 4. + seed as f64).sin();
        for (col, v) in cols.centers.iter_mut().zip([x, y, z]) {
            col.extend_from_slice(&[v as f32]).unwrap();
        }
        for (ch, channel) in energy.iter_mut().enumerate() {
            let phase = seed as f64 + ch as f64 * 1.7;
            let axis = [x + 0.45 * phase.cos(), y + 0.45 * phase.sin(), -1.];
            let basis = eval_sh_basis(axis).unwrap();
            for (k, &value) in basis[1..].iter().enumerate() {
                let band = usize::from(k >= 3) + usize::from(k >= 8);
                let coeff = value * [0.74, 0.52, 0.36][band];
                channel[band] += coeff * coeff;
                cols.sh_rest[15 * ch + k]
                    .extend_from_slice(&[coeff as f32])
                    .unwrap();
            }
        }
    }
    println!("seed={seed} l123_energy_rgb={energy:?}");
    assert!(energy.iter().flatten().all(|&x| x > 10.));
    cols.sh_dc = [-0.85, -0.96, -1.04].map(|x| Column::filled(N, x));
    cols.rotations_wxyz = [1., 0., 0., 0.].map(|x| Column::filled(N, x));
    cols.log_scales = [0.061_f32, 0.039, 0.023].map(|s| Column::filled(N, s.ln()));
    cols.opacity_logits = Column::filled(N, 2.5);
    Gaussians::new(3, cols).unwrap()
}

#[test]
#[ignore = "requires Metal hardware and Python 3"]
fn synchronized_metal_png() {
    let gpu = Headless::open().unwrap();
    println!("adapter={}", gpu.adapter_name());
    let evidence = env::var_os("ENERGON_P3_EVIDENCE_DIR");
    let dir = evidence
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| env::temp_dir().join(format!("p3-{}", std::process::id())));
    fs::create_dir(&dir).unwrap();
    for (seed, (axis, angle, yaw)) in [
        ([0., 1., 0.], 90., 0.),
        ([1., 0., 0.], 180., 19.),
        ([2., -3., 1.], 137., -27.),
    ]
    .into_iter()
    .enumerate()
    {
        let g = highlights(seed);
        let r = turn(axis, angle);
        let v = turn([0., 1., 0.], yaw);
        let render = |tag: &str, asset: Gaussians, view: Mat3| {
            let mut scene = Scene::default();
            scene.insert(Object::Gaussians(asset)).unwrap();
            let camera = Camera {
                width: 768,
                height: 768,
                near_m: 1.,
                far_m: 7.,
                projection: Projection::Orthographic { height_m: 2.35 },
                world_to_view: Mat4::from_linear_translation(view, [0., 0., -4.]),
            };
            let f = gpu.render_quality(&scene, camera).unwrap();
            assert_eq!(f.backend, wgpu::Backend::Metal);
            assert_eq!((f.source_sh_degree, f.rendered_sh_degree), (3, Some(3)));
            assert_eq!(f.projected_rows, N as u32);
            let covered = f.expected_depth_m.iter().filter(|&&z| z > 0.).count();
            assert!(covered > 768 * 768 / 2);
            let meta = format!(
                r#"{{"seed":{seed},"tag":"{tag}","axis":{axis:?},"degrees":{angle},"yaw":{yaw},"covered":{covered},"view_cols":{:?},"backend":"Metal","sh":3}}"#,
                camera.world_to_view.cols
            );
            println!("{meta}");
            four_view::write_png(
                &dir.join(format!("{seed}-{tag}.png")),
                &f.pixels.rgba,
                &meta,
            )
            .unwrap();
        };
        render("base", g.clone(), v);
        // Prove the quality path actually consumes each degree.
        for (l, (lo, hi)) in [(0, 3), (3, 8), (8, 15)].into_iter().enumerate() {
            let mut ablated = g.columns().clone();
            for ch in ablated.sh_rest.as_chunks_mut::<15>().0.iter_mut() {
                for plane in &mut ch[lo..hi] {
                    *plane = Column::filled(N, 0.);
                }
            }
            render(
                &format!("omit{}", l + 1),
                Gaussians::new(3, ablated).unwrap(),
                v,
            );
        }
        let field = Field::Affine(Affine::rigid(r, [0.; 3]).unwrap());
        let full = Sample {
            distance: None,
            weight: 1.,
            gradient: [0.; 3],
        };
        let mut moved = g.clone();
        let q = QuaternionWxyz::from_rotation_matrix(r)
            .unwrap()
            .as_array()
            .map(|x| x as f32);
        for row in 0..N as u32 {
            let p = g.center(row).unwrap().map(f64::from);
            moved
                .set_center(row, r.mul_vec3(p).map(|x| x as f32))
                .unwrap();
            moved.set_rotation_wxyz(row, q).unwrap();
        }
        let corrected = rotate_sh(&moved, |row| {
            field.weighted(g.center(row).unwrap().map(f64::from), full)
        })
        .unwrap();
        let camera = v.mul_mat(&r.transpose());
        render("positive", corrected, camera);
        render("negative", moved, camera);
    }
    assert!(
        Command::new("python3")
            .arg("-c")
            .arg(include_str!("sh_rotation.py"))
            .arg(&dir)
            .status()
            .unwrap()
            .success()
    );
    if evidence.is_none() {
        fs::remove_dir_all(dir).unwrap();
    }
}
