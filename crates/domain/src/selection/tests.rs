use super::*;
use crate::{Axis, GaussianColumns, MeshColumns, SourceTransform};
use energon_core::Column;
use std::sync::Arc;

#[test]
fn mesh_world_shift_and_missing_attributes() {
    let mut mesh = Mesh::new(MeshColumns {
        positions: std::array::from_fn(|_| Column::filled(1, 0.25)),
        ..MeshColumns::default()
    })
    .unwrap();
    let shift = [1e9, -1e9, 5.];
    Arc::get_mut(&mut mesh.source).unwrap().transform = SourceTransform::identity()
        .with_origin_shift(shift)
        .unwrap();
    let mut scene = Scene::default();
    let m = scene.insert(Object::Mesh(mesh)).unwrap();
    let mut index = SelectionIndex::new(&scene, m, Domain::Vertex).unwrap();
    let world = shift.map(|v| v + 0.25);
    let hit = index
        .preview(&Predicate::Aabb {
            min: world,
            max: world,
        })
        .unwrap();
    assert!(hit.members().iter().eq([0]));
    for attr in [Attribute::Normal(Axis::Y), Attribute::Color(Channel::Red)] {
        let pred = Predicate::Compare(attr, Comparison::Gt, 0.);
        assert!(matches!(
            index.preview(&Predicate::Not(pred.into())),
            Err(SelectionError::MissingAttribute)
        ));
    }
    let mut faces = SelectionIndex::new(&scene, m, Domain::Face).unwrap();
    assert!(matches!(
        faces.preview(&Predicate::Compare(Attribute::Group, Comparison::Eq, 1.)),
        Err(SelectionError::MissingAttribute)
    ));
}

#[test]
fn mesh_position_predicates_select_vertex_rows() {
    let mesh = Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[-1., 0., 1.]),
            Column::filled(3, 0.),
            Column::filled(3, 0.),
        ],
        ..MeshColumns::default()
    })
    .unwrap();
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(mesh)).unwrap();
    let mut index = SelectionIndex::new(&scene, id, Domain::Vertex).unwrap();
    let selected = index
        .preview(&Predicate::Compare(
            Attribute::Position(Axis::X),
            Comparison::Ge,
            0.,
        ))
        .unwrap();
    assert!(selected.members().iter().eq([1, 2]));
}

#[test]
fn gaussian_invalid_active_values_cannot_poison_page_summaries() {
    let columns = GaussianColumns {
        centers: std::array::from_fn(|_| Column::from_slice(&[0., f32::NAN])),
        rotations_wxyz: std::array::from_fn(|i| Column::filled(2, if i == 0 { 1. } else { 0. })),
        log_scales: std::array::from_fn(|_| Column::from_slice(&[0., -1000.])),
        opacity_logits: Column::from_slice(&[0., f32::INFINITY]),
        sh_dc: std::array::from_fn(|_| Column::from_slice(&[0., f32::NAN])),
        ..GaussianColumns::default()
    };
    let mut scene = Scene::default();
    let g = scene
        .insert(Object::Gaussians(Gaussians::new(0, columns).unwrap()))
        .unwrap();
    let preds = [
        Predicate::Sphere {
            center: [0.; 3],
            radius: 0.,
        },
        Predicate::Compare(Attribute::Opacity, Comparison::Gt, 0.),
        Predicate::Compare(Attribute::ScaleMax, Comparison::Gt, 0.),
        Predicate::Compare(Attribute::Color(Channel::Green), Comparison::Gt, 0.),
    ];
    let mut index = SelectionIndex::new(&scene, g, Domain::Gaussian).unwrap();
    for pred in &preds {
        assert!(matches!(
            index.preview(pred),
            Err(SelectionError::InvalidValue)
        ));
        assert_eq!(index.index_payload_bytes(), 0);
    }
    let Object::Gaussians(gs) = scene.get_mut(g).unwrap() else {
        unreachable!()
    };
    gs.delete(1).unwrap();
    let mut live = SelectionIndex::new(&scene, g, Domain::Gaussian).unwrap();
    for pred in &preds {
        assert!(live.preview(pred).unwrap().members().iter().eq([0]));
    }
}

