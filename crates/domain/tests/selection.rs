use energon_core::{
    Axis::{X, Y, Z},
    Column, Handle, PAGE_BYTES, PAGE_LEN, StorageError,
    transaction::{Metadata, Options, Step},
};
use energon_domain::{
    Field, GaussianColumns, Gaussians, Mesh, MeshColumns, Object, Scene, SceneStore,
    selection::{
        Attribute::*, Channel::*, Comparison::*, Domain::*, Predicate::*, SelectionError::*, *,
    },
};
use std::sync::Arc;

#[path = "selection/grid.rs"]
mod grid;
#[path = "selection/million.rs"]
mod million;
#[path = "selection/pv3.rs"]
mod pv3;
#[path = "selection/spatial.rs"]
mod spatial;

fn gs_columns(n: usize) -> GaussianColumns {
    GaussianColumns {
        centers: std::array::from_fn(|_| Column::filled(n, 0.)),
        rotations_wxyz: std::array::from_fn(|i| Column::filled(n, if i == 0 { 1. } else { 0. })),
        log_scales: std::array::from_fn(|_| Column::filled(n, 0.)),
        opacity_logits: Column::filled(n, 0.),
        sh_dc: std::array::from_fn(|_| Column::filled(n, 0.)),
        ..Default::default()
    }
}

fn mesh(points: &[[f32; 3]], corners: &[u32]) -> Mesh {
    Mesh::new(MeshColumns {
        positions: std::array::from_fn(|i| {
            Column::from_slice(&points.iter().map(|p| p[i]).collect::<Vec<_>>())
        }),
        vertex_normals: Some(std::array::from_fn(|i| {
            Column::filled(points.len(), if i == 2 { 1. } else { 0. })
        })),
        vertex_rgb: Some(Column::filled(points.len(), 0x00ff00)),
        corner_vertices: Column::from_slice(corners),
        face_groups: Some(Column::from_slice(
            &(0..corners.len() as u32 / 3).collect::<Vec<_>>(),
        )),
        ..Default::default()
    })
    .unwrap()
}

fn setup() -> (Scene, Handle, Handle) {
    let mut scene = Scene::default();
    let m = scene
        .insert(Object::Mesh(mesh(
            &[[1., 0., 0.], [0., 0., 0.], [0., 1., 0.], [0., 0., 0.]],
            &[0, 1, 2],
        )))
        .unwrap();
    let g = scene
        .insert(Object::Gaussians(Gaussians::new(0, gs_columns(4)).unwrap()))
        .unwrap();
    (scene, m, g)
}

fn store(scene: Scene) -> SceneStore {
    SceneStore::new(scene, 9, usize::MAX, |id| Metadata {
        name: id.into(),
        rev: if id == "m1" { 4 } else { 7 },
    })
    .unwrap()
}

fn check(selection: &FrozenSelection, expected: &[u32]) {
    assert_eq!(selection.members().iter().collect::<Vec<_>>(), expected);
    assert_eq!(selection.members().len(), expected.len());
}

fn unit_box() -> Predicate {
    Aabb {
        min: [-1.; 3],
        max: [1.; 3],
    }
}

#[test]
fn g01_protection_g03_color_and_empty_write_policy() {
    let mut scene = Scene::default();
    let mut gs = Gaussians::new(0, gs_columns(6)).unwrap();
    for id in [0, 1, 2, 3] {
        gs.set_opacity_logit(id, -4.).unwrap();
    }
    gs.set_sh_dc(1, [1.75, 0., 0.]).unwrap();
    gs.set_log_scale(2, [0., 2., 0.]).unwrap();
    gs.delete(3).unwrap();
    let g = scene.insert(Object::Gaussians(gs)).unwrap();
    let mut index = SelectionIndex::new(&scene, g, Gaussian).unwrap();
    let low = Compare(Opacity, Lt, 0.05);
    let protected = Compare(Row, Eq, 1.);
    let large = Compare(ScaleMax, Gt, 7.);
    let candidates = Difference(low.clone().into(), protected.clone().into());
    check(&index.preview(&candidates).unwrap(), &[0, 2]);
    let safe = index
        .combine(
            &index.explicit([2, 1, 0, 2]).unwrap(),
            SetOp::Difference,
            &index.explicit([1]).unwrap(),
        )
        .unwrap();
    check(&safe, &[2, 0]);
    check(
        &index
            .preview(&And(low.clone().into(), Not(protected.into()).into()))
            .unwrap(),
        &[0, 2],
    );
    check(&index.preview(&Not(low.into())).unwrap(), &[4, 5]);
    check(&index.preview(&Compare(Scale(Y), Gt, 7.)).unwrap(), &[2]);
    let red = Compare(Color(Red), Gt, 0.95);
    check(
        &index
            .preview(&Or(red.clone().into(), large.into()))
            .unwrap(),
        &[1, 2],
    );
    check(
        &index
            .preview(&And(red.into(), Compare(Opacity, Le, 0.02).into()))
            .unwrap(),
        &[1],
    );
    let empty = index.preview(&Compare(Color(Blue), Ne, 0.5)).unwrap();
    check(&empty, &[]);
    assert!(matches!(
        index.resolve(&empty, Write::AllowEmptyColorEdit),
        Ok(Target::Unchanged)
    ));
    assert!(matches!(
        index.resolve(&empty, Write::RequireNonEmpty),
        Err(EmptySelection)
    ));
    check(&index.rebind(&empty).unwrap().selection, &[]);
    check(
        &index.combine(&safe, SetOp::Intersection, &empty).unwrap(),
        &[],
    );
    assert!(matches!(
        index.explicit([3]),
        Err(Storage(StorageError::InactiveRow))
    ));
    assert!(matches!(
        index.explicit([6]),
        Err(Storage(StorageError::OutOfBounds))
    ));
}

