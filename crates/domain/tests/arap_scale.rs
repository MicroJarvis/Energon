//! Generated binary PLY, with RGB row labels independent of the solver.
//! Run in Release with --ignored --nocapture --test-threads=1.
use energon_domain::{
    SourceTransform,
    arap::Solver,
    read_mesh_ply_bytes,
    weight_field::{Constraints, Mode},
};
use std::time::Instant;

#[test]
#[ignore = "150k and 200k triangle scale witnesses"]
fn arap_m04_and_x01_proxy() {
    for chair in [false, true] {
        let (height, width) = if chair { (390, 50) } else { (294, 30) };
        let mut points = Vec::new();
        let mut triangles = Vec::new();
        let mut labels = Vec::new();
        let mut previous = 0;
        for y in 0..=height + 50 {
            let raised = y > height;
            let n = if raised { width } else { 250 };
            let offset = (250 - n) / 2;
            let start = points.len() as u32;
            for x in 0..=n {
                points.push([
                    ((x + offset) as f32 - 125.) * 0.0016,
                    (y as f32 - height as f32) * 0.002,
                    0.,
                ]);
                labels.push(if y >= height + if chair { 10 } else { 48 } {
                    1u8
                } else if y <= 2 {
                    2
                } else {
                    0
                });
                if y > 0 && x > 0 {
                    let i = start + x;
                    let j = previous + x + if y == height + 1 { offset } else { 0 };
                    triangles.extend([[j - 1, j, i], [j - 1, i, i - 1]]);
                }
            }
            previous = start;
        }
        let count = triangles.len();
        assert_eq!(count, if chair { 200000 } else { 150000 });
        let mut bytes=format!("ply\nformat binary_little_endian 1.0\nelement vertex {}\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\nproperty uchar green\nproperty uchar blue\nelement face {count}\nproperty list uchar int vertex_indices\nend_header\n",points.len()).into_bytes();
        for (&p, &label) in points.iter().zip(&labels) {
            bytes.extend(p.into_iter().flat_map(f32::to_le_bytes));
            bytes.extend([label, 0, 0]);
        }
        for tri in &triangles {
            bytes.push(3);
            bytes.extend(tri.iter().copied().flat_map(u32::to_le_bytes));
        }
        let t = Instant::now();
        let mut mesh = read_mesh_ply_bytes(&bytes, &SourceTransform::identity()).unwrap();
        let mut controls = Vec::new();
        let mut fixed = Vec::new();
        let mut deltas = Vec::new();
        let (s, c) = 10f64.to_radians().sin_cos();
        for row in mesh.vertices().iter().unwrap() {
            match mesh.vertex_rgb(row).unwrap().unwrap()[0] {
                1 => {
                    controls.push(row);
                    let y = mesh.position(row).unwrap()[1] as f64;
                    deltas.push(if chair {
                        [0., y * (c - 1.), y * s]
                    } else {
                        [0.01, 0., 0.]
                    });
                }
                2 => fixed.push(row),
                _ => (),
            }
        }
        let radius_m = if chair { 0.02 } else { 0.07 };
        let spec = Constraints {
            mode: Mode::Geodesic,
            radius_m,
            controls: &controls,
            fixed: &fixed,
        };
        let min_handle_y = points
            .iter()
            .zip(&labels)
            .filter(|&(_, label)| *label == 1)
            .map(|(p, _)| p[1] as f64)
            .fold(f64::INFINITY, f64::min);
        assert!((f64::from(points[250][0] - points[0][0]) - 0.4).abs() < 1e-7);
        let solution = Solver::default().solve(&mesh, spec, &deltas, 512).unwrap();
        for &(row, p) in &solution.edits {
            mesh.set_position(row, p).unwrap();
        }
        let elapsed = t.elapsed();
        let mut maxima = [0f64; 3];
        let mut normal_min = f64::INFINITY;
        for (i, &face) in triangles.iter().enumerate() {
            assert_eq!(mesh.triangle(i as u32).unwrap(), face);
            let [a, b, c] = face.map(|r| mesh.position(r).unwrap().map(f64::from));
            normal_min =
                normal_min.min((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]));
        }
        assert!(normal_min > 0.);
        let mut angles = Vec::new();
        let mut stationary = 0;
        for (i, &p) in points.iter().enumerate() {
            let r = i as u32;
            assert_eq!(mesh.vertex_rgb(r).unwrap(), Some([labels[i], 0, 0]));
            let [x, y, z] = mesh.position(r).unwrap().map(|v| v as f64 * 1000.);
            let [x0, y0, z0] = p.map(|v| v as f64 * 1000.);
            let mut error = (x - x0).hypot(y - y0).hypot(z - z0);
            if labels[i] == 1 {
                if chair {
                    angles.push(z.atan2(y).to_degrees());
                    error = (x - x0).hypot(y - y0 * c).hypot(z - y0 * s);
                } else {
                    error = (x - x0 - 10.).hypot(y - y0).hypot(z - z0);
                }
            }
            // All rows of the raised part have a vertical path to a control.
            // Outside support, the height difference alone proves w = 0.
            if min_handle_y - f64::from(p[1]) >= radius_m {
                assert_eq!(error, 0.);
                stationary += 1;
            }
            let m = &mut maxima[labels[i] as usize];
            *m = m.max(error);
        }
        assert_eq!(stationary + controls.len() + solution.free, points.len());
        let (min, max) = angles
            .iter()
            .fold((180f64, -180f64), |(a, b), &x| (a.min(x), b.max(x)));
        println!(
            "faces={count} vertices={} controls={} fixed_label={} stationary_checked={stationary} free={} edits={} iterations={} residual_m={} tolerance_m={} max_mm[other,control,base]={maxima:?} min_signed_xy={normal_min} angle_deg={:?} load_solve_apply={elapsed:?}",
            points.len(),
            controls.len(),
            fixed.len(),
            solution.free,
            solution.edits.len(),
            solution.iterations,
            solution.residual_m,
            solution.tolerance_m,
            chair.then_some((min, max))
        );
        assert!(maxima[1] <= 0.2 && maxima[2] <= 0.02 && maxima[0] > 0.);
        if chair {
            assert!(min >= 9.5 && max <= 10.5);
        }
    }
}
