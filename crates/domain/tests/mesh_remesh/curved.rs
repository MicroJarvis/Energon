use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
enum Surface {
    Offset,
    Dense,
    Sphere,
    Cylinder,
}

impl Surface {
    fn height(self, x: f64, y: f64) -> f64 {
        match self {
            Self::Offset => (y / 0.875).powi(2) / 512.,
            Self::Dense => (y / 0.59375).powi(2) / 512.,
            Self::Sphere => 64. - (4096. - x * x - y * y).sqrt(),
            Self::Cylinder => 64. - (4096. - y * y).sqrt(),
        }
    }
}

struct Grid {
    points: Vec<[f32; 3]>,
    faces: Vec<[u32; 3]>,
    selection: Vec<u32>,
}

fn grid(shape: Surface, n: u32) -> Grid {
    let mut points = Vec::new();
    let mut faces = Vec::new();
    let mut selection = Vec::new();
    for j in 0..n {
        for i in 0..n {
            let (u, v) = (i as f64 - (n / 2) as f64, j as f64 - (n / 2) as f64);
            let (x, y) = if matches!(shape, Surface::Offset) {
                (
                    if u == 0. && v == 0. {
                        0.3125
                    } else {
                        u + v * 0.5
                    },
                    v * 0.875,
                )
            } else {
                ((u + v * 0.5) * 0.6875, v * 0.59375)
            };
            points.push([x as f32, y as f32, shape.height(x, y) as f32]);
            if i + 1 < n && j + 1 < n {
                let a = j * n + i;
                if i > 0 && j > 0 && i + 2 < n && j + 2 < n {
                    selection.extend([faces.len() as u32, faces.len() as u32 + 1]);
                }
                faces.extend([[a, a + 1, a + n], [a + n, a + 1, a + n + 1]]);
            }
        }
    }
    Grid {
        points,
        faces,
        selection,
    }
}

type Point = [f64; 3];
type Rows = Vec<([u32; 3], [[u32; 3]; 3])>;

fn length(a: Point, b: Point) -> f64 {
    (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f64>().sqrt()
}

// Rebuild the denominator from physical exterior rows. Appended children
// are selected. Compare the actual surface to the analytic height field.
fn evaluate(shape: Surface, n: u32, l: f64, reverse: bool) -> Result<(Report, Rows), Fault> {
    let mut g = grid(shape, n);
    if reverse {
        g.faces.reverse();
        for t in &mut g.faces {
            t.rotate_left(1);
        }
        for i in &mut g.selection {
            *i = g.faces.len() as u32 - 1 - *i;
        }
        g.selection.reverse();
    }
    let m = mesh(&g.points, &g.faces)?;
    let (next, r) = remesh(&m, &g.selection, l)?;
    let out = next.as_ref().unwrap_or(&m);
    for obj in [&m, out] {
        let d = diagnose(obj).map_err(|_| Fault::InvalidField)?;
        assert_eq!(d.self_intersections, Metric::Measured(0));
        assert_eq!(d.boundary_loops, Metric::Measured(1));
        assert_eq!(
            d.non_manifold_edges
                + d.non_manifold_vertices.len()
                + d.degenerate_faces.len()
                + d.duplicate_faces.len()
                + d.inconsistent_winding_edges,
            0
        );
    }
    for (i, &t) in g.faces.iter().enumerate() {
        if !g.selection.contains(&(i as u32)) {
            assert!(out.faces().is_active(i as u32)?);
            assert_eq!(out.triangle(i as u32)?, t);
            for v in t {
                assert_eq!(
                    out.position(v)?.map(f32::to_bits),
                    m.position(v)?.map(f32::to_bits)
                );
            }
        }
    }
    let mut edges = BTreeMap::new();
    let mut rows = Vec::new();
    let (mut angle, mut error, mut tilt) = (180_f64, 0_f64, 0_f64);
    for i in out.faces().iter()? {
        let mut t = out.triangle(i)?;
        while t[0] > t[1] || t[0] > t[2] {
            t.rotate_left(1);
        }
        let [a, b, c] = t.map(|v| out.position(v));
        let p = [a?, b?, c?];
        rows.push((t, p.map(|q| q.map(f32::to_bits))));
        let p @ [a, b, c] = p.map(|q| q.map(f64::from));
        let [x, y, z] = std::array::from_fn(|k| {
            let (u, v) = ((k + 1) % 3, (k + 2) % 3);
            (b[u] - a[u]) * (c[v] - a[v]) - (b[v] - a[v]) * (c[u] - a[u])
        });
        assert!(z > 0.);
        tilt = tilt.max(x.hypot(y).atan2(z).to_degrees());
        let residual = |[x, y, z]: Point| (shape.height(x, y) - z).abs();
        error = error.max(residual(std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.)));
        for j in 0..3 {
            let (k, h) = ((j + 1) % 3, (j + 2) % 3);
            let (u, v, w) = (length(p[j], p[k]), length(p[k], p[h]), length(p[h], p[j]));
            angle = angle.min(((u * u + v * v - w * w) / (2. * u * v)).acos().to_degrees());
            error = error
                .max(residual(p[j]))
                .max(residual(std::array::from_fn(|d| (p[j][d] + p[k][d]) * 0.5)));
            if i as usize >= g.faces.len() || g.selection.contains(&i) {
                let mut e = [t[j], t[k]];
                e.sort_unstable();
                edges.entry(e).or_insert(Vec::new()).push(u);
            }
        }
    }
    let mut good = 0;
    let mut total = 0;
    for lengths in edges.values().filter(|v| v.len() == 2) {
        total += 1;
        good += usize::from((4. * l / 5. ..=4. * l / 3.).contains(&lengths[0]));
    }
    assert_eq!((good, total), (r.in_range, r.editable));
    assert!(angle >= 5. && tilt < 12. && error < 0.02 * l);
    let mut moved = 0;
    for v in out.vertices().iter()? {
        if (v as usize) < g.points.len()
            && length(
                out.position(v)?.map(f64::from),
                m.position(v)?.map(f64::from),
            ) > 0.001 * l
        {
            moved += 1;
        }
    }
    assert!(r.moves == 0 || moved > 0);
    if !reverse {
        println!(
            "shape,{shape:?},{n},{l},{},{},{},{},{good},{total},{angle:.8},{tilt:.8},{error:.10},{moved},{},0,0",
            r.splits,
            r.collapses,
            r.flips,
            r.moves,
            g.faces.len() - g.selection.len()
        );
    }
    rows.sort_unstable();
    Ok((r, rows))
}