#[test]
fn m03_cut_includes_outside_centroids_and_keeps_groups_and_orientation() {
    let mut scene = Scene::default();
    let mut tube = mesh(
        &[
            [-4., 0., 0.],
            [-0.5, 0., 0.],
            [-0.5, 1., 0.],
            [-4., 1., 0.],
            [4., 0., 0.],
            [0.5, 0., 0.],
            [0.5, 1., 0.],
            [4., 1., 0.],
        ],
        &[0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7, 1, 5, 6],
    );
    tube.delete_face(4).unwrap();
    let m = scene.insert(Object::Mesh(tube)).unwrap();
    let mut faces = SelectionIndex::new(&scene, m, Face).unwrap();
    check(&faces.preview(&unit_box()).unwrap(), &[]);
    check(
        &faces.preview(&Intersect(unit_box().into())).unwrap(),
        &[0, 1, 2, 3],
    );
    check(&faces.preview(&Compare(Group, Eq, 3.)).unwrap(), &[3]);
    check(
        &faces.preview(&Compare(Normal(Z), Gt, 0.)).unwrap(),
        &[0, 1],
    );
    check(
        &faces
            .preview(&Compare(Attribute::Component, Eq, 4.))
            .unwrap(),
        &[2, 3],
    );
    check(
        &faces
            .preview(&Intersect(
                Sphere {
                    center: [-1., 0., 0.],
                    radius: 0.,
                }
                .into(),
            ))
            .unwrap(),
        &[0],
    );
    assert!(matches!(
        faces.explicit([4]),
        Err(Storage(StorageError::InactiveRow))
    ));
    let mut vertices = SelectionIndex::new(&scene, m, Vertex).unwrap();
    check(&vertices.preview(&unit_box()).unwrap(), &[1, 2, 5, 6]);
    check(
        &vertices.preview(&Compare(Color(Green), Eq, 1.)).unwrap(),
        &(0..8).collect::<Vec<_>>(),
    );
    check(
        &vertices.preview(&Compare(Normal(Z), Ge, 1.)).unwrap(),
        &(0..8).collect::<Vec<_>>(),
    );
    let mut components = SelectionIndex::new(&scene, m, Domain::Component).unwrap();
    check(&components.preview(&All).unwrap(), &[0, 4]);
    check(&components.explicit([4, 0, 4]).unwrap(), &[4, 0]);
    assert!(components.explicit([1]).is_err());
    assert!(matches!(
        faces.validate(&components.explicit([0]).unwrap()),
        Err(InvalidDomain)
    ));
}

#[test]
fn closed_sphere_and_box_filter_only_live_rows_across_pages() {
    let mut scene = Scene::default();
    let p = PAGE_LEN as u32;
    let mut g = Gaussians::new(0, gs_columns(2 * PAGE_LEN + 1)).unwrap();
    for i in 0..p {
        g.delete(i).unwrap();
    }
    for (i, x) in [(p, -1.), (p + 1, 1.), (p + 2, 1.0001), (2 * p, 1.)] {
        g.set_center(i, [x, 0., 0.]).unwrap();
    }
    let id = scene.insert(Object::Gaussians(g)).unwrap();
    let mut index = SelectionIndex::new(&scene, id, Gaussian).unwrap();
    for pred in [
        unit_box(),
        Sphere {
            center: [0.; 3],
            radius: 1.,
        },
    ] {
        assert!(
            index
                .preview(&pred)
                .unwrap()
                .members()
                .iter()
                .eq((p..=2 * p).filter(|&i| i != p + 2))
        );
    }
    check(
        &index
            .preview(&Aabb {
                min: [1., 0., 0.],
                max: [1., 0., 0.],
            })
            .unwrap(),
        &[p + 1, 2 * p],
    );
    check(
        &index
            .preview(&Sphere {
                center: [-1., 0., 0.],
                radius: 0.,
            })
            .unwrap(),
        &[p],
    );
    check(&index.preview(&Not(unit_box().into())).unwrap(), &[p + 2]);
}

