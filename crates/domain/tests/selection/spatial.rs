//! R1 closed-set regressions, including the explicit-intersection counterparts
//! of the original probes that treated every face query as an intersection.
use super::*;

fn single(points: &[[f32; 3]], corners: &[u32]) -> (Scene, Handle) {
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(mesh(points, corners))).unwrap();
    (scene, id)
}

fn sphere(radius: f64) -> Predicate {
    Sphere {
        center: [0.; 3],
        radius,
    }
}

fn empty(index: &mut SelectionIndex, p: &Predicate) {
    let selection = index.preview(p).unwrap();
    check(&selection, &[]);
    assert!(matches!(
        index.resolve(&selection, Write::RequireNonEmpty),
        Err(EmptySelection)
    ));
}

fn protected(index: &mut SelectionIndex, shape: Predicate) {
    for _ in 0..2 {
        check(&index.preview(&shape).unwrap(), &[0]);
    }
    empty(index, &Difference(All.into(), shape.into()));
}

#[test]
fn self_difference() {
    let (s, m) = single(&[[5., 0., 0.], [1., 0., 0.], [1., 1., 0.]], &[0, 1, 2]);
    let ball = Sphere {
        center: [-f64::EPSILON, 0., 0.],
        radius: 1.,
    };
    for p in [
        ball.clone(),
        Intersect(ball.into()),
        Intersect(unit_box().into()),
    ] {
        let same = Not(Not(p.clone().into()).into());
        for rhs in [p.clone(), same, And(All.into(), p.clone().into())] {
            let mut idx = SelectionIndex::new(&s, m, Face).unwrap();
            let diff = Difference(p.clone().into(), rhs.into());
            empty(&mut idx, &diff);
            empty(&mut idx, &diff);
        }
    }
}

#[test]
fn cache_disagreement() {
    let (s, m) = single(&[[1e20, 0., 0.], [2., 0., 0.], [2., 1., 0.]], &[0, 1, 2]);
    for p in [sphere(1.), Intersect(sphere(1.).into())] {
        let mut idx = SelectionIndex::new(&s, m, Face).unwrap();
        empty(&mut idx, &p);
        empty(&mut idx, &p);
    }
}

#[test]
fn face_default() {
    let (s, m) = single(&[[-5., 0., 0.], [5., 0., 0.], [0., 6., 0.]], &[0, 1, 2]);
    for p in [unit_box(), sphere(1.)] {
        let mut idx = SelectionIndex::new(&s, m, Face).unwrap();
        empty(&mut idx, &p);
        protected(&mut idx, Intersect(p.clone().into()));
        empty(&mut idx, &p);
        assert!(matches!(
            idx.preview(&Intersect(All.into())),
            Err(InvalidPredicate)
        ));
        let mut vertices = SelectionIndex::new(&s, m, Vertex).unwrap();
        assert!(matches!(
            vertices.preview(&Intersect(p.into())),
            Err(InvalidDomain)
        ));
    }
}

#[test]
fn sphere_point() {
    for point in [[2., 2., 1.], [2., 1., 2.], [1., 2., 2.]] {
        let (s, m) = single(&[point], &[]);
        let mut idx = SelectionIndex::new(&s, m, Vertex).unwrap();
        protected(&mut idx, sphere(3.));
        empty(&mut idx, &sphere(3f64.next_down()));
    }
}

#[test]
fn sphere_gaussian() {
    let mut g = Gaussians::new(0, gs_columns(4)).unwrap();
    for (i, p) in [[2., 2., 1.], [1., 2., 2.], [2., 2., 1.000001], [2., 1., 2.]]
        .into_iter()
        .enumerate()
    {
        g.set_center(i as u32, p).unwrap();
    }
    let mut scene = Scene::default();
    let id = scene.insert(Object::Gaussians(g)).unwrap();
    let mut idx = SelectionIndex::new(&scene, id, Gaussian).unwrap();
    for _ in 0..2 {
        check(&idx.preview(&sphere(3.)).unwrap(), &[0, 1, 3]);
        check(&idx.preview(&Not(sphere(3.).into())).unwrap(), &[2]);
    }
}

