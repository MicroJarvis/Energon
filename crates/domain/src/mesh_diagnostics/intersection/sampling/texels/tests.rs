use super::{Charts, Texture, compare, nearest};
use crate::{Mesh, SourceTransform, mesh_diagnostics::diagnose, read_mesh_obj_bytes};

const TRIPLE: &str = "v 0 0 0
v 2 0 0
v 0 2 0
v -3 -2 0
v -2 -3 0
vt 0.5 0.5
vt 0.5001220703125 0.5
vt 0.5 0.5001220703125
vt 0.5 0.4998779296875
vt 0.4998779296875 0.5
f 1/1 2/2 3/3
f 2/2 1/1 4/4
f 1/1 3/3 5/5
";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Overlap,
    Wall,
    Control,
}

fn pair(mut b: Mesh, shape: Shape, sign: f32) -> super::Result<(Mesh, Mesh)> {
    let tips = [[0., -3., 0.], [-3., 0., 0.]];
    match shape {
        Shape::Overlap => (),
        Shape::Wall => {
            b.set_position(3, [-1., 0., 2.])?;
            b.set_position(4, [0., -1., 2.])?;
        }
        Shape::Control => {
            b.set_position(3, tips[0])?;
            b.set_position(4, tips[1])?;
        }
    }
    let mut a = b.clone();
    let x = if shape == Shape::Wall { -1.25 } else { -2. };
    a.set_position(0, [x, x, 0.75])?;
    a.set_position(3, tips[0])?;
    a.set_position(4, tips[1])?;
    for mesh in [&mut a, &mut b] {
        for row in 0..5 {
            let [x, y, z] = mesh.position(row)?;
            mesh.set_position(row, [sign * x, sign * y, z])?;
        }
    }

    Ok((a, b))
}

#[test]
fn three_nearest_faces_check_the_nonfirst_pair() -> Result<(), Box<dyn std::error::Error>> {
    let texture = Texture {
        set: 0,
        width: 4096,
        height: 2048,
    };
    // Move the central face to row 1 and rotate every face's corners.
    let (vertices, _) = TRIPLE.split_once("f ").ok_or("missing faces")?;
    let reordered = format!("{vertices}f 3/3 5/5 1/1\nf 2/2 3/3 1/1\nf 1/1 4/4 2/2\n");
    for (text, center, outer) in [(TRIPLE, 0, [1, 2]), (&reordered, 1, [0, 2])] {
        for shape in [Shape::Overlap, Shape::Wall, Shape::Control] {
            for sign in [-1., 1.] {
                let b = read_mesh_obj_bytes(text.as_bytes(), &SourceTransform::identity())?;
                let (a, b) = pair(b, shape, sign)?;
                let valid = shape == Shape::Control;
                assert!(diagnose(&a)?.self_intersection_pairs.is_empty());
                let conflicts = diagnose(&b)?.self_intersection_pairs;
                assert_eq!(conflicts, if valid { vec![] } else { vec![outer] });
                let src = Charts::read(&a, texture)?;
                let dst = Charts::read(&b, texture)?;
                assert_eq!(dst.island, [Some(0); 3]);
                let face = src
                    .surface
                    .faces
                    .iter()
                    .find(|f| f.row == center)
                    .ok_or("central face")?;
                let mut hits = vec![];
                nearest::collect(face, &dst.surface, &mut hits);
                // At distance 1/4 all three share vertex 0 on the flat
                // geometry. The wall has three distinct interior sites.
                assert_eq!(hits.len(), 3);
                for hit in &hits {
                    assert!(match shape {
                        Shape::Wall => hit.site == nearest::Site::Interior(hit.face.row),
                        _ => hit.site == nearest::Site::Vertex(0),
                    });
                }
                if !valid {
                    // On rotation the only conflict is between slots 1 and 2.
                    assert_eq!(hits[0].face.row == center, sign < 0.);
                }
                // Exercise all six orders independently of the BVH sort.
                for _ in 0..2 {
                    for _ in 0..3 {
                        assert_eq!(super::compatible(&hits), valid);
                        hits.rotate_left(1);
                    }
                    hits.reverse();
                }
                let r = compare(&a, &b, texture)?;
                let rejected = usize::from(!valid);
                for (c, n, k) in [
                    (&r.a_to_b, 3, rejected),
                    (&r.b_to_a, 3, 0),
                    (&r.symmetric, 6, rejected),
                ] {
                    assert_eq!(
                        (c.live, c.samples, c.missing, c.ambiguous, c.tied),
                        (n, n - k, 0, k, 0),
                        "{shape:?} sign={sign} center={center}"
                    );
                    assert_eq!(c.p95_within(1.), k == 0);
                }
            }
        }
    }
    Ok(())
}
