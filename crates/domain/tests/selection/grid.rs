//! Integer reference independent of the production arithmetic. Coordinates
//! in [-8,8] keep the full degree-six Gram expressions within i64.
use super::*;

type Vec3 = [i64; 3];
type Triangle = [Vec3; 3];

fn minus(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot([x, y, z]: Vec3, [a, b, c]: Vec3) -> i64 {
    x * a + y * b + z * c
}
fn cross([x, y, z]: Vec3, [a, b, c]: Vec3) -> Vec3 {
    [y * c - z * b, z * a - x * c, x * b - y * a]
}

fn sat(t: Triangle, r: i64) -> bool {
    // Support radius of the origin-centered cube in any direction.
    let separated = |axis: Vec3| {
        let extent = r * axis.into_iter().map(i64::abs).sum::<i64>();
        let projection = t.map(|v| dot(v, axis));
        projection.iter().all(|&x| x > extent) || projection.iter().all(|&x| x < -extent)
    };
    let [a, b, c] = t;
    let edges = [minus(a, b), minus(b, c), minus(c, a)];
    !separated(cross(edges[0], edges[1]))
        && [[1, 0, 0], [0, 1, 0], [0, 0, 1]]
            .into_iter()
            .all(|axis| !separated(axis) && edges.iter().all(|&e| !separated(cross(axis, e))))
}

fn ball(t: Triangle, r: i64) -> bool {
    let [p, q, s] = t;
    // Solve the 2x2 Gram system for the closest plane point, keeping
    // both barycentric coordinates over the positive common determinant.
    let (a, b) = (minus(q, p), minus(s, p));
    let (aa, ab, bb) = (dot(a, a), dot(a, b), dot(b, b));
    let (pa, pb) = (dot(p, a), dot(p, b));
    let det = aa * bb - ab * ab;
    let (u, v) = (ab * pb - bb * pa, ab * pa - aa * pb);
    if det > 0
        && u >= 0
        && v >= 0
        && u + v <= det
        && dot(p, p) * det + u * pa + v * pb <= r * r * det
    {
        return true;
    }
    // For the edge interior, use the squared cross product over length².
    [(p, q), (q, s), (s, p)].into_iter().any(|(start, end)| {
        let e = minus(end, start);
        let area = cross(start, end);
        dot(start, start) <= r * r
            || (dot(start, e) < 0 && dot(end, e) > 0 && dot(area, area) <= r * r * dot(e, e))
    })
}

fn verify(triangles: &[Triangle]) {
    let points: Vec<_> = triangles
        .iter()
        .flatten()
        .map(|p| p.map(|x| x as f32))
        .collect();
    let corners: Vec<_> = (0..points.len() as u32).collect();
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(mesh(&points, &corners))).unwrap();
    for sphere in [false, true] {
        for r in 0..=3 {
            let shape = if sphere {
                Sphere {
                    center: [0.; 3],
                    radius: r as f64,
                }
            } else {
                Aabb {
                    min: [-r as f64; 3],
                    max: [r as f64; 3],
                }
            };
            // The default face predicate is a separate oracle. Check both
            // strategies against the same inputs and shared page bounds.
            let mut default_index = SelectionIndex::new(&scene, id, Face).unwrap();
            let centroids = default_index.preview(&shape).unwrap();
            let pred = Intersect(shape.clone().into());
            let mut index = SelectionIndex::new(&scene, id, Face).unwrap();
            let cold = index.preview(&pred).unwrap();
            let warm = index.preview(&pred).unwrap();
            assert!(cold.members().iter().eq(warm.members().iter()));
            let after_intersect = index.preview(&shape).unwrap();
            assert!(
                centroids
                    .members()
                    .iter()
                    .eq(after_intersect.members().iter())
            );
            let mut centers = centroids.members().iter().peekable();
            let mut actual = cold.members().iter().peekable();
            let mut only_intersect = 0;
            let mut extra = 0;
            let mut missed = 0;
            for (i, &triangle) in triangles.iter().enumerate() {
                let expected = if sphere {
                    ball(triangle, r)
                } else {
                    sat(triangle, r)
                };
                let got = actual.next_if_eq(&(i as u32)).is_some();
                let sum: Vec3 = std::array::from_fn(|k| triangle.iter().map(|p| p[k]).sum());
                let center_hit = if sphere {
                    dot(sum, sum) <= 9 * r * r
                } else {
                    sum.iter().all(|v| v.abs() <= 3 * r)
                };
                assert_eq!(centers.next_if_eq(&(i as u32)).is_some(), center_hit);
                assert!(!center_hit || expected);
                if expected && !center_hit {
                    only_intersect += 1;
                }
                if got && !expected {
                    extra += 1;
                }
                if expected && !got {
                    missed += 1;
                }
            }
            assert!(actual.next().is_none());
            assert!(centers.next().is_none());
            eprintln!(
                "intersect sphere={sphere} r={r} N={} fp={extra} miss={missed} intersection_only={only_intersect}",
                triangles.len()
            );
            assert_eq!((extra, missed), (0, 0));
        }
    }
}

#[test]
fn grid() {
    let mut seed = 17u64;
    let triangles: Vec<_> = (0..100_000)
        .map(|_| {
            std::array::from_fn(|_| {
                std::array::from_fn(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    ((seed >> 32) % 17) as i64 - 8
                })
            })
        })
        .collect();
    verify(&triangles);
}

#[test]
fn geometry_controls() {
    verify(&[
        [[-2, 0, 0], [2, 0, 0], [2, 0, 0]],
        [[-2, 0, 0], [-2, 0, 0], [-2, 0, 0]],
        [[-2, 1, 0], [2, 1, 0], [0, 4, 0]],
        [[-8, -5, 1], [8, -5, 1], [0, 9, 1]],
        [[-8, -5, 0], [8, -5, 0], [0, 9, 0]],
        [[-5, 2, 0], [3, 2, 0], [4, 2, 0]],
        [[-4, 1, 1], [4, 1, 1], [1, 6, 1]],
        [[1, 0, 0], [1, 0, 0], [1, 0, 0]],
    ]);
}
