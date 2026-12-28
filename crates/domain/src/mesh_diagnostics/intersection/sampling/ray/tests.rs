use super::*;

type Test = Result<(), &'static str>;
type P = [f32; 3];

// Directly observe one ray, even if another face would win the global
// minimum. Synthetic patches stand for the local fans of closed shells.
fn cast(source: [P; 3], p: &[P], rows: &[[u32; 3]]) -> Result<Option<(u32, f64)>, &'static str> {
    let src = Face::new(u32::MAX, [100, 101, 102], source).ok_or("source")?;
    let faces = rows
        .iter()
        .enumerate()
        .map(|(i, &ids)| Face::new(i as u32, ids, ids.map(|j| p[j as usize])).ok_or("face"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut surface = Surface {
        origin: [0.; 3],
        live: faces.len(),
        faces,
        nodes: vec![],
    };
    surface.index();
    match first_exit(
        &surface,
        &vec![Shell::Closed; rows.len()],
        &src,
        &mut Vec::new(),
    ) {
        Outcome::Exit(h, direction, _) => {
            assert_eq!(direction, [0., 0., 1.]);
            Ok(Some((h.face.row, h.distance)))
        }
        Outcome::Ambiguous => Ok(None),
        Outcome::Miss => Err("unexpected miss"),
    }
}

const SOURCE: [P; 3] = [[-1., -1., 0.], [0., 2., 0.], [1., -1., 0.]];

#[test]
fn vertex_touch_then_true_vertex_exit() -> Test {
    // The first projected fan folds back on itself to the right of x=0.
    // The second surrounds the axis. Both contacts are exact vertices.
    let points = [
        [0., 0., 1.],
        [1., -1., 1.],
        [1., 1., 1.],
        [2., 0., 2.],
        [0., 0., 6.],
        [-1., -1., 4.],
        [1., -1., 4.],
        [0., 2., 4.],
    ];
    let faces = [
        [0, 1, 2],
        [0, 2, 3],
        [0, 3, 1],
        [4, 5, 6],
        [4, 6, 7],
        [4, 7, 5],
    ];
    let (row, d) = cast(SOURCE, &points, &faces)?.ok_or("vertex")?;
    assert!(row >= 3);
    assert_eq!(d, 6.);
    // Replace the first fan with the two tangent faces of edge.obj,
    // translated by (-8,-3,0). The ray still exits at the apex.
    let mut edge = points;
    edge[..4].copy_from_slice(&[
        [0., -1., 0.25],
        [0., 2., 0.25],
        [-2., 0., 0.75],
        [-2., 0., 1.5],
    ]);
    let rows = [[0, 1, 2], [3, 1, 0], faces[3], faces[4], faces[5]];
    assert_eq!(cast(SOURCE, &edge, &rows)?.ok_or("edge")?.1, 6.);
    Ok(())
}

#[test]
fn subnormal_offsets_and_distinct_events_rounding_to_one_distance() -> Test {
    let tiny = f32::from_bits(1);
    for scale in [1., 2.0_f32.powi(100)] {
        let mut source = SOURCE.map(|p| p.map(|x| x * scale));
        // Axis lies on the diagonal exactly at offset zero. Perturbing
        // one x moves the centroid by a third of a binary32 subnormal.
        let square = [
            [-scale, -scale, 1.],
            [scale, -scale, 1.],
            [scale, scale, 1.],
            [-scale, scale, 1.],
        ];
        for (offset, row) in [(tiny, 0), (-tiny, 1)] {
            source[1][0] = offset;
            assert_eq!(
                cast(source, &square, &[[0, 1, 2], [0, 2, 3]])?,
                Some((row, 1.))
            );
        }
    }
    // At (0,0) the planes are 1 and 1 - 2^-149/3. Neither rounded
    // distances nor an epsilon can distinguish them.
    let p = [
        [-1., -1., 0.],
        [1., -1., 2.],
        [0., 2., 1.],
        [-1., -1., -tiny],
    ];
    assert_eq!(cast(SOURCE, &p, &[[0, 1, 2], [3, 1, 2]])?, Some((1, 1.)));
    assert_eq!(cast(SOURCE, &p, &[[3, 1, 2], [0, 1, 2]])?, Some((0, 1.)));
    Ok(())
}

#[test]
fn coplanar_overlap_only_blocks_an_exit_when_reached_first() -> Test {
    for (z, expected) in [(0.5, None), (1., None), (1.5, Some((0, 1.)))] {
        let p = [
            [-1., -1., 1.],
            [1., -1., 1.],
            [0., 2., 1.],
            [0., -1., z],
            [0., 1., z],
            [0., 0., z + 1.],
        ];
        assert_eq!(cast(SOURCE, &p, &[[0, 1, 2], [3, 4, 5]])?, expected);
    }
    Ok(())
}

#[test]
fn folded_projection_can_still_cross_a_vertex() -> Test {
    // The projected azimuth advances through the four quadrants with
    // one backwards step. Mixed signs alone cannot tell this exit from
    // a tangent. The two rays along -Y differ in height.
    let points = [
        [0., 0., 2.],
        [1., 0., 2.],
        [0., 1., 2.],
        [-1., 0., 2.],
        [0., -1., 2.],
        [1., -1., 2.5],
        [0., -1., 4.],
    ];
    let faces = [
        [0, 1, 2],
        [0, 2, 3],
        [0, 3, 4],
        [0, 4, 5],
        [0, 5, 6],
        [0, 6, 1],
    ];
    assert_eq!(cast(SOURCE, &points, &faces)?.ok_or("folded fan")?.1, 2.);
    Ok(())
}
