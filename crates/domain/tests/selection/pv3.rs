//! PV3 cases from benchmarks/m0/protocol/plan.json. Candidate lists become
//! repeated source rows in the explicit relation. No coordinate fallback.
use super::*;

#[test]
fn reorder_duplicate_position_split_missing_merge_and_reversed() {
    let (before, m, _) = setup();
    let source = SelectionIndex::new(&before, m, Vertex).unwrap();
    let s = source.explicit([2, 0, 1]).unwrap();
    let mut scene = before.clone();
    let Object::Mesh(target) = scene.get_mut(m).unwrap() else {
        unreachable!()
    };
    *target = mesh(
        &[[1., 0., 0.], [0., 0., 0.], [0., 1., 0.], [0., 0., 0.]],
        &[0, 1, 2],
    );
    let index = SelectionIndex::new(&scene, m, Vertex).unwrap();
    assert!(matches!(index.rebind(&s), Err(AmbiguousMapping)));
    let map = |pairs: &[(u32, u32)]| {
        index.rebind_mapped(
            &source,
            &s,
            Mapping::Mesh {
                vertices: pairs,
                faces: &[(0, 0)],
            },
        )
    };
    let reordered = map(&[(0, 1), (1, 2), (2, 0), (3, 3)]).unwrap();
    assert_eq!(
        (reordered.retained, reordered.lost, reordered.added),
        (3, 0, 0)
    );
    let Target::Members(used) = index
        .resolve(&reordered.selection, Write::RequireNonEmpty)
        .unwrap()
    else {
        panic!()
    };
    assert!(used.iter().eq([0, 1, 2]));
    check(&s, &[2, 0, 1]);
    for (case, pairs) in [
        (
            "duplicate_position",
            vec![(0, 1), (0, 3), (1, 2), (2, 0), (3, 1), (3, 3)],
        ),
        ("split", vec![(0, 1), (1, 2), (1, 3), (2, 0)]),
        ("missing", vec![(0, 1), (2, 0), (3, 3)]),
        ("merge", vec![(0, 1), (1, 1), (2, 0), (3, 3)]),
        ("reversed", vec![(0, 1), (1, 0), (2, 2), (3, 3)]),
        ("missing_unselected", vec![(0, 1), (1, 2), (2, 0)]),
        (
            "destination_out_of_bounds",
            vec![(0, 1), (1, 2), (2, 0), (3, 4)],
        ),
        ("source_out_of_bounds", vec![(0, 1), (1, 2), (2, 0), (4, 3)]),
    ] {
        assert!(matches!(map(&pairs), Err(AmbiguousMapping)), "{case}");
    }
    let bad_faces = Mapping::Mesh {
        vertices: &[(0, 1), (1, 2), (2, 0), (3, 3)],
        faces: &[],
    };
    assert!(matches!(
        index.rebind_mapped(&source, &s, bad_faces),
        Err(AmbiguousMapping)
    ));
}

#[test]
fn camera_occluder_and_user_switch() {
    let (mut scene, m, g) = setup();
    let view = View {
        camera: 1,
        view_rev: 1,
        layer: 1,
        depth_policy: 1,
    };
    let world = SelectionIndex::new(&scene, m, Vertex).unwrap();
    let s1 = world.explicit([2, 0, 1]).unwrap();
    let mut screen = world.with_view(view, &[g]).unwrap();
    assert!(matches!(screen.preview(&All), Err(InvalidPredicate)));
    let pinned = screen.explicit([2, 0, 1]).unwrap();
    for changed in [
        View {
            view_rev: 2,
            ..view
        },
        View {
            depth_policy: 2,
            ..view
        },
        View { camera: 2, ..view },
        View { layer: 2, ..view },
    ] {
        let other = SelectionIndex::new(&scene, m, Vertex)
            .unwrap()
            .with_view(changed, &[g])
            .unwrap();
        assert!(matches!(other.validate(&pinned), Err(StaleView)));
        assert!(matches!(other.rebind(&pinned), Err(StaleView)));
    }
    let Object::Gaussians(gs) = scene.get_mut(g).unwrap() else {
        unreachable!()
    };
    gs.set_center(1, [3.; 3]).unwrap();
    let live = SelectionIndex::new(&scene, m, Vertex).unwrap();
    let s8 = live.explicit([3]).unwrap();
    assert!(live.validate(&s8).unwrap().iter().eq([3]));
    assert!(live.validate(&s1).unwrap().iter().eq([2, 0, 1]));
    let now = live.with_view(view, &[g]).unwrap();
    assert!(matches!(now.validate(&pinned), Err(StaleRev)));
    assert!(matches!(now.rebind(&pinned), Err(StaleRev)));
}