#[test]
fn domain_handle_generation_session_and_invalid_predicates_fail_closed() {
    let (mut scene, m, g) = setup();
    assert!(matches!(
        SelectionIndex::new(&scene, m, Gaussian),
        Err(InvalidDomain)
    ));
    assert!(matches!(
        SelectionIndex::new(&scene, g, Vertex),
        Err(InvalidDomain)
    ));
    let mut index = SelectionIndex::new(&scene, g, Gaussian).unwrap();
    for invalid in [
        Aabb {
            min: [1.; 3],
            max: [0.; 3],
        },
        Sphere {
            center: [0.; 3],
            radius: -1.,
        },
        Sphere {
            center: [f64::NAN; 3],
            radius: 0.,
        },
        Compare(Opacity, Gt, f64::INFINITY),
    ] {
        assert!(matches!(index.preview(&invalid), Err(InvalidPredicate)));
    }
    assert!(matches!(
        index.preview(&Or(All.into(), Compare(Group, Eq, 0.).into())),
        Err(InvalidDomain)
    ));
    let pinned = index.explicit([1]).unwrap();
    let obj = scene.remove(g).unwrap();
    assert!(matches!(
        SelectionIndex::new(&scene, g, Gaussian),
        Err(Storage(StorageError::StaleHandle))
    ));
    let h = scene.insert(obj).unwrap();
    assert_eq!(g.slot(), h.slot());
    assert_ne!(g.generation(), h.generation());
    let new = SelectionIndex::new(&scene, h, Gaussian).unwrap();
    assert!(matches!(new.rebind(&pinned), Err(StaleSelection)));
    assert!(matches!(
        new.combine(&pinned, SetOp::Union, &new.explicit([0]).unwrap()),
        Err(StaleSelection)
    ));
    let root = store(scene.clone()).snapshot();
    let other = store(scene).snapshot();
    let old = SelectionIndex::at(&root, h, Gaussian)
        .unwrap()
        .explicit([1])
        .unwrap();
    assert!(matches!(
        SelectionIndex::at(&other, h, Gaussian)
            .unwrap()
            .validate(&old),
        Err(StaleSelection)
    ));
}

#[test]
fn read_only_preview_real_history_scalar_rebind_deletion_and_undo() {
    let (scene, m, g) = setup();
    let store = store(scene);
    let root = store.snapshot();
    let usage = store.usage();
    let mut mesh = SelectionIndex::at(&root, m, Vertex).unwrap();
    let mut gs = SelectionIndex::at(&root, g, Gaussian).unwrap();
    let sphere = Sphere {
        center: [1., 0., 0.],
        radius: 0.,
    };
    let opaque = Compare(Opacity, Ge, 0.5);
    let a = mesh.preview(&sphere).unwrap();
    let b = gs.preview(&opaque).unwrap();
    check(&a, &[0]);
    check(&b, &[0, 1, 2, 3]);
    assert_eq!(store.usage(), usage);
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
    assert_eq!(
        (root.undo_len(), root.redo_len(), root.state().rev()),
        (0, 0, 9)
    );
    let opts = Options {
        if_rev: None,
        reserve_bytes: 0,
        budget_bytes: 2 * PAGE_BYTES,
    };
    let mut batch = store
        .begin(opts, &[Step::On(m, 4), Step::On(g, 7)])
        .unwrap();
    batch.step(|e| e.write(Field::Position(X), 0, 3.)).unwrap();
    batch
        .step(|e| e.write(Field::OpacityLogit, 2, -3.))
        .unwrap();
    batch.commit().unwrap();
    let edited = store.snapshot();
    let mut current = SelectionIndex::at(&edited, m, Vertex).unwrap();
    let mut live = SelectionIndex::at(&edited, g, Gaussian).unwrap();
    for (idx, old) in [(&current, &a), (&live, &b)] {
        assert!(matches!(
            idx.resolve(old, Write::RequireNonEmpty),
            Err(StaleSelection)
        ));
        assert_eq!(idx.binding().rev, old.binding().rev + 1);
        assert_eq!(idx.binding().topology_rev, old.binding().topology_rev);
        let rebound = idx.rebind(old).unwrap();
        assert!(
            idx.validate(&rebound.selection)
                .unwrap()
                .iter()
                .eq(old.members().iter())
        );
    }
    check(&current.preview(&sphere).unwrap(), &[]);
    check(&live.preview(&opaque).unwrap(), &[0, 1, 3]);
    check(&mesh.preview(&sphere).unwrap(), &[0]); // Still pinned to the original root.
    assert_eq!(edited.undo_len(), 1);
    let mut del = store.begin(opts, &[Step::On(g, 8)]).unwrap();
    del.step(|e| e.delete_splat(0)).unwrap();
    del.commit().unwrap();
    let after = store.snapshot();
    let mut deleted = SelectionIndex::at(&after, g, Gaussian).unwrap();
    check(&deleted.preview(&All).unwrap(), &[1, 2, 3]);
    assert!(matches!(deleted.validate(&b), Err(StaleTopology)));
    assert!(matches!(deleted.rebind(&b), Err(AmbiguousMapping)));
    store.undo(after.tx_id()).unwrap();
    let restored = store.snapshot();
    let undo = SelectionIndex::at(&restored, g, Gaussian).unwrap();
    assert!(matches!(undo.validate(&b), Err(StaleSelection)));
    check(&undo.rebind(&b).unwrap().selection, &[0, 1, 2, 3]);
}