#[test]
fn large_finite() {
    let (s, m) = single(&[[-1., 0., 0.], [0., 0., 0.], [1., 0., 0.]], &[]);
    let mut idx = SelectionIndex::new(&s, m, Vertex).unwrap();
    let max = f64::MAX;
    for _ in 0..2 {
        check(
            &idx.preview(&Sphere {
                center: [max, 0., 0.],
                radius: max,
            })
            .unwrap(),
            &[1, 2],
        );
        check(
            &idx.preview(&Sphere {
                center: [-max, 0., 0.],
                radius: max,
            })
            .unwrap(),
            &[0, 1],
        );
        check(
            &idx.preview(&Aabb {
                min: [-max; 3],
                max: [max; 3],
            })
            .unwrap(),
            &[0, 1, 2],
        );
        let tiny = f64::from_bits(1);
        check(
            &idx.preview(&Sphere {
                center: [tiny, 0., 0.],
                radius: tiny,
            })
            .unwrap(),
            &[1],
        );
        empty(
            &mut idx,
            &Sphere {
                center: [tiny, tiny, 0.],
                radius: tiny,
            },
        );
    }
}

#[test]
fn tangent_box() {
    let (s, m) = single(&[[-3., -2., -1.], [1., 3., -3.], [0., 3., 0.]], &[0, 1, 2]);
    let mut idx = SelectionIndex::new(&s, m, Face).unwrap();
    protected(&mut idx, Intersect(unit_box().into()));
    let r = 1f64.next_down();
    empty(
        &mut idx,
        &Intersect(
            Aabb {
                min: [-r; 3],
                max: [r; 3],
            }
            .into(),
        ),
    );
}

#[test]
fn tangent_sphere() {
    let (s, m) = single(&[[-3., 1., -2.], [-1., -3., 2.], [0., 3., 0.]], &[0, 1, 2]);
    let mut idx = SelectionIndex::new(&s, m, Face).unwrap();
    protected(&mut idx, Intersect(sphere(1.).into()));
    empty(&mut idx, &Intersect(sphere(1f64.next_down()).into()));
}

#[test]
fn centroid_zero() {
    let (s, m) = single(&[[-3., -3., -2.], [3., 0., 2.], [0., 3., 0.]], &[0, 1, 2]);
    let mut idx = SelectionIndex::new(&s, m, Face).unwrap();
    protected(&mut idx, sphere(0.));
    protected(&mut idx, Intersect(sphere(0.).into()));
}

#[test]
fn mixed_exponents_and_rational_centroids() {
    // A naive sum loses 1 between opposite large coordinates. The exact
    // centroid is just outside the binary64 approximation to 1/3.
    let (s, m) = single(
        &[[f32::MAX, 0., 0.], [1., 0., 0.], [-f32::MAX, 0., 0.]],
        &[0, 1, 2],
    );
    let mut idx = SelectionIndex::new(&s, m, Face).unwrap();
    empty(&mut idx, &sphere(1. / 3.));
    protected(&mut idx, sphere((1f64 / 3.).next_up()));
    protected(&mut idx, Intersect(sphere(0.).into()));
    let tiny = f64::from_bits(1);
    empty(
        &mut idx,
        &Intersect(
            Sphere {
                center: [0., tiny, tiny],
                radius: tiny,
            }
            .into(),
        ),
    );
    protected(
        &mut idx,
        Intersect(
            Sphere {
                center: [0., tiny, 0.],
                radius: tiny,
            }
            .into(),
        ),
    );
    protected(
        &mut idx,
        Intersect(
            Aabb {
                min: [0.; 3],
                max: [tiny; 3],
            }
            .into(),
        ),
    );
}