#[test]
fn tiny_mesh_offsets_survive_large_origin_and_page_pruning() {
    let mut mesh = Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[-1., 0., 1.]),
            Column::filled(3, 0.),
            Column::filled(3, 0.),
        ],
        corner_vertices: Column::from_slice(&[0, 1, 2]),
        ..MeshColumns::default()
    })
    .unwrap();
    let shift = [f64::MAX, 0., 0.];
    Arc::get_mut(&mut mesh.source).unwrap().transform = SourceTransform::identity()
        .with_origin_shift(shift)
        .unwrap();
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(mesh)).unwrap();
    let mut vertices = SelectionIndex::new(&scene, id, Domain::Vertex).unwrap();
    let mut faces = SelectionIndex::new(&scene, id, Domain::Face).unwrap();
    for shape in [
        Predicate::Aabb {
            min: shift,
            max: shift,
        },
        Predicate::Sphere {
            center: shift,
            radius: 0.,
        },
    ] {
        for _ in 0..2 {
            assert!(vertices.preview(&shape).unwrap().members().iter().eq([1]));
            assert!(faces.preview(&shape).unwrap().members().iter().eq([0]));
            let intersect = Predicate::Intersect(shape.clone().into());
            assert!(faces.preview(&intersect).unwrap().members().iter().eq([0]));
        }
    }
}

#[test]
fn axis_centroids_compare_exactly_across_cancellation_origin_and_page_cache()
-> std::result::Result<(), String> {
    fn error(e: impl std::fmt::Debug) -> String {
        format!("{e:?}")
    }

    use Comparison::*;
    let big = 2.0_f32.powi(56);
    let tiny = f32::from_bits(1);
    for (coords, origin, bound, sign) in [
        ([-big, 1., big], 0., 0., 1),
        ([-big, -1., big], 0., 0., -1),
        ([-big, 0., big], 0., 0., 0),
        ([-big, 1., big], 0., 1. / 3., 1),
        ([-big, -1., big], 0., -1. / 3., -1),
        ([3., tiny, 0.], 0., 1., 1),
        ([-3., -tiny, 0.], 0., -1., -1),
        ([3., -tiny, 0.], 0., 1., -1),
        ([-3., tiny, 0.], 0., -1., 1),
        ([-big, tiny, big], f64::MAX, f64::MAX, 1),
        ([-big, -tiny, big], f64::MIN, f64::MIN, -1),
        ([-big, 0., big], f64::MAX, f64::MAX, 0),
        ([-big, 0., big], f64::MIN, f64::MAX, -1),
        ([0.; 3], 0., f64::from_bits(1), -1),
    ] {
        let mut mesh = Mesh::new(MeshColumns {
            positions: std::array::from_fn(|i| {
                let mut row = coords;
                row.rotate_left(i);
                Column::from_slice(&row)
            }),
            corner_vertices: Column::from_slice(&[0, 1, 2, 1, 2, 0, 2, 0, 1, 2, 1, 0]),
            ..MeshColumns::default()
        })
        .map_err(error)?;
        Arc::get_mut(&mut mesh.source)
            .ok_or("shared mesh source")?
            .transform = SourceTransform::identity()
            .with_origin_shift([origin; 3])
            .map_err(error)?;
        let mut scene = Scene::default();
        let id = scene.insert(Object::Mesh(mesh)).map_err(error)?;
        let mut index = SelectionIndex::new(&scene, id, Domain::Face).map_err(error)?;
        let mut check = |pred, hit| -> std::result::Result<(), String> {
            let ids = index.preview(&pred).map_err(error)?;
            assert_eq!(
                ids.members().iter().count(),
                if hit { 4 } else { 0 },
                "{coords:?} shift {origin} {pred:?}"
            );
            Ok(())
        };
        for _ in 0..2 {
            for axis in [Axis::X, Axis::Y, Axis::Z] {
                let compare = |op| Predicate::Compare(Attribute::Position(axis), op, bound);
                for (op, hit) in [
                    (Lt, sign < 0),
                    (Le, sign <= 0),
                    (Eq, sign == 0),
                    (Ne, sign != 0),
                    (Ge, sign >= 0),
                    (Gt, sign > 0),
                ] {
                    check(compare(op), hit)?;
                }
                check(
                    Predicate::And(compare(Ge).into(), compare(Le).into()),
                    sign == 0,
                )?;
            }
            check(
                Predicate::Aabb {
                    min: [bound; 3],
                    max: [bound; 3],
                },
                sign == 0,
            )?;
            check(
                Predicate::Sphere {
                    center: [bound; 3],
                    radius: 0.,
                },
                sign == 0,
            )?;
        }
    }
    Ok(())
}