#[test]
fn redistribution_moves_the_off_center_vertex_on_a_curved_strip() -> Result<(), Fault> {
    let (r, rows) = evaluate(Surface::Offset, 7, 1., false)?;
    assert_eq!((r.in_range, r.editable), (40, 40));
    assert_eq!((r.splits, r.collapses, r.flips), (0, 0, 0));
    assert!(r.moves > 0);
    let (other, permuted) = evaluate(Surface::Offset, 7, 1., true)?;
    assert_eq!(other, r);
    assert!(permuted == rows);
    let center = rows
        .iter()
        .find_map(|(ids, points)| {
            ids.iter()
                .position(|&v| v == 24)
                .map(|k| points[k].map(f32::from_bits))
        })
        .ok_or(Fault::InvalidField)?;
    assert!(center[0].abs() < 0.04 && center[1].abs() < 0.04 && center[2].abs() < 0.001);
    Ok(())
}

#[test]
fn curved_short_edges_contract_and_redistribute_deterministically() -> Result<(), Fault> {
    for shape in [Surface::Dense, Surface::Sphere, Surface::Cylinder] {
        for (n, l) in [(7, 1.), (17, 1.), (17, 1.5)] {
            if n == 7 && !matches!(shape, Surface::Dense) {
                continue;
            }
            let (r, rows) = evaluate(shape, n, l, false)?;
            assert!(
                r.collapses > r.splits
                    && r.moves > 0
                    && r.in_range > 0
                    && 5 * r.in_range >= 4 * r.editable,
                "{shape:?} {l} {r:?}"
            );
            assert_eq!(
                rows.len() + 2 * r.collapses,
                2 * (n as usize - 1).pow(2) + 2 * r.splits
            );
            let (s, other) = evaluate(shape, n, l, true)?;
            assert_eq!(s, r);
            assert!(rows == other);
        }
    }
    Ok(())
}

#[test]
fn curved_motion_rejects_locks_and_ambiguous_layers() -> Result<(), Fault> {
    for shape in [Surface::Offset, Surface::Dense] {
        let g = grid(shape, 7);
        let mut locked = mesh(&g.points, &g.faces)?;
        for &row in &g.selection {
            for k in 0..3 {
                locked.mark_seam(row * 3 + k)?;
            }
        }
        assert_eq!(remesh(&locked, &g.selection, 1.)?.1.changed(), 0);
        let mut pts = g.points.clone();
        pts.extend(g.points.iter().map(|&[x, y, z]| [x, y, z + 1. / 4096.]));
        for opposite in [true, false] {
            let mut faces = g.faces.clone();
            faces.extend(g.faces.iter().map(|t| {
                let mut t = t.map(|v| v + 49);
                if opposite {
                    t.swap(1, 2);
                }
                t
            }));
            let m = mesh(&pts, &faces)?;
            let (out, r) = remesh(&m, &g.selection, 1.)?;
            assert!(out.is_none() && r.changed() == 0, "{r:?}");
        }
    }
    Ok(())
}