#[test]
fn stale_after_vertex_move_or_removal_and_reselection() {
    let (mut scene, m, _) = setup();
    let s = SelectionIndex::new(&scene, m, Vertex)
        .unwrap()
        .explicit([2, 0, 1])
        .unwrap();
    let Object::Mesh(mesh) = scene.get_mut(m).unwrap() else {
        unreachable!()
    };
    mesh.set_position(1, [1., 0., 0.]).unwrap();
    let moved = SelectionIndex::new(&scene, m, Vertex).unwrap();
    assert!(matches!(moved.validate(&s), Err(StaleSelection)));
    check(&moved.rebind(&s).unwrap().selection, &[2, 0, 1]);
    let Object::Mesh(mesh) = scene.get_mut(m).unwrap() else {
        unreachable!()
    };
    mesh.delete_vertex(2).unwrap();
    let mut changed = SelectionIndex::new(&scene, m, Vertex).unwrap();
    assert!(matches!(changed.rebind(&s), Err(AmbiguousMapping)));
    check(&changed.preview(&All).unwrap(), &[0, 1, 3]);
    check(
        &SelectionIndex::new(&scene, m, Face)
            .unwrap()
            .preview(&All)
            .unwrap(),
        &[],
    );
}

#[test]
fn gaussian_reorder_checks_tombstones_and_unselected_rows_too() {
    let (mut before, _, g) = setup();
    let Object::Gaussians(gs) = before.get_mut(g).unwrap() else {
        unreachable!()
    };
    gs.delete(2).unwrap();
    let source = SelectionIndex::new(&before, g, Gaussian).unwrap();
    let s = source.explicit([3, 0, 3]).unwrap();
    let mut after = before.clone();
    let Object::Gaussians(target) = after.get_mut(g).unwrap() else {
        unreachable!()
    };
    *target = Gaussians::new(0, gs_columns(4)).unwrap();
    target.delete(0).unwrap();
    let index = SelectionIndex::new(&after, g, Gaussian).unwrap();
    let map = |p: &[(u32, u32)]| index.rebind_mapped(&source, &s, Mapping::Gaussian(p));
    check(&map(&[(0, 1), (1, 3), (3, 2)]).unwrap().selection, &[2, 1]);
    for bad in [
        [(0, 1), (1, 2), (3, 2)],
        [(0, 1), (1, 0), (3, 2)],
        [(0, 1), (2, 3), (3, 2)],
        [(0, 1), (1, 4), (3, 2)],
        [(0, 1), (0, 1), (3, 2)],
    ] {
        assert!(matches!(map(&bad), Err(AmbiguousMapping)));
    }
    let empty = source.explicit([]).unwrap();
    check(
        &index
            .rebind_mapped(
                &source,
                &empty,
                Mapping::Gaussian(&[(0, 1), (1, 3), (3, 2)]),
            )
            .unwrap()
            .selection,
        &[],
    );
}

#[test]
fn rebind_face_and_component_order_needs_consistent_incidence() {
    let (mut before, m, _) = setup();
    let Object::Mesh(old) = before.get_mut(m).unwrap() else {
        unreachable!()
    };
    *old = mesh(&[[0.; 3]; 6], &[0, 1, 2, 3, 4, 5]);
    let mut after = before.clone();
    let Object::Mesh(new) = after.get_mut(m).unwrap() else {
        unreachable!()
    };
    *new = mesh(&[[0.; 3]; 6], &[0, 1, 2, 3, 4, 5]);
    let vertices = [(0, 4), (1, 5), (2, 3), (3, 2), (4, 0), (5, 1)];
    for (domain, ids, expected) in [(Face, [0, 1], [1, 0]), (Domain::Component, [0, 3], [3, 0])] {
        let source = SelectionIndex::new(&before, m, domain).unwrap();
        let destination = SelectionIndex::new(&after, m, domain).unwrap();
        let s = source.explicit(ids).unwrap();
        let rebind = |faces: &[(u32, u32)]| {
            destination.rebind_mapped(
                &source,
                &s,
                Mapping::Mesh {
                    vertices: &vertices,
                    faces,
                },
            )
        };
        check(&rebind(&[(0, 1), (1, 0)]).unwrap().selection, &expected);
        assert!(matches!(rebind(&[(0, 0), (1, 1)]), Err(AmbiguousMapping)));
    }
}

#[test]
fn divergent_roots_cannot_reuse_an_index_or_remap_stable_ids() {
    let (mut scene, _, g) = setup();
    let mut branch = scene.clone();
    let Object::Gaussians(left) = scene.get_mut(g).unwrap() else {
        unreachable!()
    };
    left.set_opacity_logit(1, -4.).unwrap();
    let Object::Gaussians(right) = branch.get_mut(g).unwrap() else {
        unreachable!()
    };
    right.set_opacity_logit(2, -4.).unwrap();
    let mut a = SelectionIndex::new(&scene, g, Gaussian).unwrap();
    let mut b = SelectionIndex::new(&branch, g, Gaussian).unwrap();
    let low = Compare(Opacity, Lt, 0.05);
    let frozen = a.preview(&low).unwrap();
    check(&frozen, &[1]);
    check(&b.preview(&low).unwrap(), &[2]);
    assert!(matches!(b.validate(&frozen), Err(StaleSelection)));
    check(&b.rebind(&frozen).unwrap().selection, &[1]);
    let swapped = Mapping::Gaussian(&[(0, 0), (1, 2), (2, 1), (3, 3)]);
    assert!(matches!(
        b.rebind_mapped(&a, &frozen, swapped),
        Err(AmbiguousMapping)
    ));
}
