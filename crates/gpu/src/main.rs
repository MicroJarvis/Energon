//! Keep the offline CPU check separate from the hardware probe.

use energon_domain::{DisplayColumns, DisplaySnapshot};
use std::{env, process::ExitCode};

fn upload_size(snapshot: &DisplaySnapshot<'_>, revision: u64) -> Option<usize> {
    let columns = snapshot.read_at(revision)?;
    size_of_val(columns.mesh_positions).checked_add(size_of_val(columns.gs_centers))
}

fn main() -> ExitCode {
    if env::args_os().skip(1).eq(["--gpu-check"]) {
        return match gpu_check() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("GPU check failed {e:?}");
                ExitCode::FAILURE
            }
        };
    }
    if !env::args_os().skip(1).eq(["--self-check"]) {
        eprintln!("Usage: energon-gpu --self-check | --gpu-check");
        return ExitCode::FAILURE;
    }

    let columns = DisplayColumns {
        mesh_positions: &[[0.0; 3]; 3],
        gs_centers: &[[1.0; 3]],
    };
    let snapshot = DisplaySnapshot::new(1, columns);
    let Some(bytes) = upload_size(&snapshot, 1) else {
        return ExitCode::FAILURE;
    };
    println!("rev=1 upload_bytes={bytes} device=uninitialized");
    ExitCode::SUCCESS
}

fn gpu_check() -> Result<(), energon_gpu::Failure> {
    use energon_core::Column;
    use energon_domain::{
        GaussianColumns, Gaussians, Mesh, MeshColumns, Object, Scene, SceneSnapshot,
    };
    use energon_gpu::{Failure, Headless, SIDE};

    let mut scene = Scene::default();
    // Pixel centres at (16, 31), (48, 31) and the deleted point at (32, 31).
    let half = 1. / SIDE as f32;
    let mesh = Mesh::new(MeshColumns {
        positions: [
            Column::filled(1, -0.5 + half),
            Column::filled(1, half),
            Column::filled(1, 0.5),
        ],
        ..Default::default()
    })
    .unwrap();
    let pair = |value| Column::filled(2, value);
    let mut cloud = Gaussians::new(
        0,
        GaussianColumns {
            centers: [
                Column::from_slice(&[0.5 + half, half]),
                pair(half),
                pair(0.5),
            ],
            log_scales: std::array::from_fn(|_| pair(-2.)),
            rotations_wxyz: [pair(1.), pair(0.), pair(0.), pair(0.)],
            opacity_logits: pair(1.),
            sh_dc: std::array::from_fn(|_| pair(0.)),
            ..Default::default()
        },
    )
    .unwrap();
    cloud.delete(1).unwrap();
    scene.insert(Object::Mesh(mesh)).unwrap();
    scene.insert(Object::Gaussians(cloud)).unwrap();
    let snapshot = SceneSnapshot::new(9, scene);
    let mut gpu = Headless::open()?;
    let frame = gpu.render(&snapshot, 9, 44)?;
    if frame.rgba.len() != (SIDE * SIDE * 4) as usize {
        return Err(Failure::Readback);
    }
    for (i, pixel) in frame.rgba.as_chunks::<4>().0.iter().copied().enumerate() {
        let expected = match (i % 64, i / 64) {
            (16, 31) => [255, 0, 0, 255],
            (48, 31) => [0, 255, 0, 255],
            _ => [0, 0, 0, 255],
        };
        if pixel != expected {
            return Err(Failure::Readback);
        }
    }
    println!(
        "backend={:?} rev={} upload_bytes={} rgba={}x{} active_points=2 masked_points=1",
        frame.backend, frame.revision, frame.upload_bytes, SIDE, SIDE
    );
    mesh_check(&mut gpu)
}

fn mesh_check(gpu: &mut energon_gpu::Headless) -> Result<(), energon_gpu::Failure> {
    use energon_core::Column;
    use energon_domain::{Mat4, Mesh, MeshColumns, Object, Scene, SceneSnapshot};
    use energon_gpu::{Camera, Failure, MeshMode, MeshRequest, Projection};
    let mesh = Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[-0.75, 0.75, -0.75]),
            Column::from_slice(&[-0.75, -0.75, 0.75]),
            Column::filled(3, -2.),
        ],
        vertex_normals: Some([1., 0., 0.].map(|n| Column::filled(3, n))),
        corner_vertices: Column::from_slice(&[0, 1, 2]),
        ..Default::default()
    })
    .unwrap();
    let mut scene = Scene::default();
    scene.insert(Object::Mesh(mesh)).unwrap();
    let snapshot = SceneSnapshot::new(10, scene);
    let camera = Camera {
        width: 64,
        height: 64,
        near_m: 1.,
        far_m: 5.,
        projection: Projection::Orthographic { height_m: 2. },
        world_to_view: Mat4::IDENTITY,
    };
    for (mode, expected) in [
        (MeshMode::Flat, [188, 188, 255, 255]),
        (MeshMode::Shaded, [255, 188, 188, 255]),
        (MeshMode::Wire, [99, 99, 99, 255]),
    ] {
        let frame = gpu.render_mesh(
            &snapshot,
            MeshRequest {
                revision: 10,
                object: "m1",
                camera,
                mode,
                upload_budget: 136,
            },
        )?;
        let pixels = frame.pixels.rgba.as_chunks::<4>().0;
        let i = 40 * 64 + 24;
        if pixels[i]
            .iter()
            .zip(expected)
            .any(|(a, b)| a.abs_diff(b) > 1)
            || frame.pixels.depth[i] != 0.25
            || frame.pixels.depth[0] != 1.
            || (mode == MeshMode::Wire && !pixels.contains(&[255; 4]))
        {
            return Err(Failure::Readback);
        }
        println!(
            "mesh={mode:?} rgba={:?} depth={}",
            pixels[i], frame.pixels.depth[i]
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_revision_is_distinct_from_empty_upload() {
        let snapshot = DisplaySnapshot::new(2, DisplayColumns::default());
        assert_eq!(upload_size(&snapshot, 1), None);
        assert_eq!(upload_size(&snapshot, 2), Some(0));
    }

    #[test]
    fn upload_includes_both_position_columns() {
        let columns = DisplayColumns {
            mesh_positions: &[[0.0; 3]; 3],
            gs_centers: &[[1.0; 3]],
        };
        assert_eq!(upload_size(&DisplaySnapshot::new(1, columns), 1), Some(48));
    }
}
