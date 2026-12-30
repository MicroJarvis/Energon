//! Faults applied only in unit builds, after actual page edits or encoding.
//! No driver, caller-supplied report or wire parameter can request them.
use super::*;
use crate::{
    Fault, GaussianColumns, MeshColumns, Metadata, Options, Scene, SceneStore, Step,
    deform::{Affine, Field, Orientation},
    weight_field::{Constraints, Mode},
};
use energon_core::{Column, PAGE_BYTES};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

const LAST: u32 = PAGE_LEN as u32;
const OPT: Options = Options {
    if_rev: None,
    reserve_bytes: 0,
    budget_bytes: usize::MAX,
};
const MOVE: Driver<'static> = Driver::Rigid {
    rotation: Mat3::IDENTITY,
    translation: [0., 0., 0.25],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inject {
    None,
    Nonfinite,
    Infinite,
    ZeroScale,
    Overflow,
    Rotation,
    Singular,
    FixedSh,
    Missing,
    Sample,
    Truncated,
    Sh,
    Pose,
    Center,
    DecodedSingular,
    Unwind,
}

thread_local! {static INJECT:Cell<Inject>=const{Cell::new(Inject::None)};}

pub(in crate::proxy) fn inject_report(report: &mut Report) {
    let row = report
        .coverage
        .iter_mut()
        .find(|c| c.check == Check::NewIntersections)
        .unwrap();
    match INJECT.get() {
        Inject::Missing => {
            row.status = Status::Skipped;
            row.checked = 0;
        }
        Inject::Sample => row.checked -= 1,
        _ => {}
    }
}

// The first axis is proportional to (1,2,2). Both thin directions
// disappear on addition, leaving identical second and third rows.
const Q: [f32; 4] = [0.57735026, 0.57735026, 0., 0.57735026];
pub(in crate::proxy) fn inject_draft(mut g: Gaussians) -> Gaussians {
    match INJECT.get() {
        Inject::Nonfinite => g.set_center(LAST, [f32::NAN; 3]).unwrap(),
        Inject::Infinite => g.set_sh_rest(LAST, 44, f32::INFINITY).unwrap(),
        Inject::ZeroScale => g.set_log_scale(LAST, [-200.; 3]).unwrap(),
        Inject::Overflow => g.set_log_scale(LAST, [100.; 3]).unwrap(),
        Inject::Rotation => g.set_rotation_wxyz(LAST, [0.75, 0., 0., 0.]).unwrap(),
        Inject::Singular => {
            g.set_rotation_wxyz(LAST, Q).unwrap();
            g.set_log_scale(LAST, [0., -60., -60.]).unwrap();
        }
        Inject::FixedSh => g.set_sh_rest(LAST, 44, f32::from_bits(1)).unwrap(),
        _ => {}
    }
    g
}

pub(in crate::proxy) fn inject_bytes(mut bytes: Vec<u8>) -> Vec<u8> {
    if INJECT.get() == Inject::None {
        return bytes;
    }
    let offset = bytes.len() - WIDTH * 4;
    let mut set = |i: usize, x: f32| {
        bytes[offset + 4 * i..offset + 4 * i + 4].copy_from_slice(&x.to_le_bytes())
    };
    match INJECT.get() {
        Inject::Sh => set(50, 0.125),
        Inject::Center => set(0, 0.75),
        Inject::Pose => {
            set(55, 0.);
            set(56, 1.);
        }
        Inject::DecodedSingular => {
            for (i, x) in Q.into_iter().enumerate() {
                set(55 + i, x);
            }
            set(52, 0.);
            set(53, -60.);
            set(54, -60.);
        }
        Inject::Truncated => {
            bytes.pop();
        }
        Inject::Unwind => panic!("injected after encoding"),
        _ => {}
    }
    bytes
}

fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|f| {
            let path = f.unwrap().path();
            let data = fs::read(&path).unwrap();
            (path, data)
        })
        .collect()
}

fn setup(full: bool) -> (PathBuf, SceneStore, SceneStore, Handle, Registration) {
    let dir = std::env::temp_dir().join(format!("p5-{}-{full}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let p = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
    let mesh = Mesh::new(MeshColumns {
        positions: from_fn(|i| {
            Column::from_slice(
                &(0..9)
                    .map(|j| p[j % 3][i] + if j >= 6 && i == 0 { 4. } else { 0. })
                    .collect::<Vec<_>>(),
            )
        }),
        corner_vertices: Column::from_slice(&[0, 1, 2, 3, 4, 5, 6, 7, 8]),
        ..Default::default()
    })
    .unwrap();
    let col = |x| Column::filled(PAGE_LEN + 1, x);
    let mut g = Gaussians::new(
        3,
        GaussianColumns {
            centers: [0.25, 0., 0.].map(col),
            rotations_wxyz: [1., 0., 0., 0.].map(col),
            log_scales: [-5., -6., -7.].map(col),
            opacity_logits: col(1.),
            sh_dc: from_fn(|_| col(0.)),
            sh_rest: (0..45).map(|_| col(0.)).collect(),
        },
    )
    .unwrap();
    for id in 1..LAST {
        g.delete(id).unwrap();
    }
    g.set_center(0, [0., 0., 0.]).unwrap();
    let mut pages = HashSet::new();
    mesh.collect_pages(&mut pages);
    g.collect_pages(&mut pages);
    let n = pages.len();
    drop(pages);
    // As in P4, only the two target assets can spill. Make both entirely
    // cold before creating an existing redo edge with a metadata edit.
    let z = Column::filled(8935 * PAGE_LEN, 0.);
    let ballast = Gaussians::new(
        0,
        GaussianColumns {
            centers: from_fn(|_| z.clone()),
            rotations_wxyz: from_fn(|_| z.clone()),
            log_scales: from_fn(|_| z.clone()),
            sh_dc: from_fn(|_| z.clone()),
            opacity_logits: z,
            ..Default::default()
        },
    )
    .unwrap();
    let mut scene = Scene::default();
    let filler = scene.insert(Object::Gaussians(ballast)).unwrap();
    let meta = |s: &str| Metadata {
        name: s.into(),
        rev: 1,
    };
    let pin = SceneStore::new(scene.clone(), 1, usize::MAX, meta).unwrap();
    let mesh = scene.insert(Object::Mesh(mesh)).unwrap();
    let gs = scene.insert(Object::Gaussians(g)).unwrap();
    let limit = if full {
        n * PAGE_BYTES
    } else {
        energon_core::SPILL_QUOTA
    };
    let store =
        SceneStore::new_with_spill_quota(scene, 1, usize::MAX, meta, Some(dir.clone()), limit)
            .unwrap();
    let mut batch = store
        .begin(
            OPT,
            &[Step::On(filler, 1), Step::On(mesh, 1), Step::On(gs, 1)],
        )
        .unwrap();
    for _ in 0..3 {
        batch
            .step(|e| {
                e.set_visible(false);
                Ok(())
            })
            .unwrap();
    }
    batch.commit().unwrap();
    store.flush_spills().unwrap();
    assert_eq!(files(&dir).len(), n);
    let mut batch = store.begin(OPT, &[Step::On(gs, 2)]).unwrap();
    batch
        .step(|e| {
            e.rename("temporary");
            Ok(())
        })
        .unwrap();
    batch.commit().unwrap();
    store.undo(store.snapshot().tx_id()).unwrap();
    let reg = Registration {
        mesh,
        gs,
        mesh_rev: 2,
        gs_rev: 4,
        max_distance_m: 1.,
    };
    (dir, pin, store, filler, reg)
}

fn retry(store: &SceneStore, b: &ProxyBinding) {
    let reg = b.registration();
    let before = store.snapshot();
    let follow = follow_checked(store, Some(b), b.version(), MOVE, Fixed::default(), OPT).unwrap();
    assert_eq!(follow.report.retained_intersections, 1);
    assert!(
        follow
            .report
            .coverage
            .iter()
            .all(|c| c.status == Status::Checked && c.checked == c.required)
    );
    let check = |root: &Snapshot, z: f32| {
        let Object::Mesh(m) = root.state().objects().get(reg.mesh).unwrap() else {
            unreachable!()
        };
        let Object::Gaussians(g) = root.state().objects().get(reg.gs).unwrap() else {
            unreachable!()
        };
        assert_eq!(m.position(8).unwrap()[2], z);
        assert_eq!(g.center(LAST).unwrap()[2], z);
    };
    let next = store.snapshot();
    assert_eq!(
        (next.undo_len(), next.redo_len()),
        (before.undo_len() + 1, 0)
    );
    for id in [reg.mesh, reg.gs] {
        assert!(next.state().metadata(id).unwrap().rev > before.state().metadata(id).unwrap().rev);
    }
    check(&before, 0.);
    check(&next, 0.25);
    store.undo(next.tx_id()).unwrap();
    let undo = store.snapshot();
    check(&undo, 0.);
    store.redo(undo.tx_id()).unwrap();
    check(&store.snapshot(), 0.25);
    println!("retry=one_joint_edit preserved_pairs=1 undo+redo=ok");
}

#[test]
#[ignore = "144 MiB real spills, sparse second page and pre-existing redo"]
fn atomic_rejections() {
    let (dir, pin, store, _, reg) = setup(false);
    let root = store.snapshot();
    let b = bind(&root, reg).unwrap();
    let index = |id, domain| SelectionIndex::at(&root, id, domain).unwrap();
    let vertices = index(reg.mesh, Domain::Vertex).explicit([1]).unwrap();
    let gs = index(reg.gs, Domain::Gaussian).explicit([LAST]).unwrap();
    let locks = Fixed {
        vertices: Some(&vertices),
        gaussians: None,
    };
    let splats = Fixed {
        vertices: None,
        gaussians: Some(&gs),
    };
    let free = Fixed::default();
    let ledger = || {
        (
            store.usage(),
            store.cold_stats(),
            store.history_stats(),
            store.spill_stats().disk,
        )
    };
    let original = ledger();
    assert_eq!((root.undo_len(), root.redo_len()), (1, 1));
    let verify = |bytes| {
        store.flush_spills().unwrap();
        let after = store.snapshot();
        assert!(Arc::ptr_eq(&root, &after));
        assert_eq!((after.undo_len(), after.redo_len()), (1, 1));
        assert_eq!(after.state().metadata(reg.gs).unwrap().rev, 4);
        assert_eq!(after.state().metadata(reg.mesh).unwrap().rev, 2);
        assert_eq!(ledger(), original);
        assert_eq!(files(&dir), bytes);
        assert_eq!(vertices.members().iter().collect::<Vec<_>>(), [1]);
        assert_eq!(gs.members().iter().collect::<Vec<_>>(), [LAST]);
    };
    let reject = |driver: Driver<'_>, fixed: Fixed<'_>, fault: Inject, opt: Options| {
        let bytes = files(&dir);
        INJECT.set(fault);
        let e = follow_checked(&store, Some(&b), b.version(), driver, fixed, opt).unwrap_err();
        INJECT.set(Inject::None);
        verify(bytes);
        let first = e
            .report
            .coverage
            .iter()
            .position(|c| c.status != Status::Checked || c.checked != c.required)
            .unwrap();
        let item = &e.report.coverage[first];
        if !matches!(fault, Inject::Missing | Inject::Sample) {
            assert!(
                e.report.coverage[first + 1..]
                    .iter()
                    .all(|c| c.status == Status::Skipped && c.checked == 0)
            );
        }
        println!(
            "cold_pages={} redo=1 root+selection+ledger+bytes=unchanged {fault:?} {item:?} {:?}",
            original.1.0, e.cause
        );
        e.cause
    };
    let tiny = Driver::Rigid {
        rotation: Mat3::IDENTITY,
        translation: [f64::from_bits(1), 0., 0.],
    };
    assert_eq!(
        reject(tiny, locks, Inject::None, OPT),
        Error::FixedVertex(1)
    );
    assert_eq!(
        reject(tiny, splats, Inject::None, OPT),
        Error::FixedGaussian(LAST, Attribute::Position)
    );
    assert_eq!(
        reject(
            Driver::Positions(&[(1, [1., 0., 1e-30])]),
            locks,
            Inject::None,
            OPT
        ),
        Error::FixedVertex(1)
    );
    assert_eq!(
        reject(Driver::Positions(&[]), splats, Inject::FixedSh, OPT),
        Error::FixedGaussian(LAST, Attribute::Sh)
    );
    let turn = Driver::Rigid {
        rotation: Mat3::from_diagonal([1., -1., -1.]),
        translation: [0.; 3],
    };
    assert_eq!(
        reject(turn, splats, Inject::None, OPT),
        Error::FixedGaussian(LAST, Attribute::Rotation)
    );
    for (v, reason) in [(-1., Error::Fold(2)), (0., Error::DegenerateFace(2))] {
        assert_eq!(
            reject(
                Driver::Positions(&[(8, [4., v, 0.])]),
                free,
                Inject::None,
                OPT
            ),
            reason
        );
    }
    // Before {0,1}, after {1,2}. Face two has no attached Gaussian.
    let swap = [(3, [4., 0., 0.]), (4, [5., 0., 0.]), (5, [4., 1., 0.])];
    assert_eq!(
        reject(Driver::Positions(&swap), free, Inject::None, OPT),
        Error::NewIntersection([1, 2])
    );
    let field = |z, dx| Driver::Weighted {
        field: Field::Affine(Affine::new(Mat3::from_diagonal([1., 1., z]), [dx, 0., 0.]).unwrap()),
        constraints: Constraints {
            mode: Mode::Euclidean,
            radius_m: 1.,
            controls: &[0],
            fixed: &[],
        },
    };
    for (z, orientation) in [
        (0., Orientation::Singular),
        (-f64::from_bits(1), Orientation::Folded),
    ] {
        assert_eq!(
            reject(field(z, 0.), free, Inject::None, OPT),
            Error::VertexOrientation(0, orientation)
        );
    }
    // At x=.25, w=3/16 and dw/dx=-5/2 for radius .5.
    // 1 + w/2 + (.25/2 + .3125) * dw/dx is exactly zero.
    let local = |radius_m| Driver::Weighted {
        field: Field::Affine(
            Affine::new(Mat3::from_diagonal([1.5, 1., 1.]), [0.3125, 0., 0.]).unwrap(),
        ),
        constraints: Constraints {
            mode: Mode::Euclidean,
            radius_m,
            controls: &[0],
            fixed: &[],
        },
    };
    assert_eq!(
        reject(local(0.5), free, Inject::None, OPT),
        Error::CenterOrientation(LAST, Orientation::Singular)
    );
    // At radius .2 the centre is N1-fixed even though its face moves.
    assert_eq!(
        reject(local(0.2), free, Inject::None, OPT),
        Error::FixedGaussian(LAST, Attribute::Position)
    );
    // At x=.25 the mask slope is -2.109375. All mesh jets are positive.
    assert_eq!(
        reject(field(1., 0.6), free, Inject::None, OPT),
        Error::CenterOrientation(LAST, Orientation::Folded)
    );
    for (fault, attr) in [
        (Inject::Infinite, Attribute::Sh),
        (Inject::Nonfinite, Attribute::Position),
        (Inject::ZeroScale, Attribute::Scale),
        (Inject::Overflow, Attribute::Scale),
        (Inject::Rotation, Attribute::Rotation),
        (Inject::Singular, Attribute::Covariance),
        (Inject::DecodedSingular, Attribute::Covariance),
    ] {
        assert_eq!(
            reject(MOVE, free, fault, OPT),
            Error::InvalidGaussian(LAST, attr)
        );
    }
    for (fault, attr) in [
        (Inject::Sh, Attribute::Sh),
        (Inject::Pose, Attribute::Rotation),
        (Inject::Center, Attribute::Position),
    ] {
        assert_eq!(
            reject(MOVE, free, fault, OPT),
            Error::Mismatch(reg.gs, Some(LAST), attr)
        );
    }
    assert!(matches!(
        reject(MOVE, free, Inject::Truncated, OPT),
        Error::Codec(Codec::GaussianPly, _)
    ));
    for fault in [Inject::Missing, Inject::Sample] {
        assert_eq!(
            reject(MOVE, free, fault, OPT),
            Error::Incomplete(Check::NewIntersections)
        );
    }
    assert!(matches!(
        reject(
            MOVE,
            free,
            Inject::None,
            Options {
                budget_bytes: 3 * PAGE_BYTES,
                ..OPT
            }
        ),
        Error::Transaction(Failure {
            step: 2,
            fault: Fault::ResourceLimit,
            ..
        })
    ));
    let bytes = files(&dir);
    INJECT.set(Inject::Unwind);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| follow(
            &store,
            Some(&b),
            b.version(),
            MOVE,
            OPT
        )))
        .is_err()
    );
    INJECT.set(Inject::None);
    verify(bytes);
    println!("unwind_after_encode=restored");
    let (file, data) = files(&dir).pop_last().unwrap();
    let mut altered = data.clone();
    altered[13] ^= 1;
    fs::write(&file, altered).unwrap();
    assert_eq!(
        reject(MOVE, free, Inject::None, OPT),
        Error::Storage(StorageError::ColdCorrupt)
    );
    fs::remove_file(&file).unwrap();
    assert_eq!(
        reject(MOVE, free, Inject::None, OPT),
        Error::Storage(StorageError::ColdIo)
    );
    fs::write(file, data).unwrap();
    index(reg.mesh, Domain::Vertex).validate(&vertices).unwrap();
    index(reg.gs, Domain::Gaussian).validate(&gs).unwrap();
    retry(&store, &b);
    let now = store.snapshot();
    let current = bind(
        &now,
        Registration {
            mesh_rev: now.state().metadata(reg.mesh).unwrap().rev,
            gs_rev: now.state().metadata(reg.gs).unwrap().rev,
            ..reg
        },
    )
    .unwrap();
    assert!(matches!(
        follow_checked(&store, Some(&current), current.version(), MOVE, splats, OPT)
            .unwrap_err()
            .cause,
        Error::FixedSelection(_, _)
    ));
    drop((root, now, pin));
    store.close().unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
#[ignore = "full cold quota with live files and pre-existing redo"]
fn full_quota() {
    let (dir, pin, store, filler, reg) = setup(true);
    let root = store.snapshot();
    let b = bind(&root, reg).unwrap();
    let before = || {
        (
            files(&dir),
            store.usage(),
            store.history_stats(),
            store.spill_stats().disk,
            store.cold_stats(),
        )
    };
    let initial = before();
    assert_eq!(initial.3.live, initial.3.limit);
    let selection = SelectionIndex::at(&root, reg.gs, Domain::Gaussian)
        .unwrap()
        .explicit([LAST])
        .unwrap();
    let err =
        follow_checked(&store, Some(&b), b.version(), MOVE, Fixed::default(), OPT).unwrap_err();
    assert!(matches!(
        err.cause,
        Error::Transaction(Failure {
            fault: Fault::Storage(StorageError::ColdQuota),
            ..
        })
    ));
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
    assert_eq!((root.undo_len(), root.redo_len()), (1, 1));
    assert_eq!(before(), initial);
    SelectionIndex::at(&store.snapshot(), reg.gs, Domain::Gaussian)
        .unwrap()
        .validate(&selection)
        .unwrap();
    println!(
        "full={:?} redo=1 ledger+root+selection+bytes=unchanged {:?}",
        initial.3, err.cause
    );
    // Make the ballast visible, relieving pressure without changing
    // either target, quota, session or binding.
    let mut batch = store.begin(OPT, &[Step::On(filler, 2)]).unwrap();
    batch
        .step(|e| {
            e.set_visible(true);
            Ok(())
        })
        .unwrap();
    batch.commit().unwrap();
    retry(&store, &b);
    drop((pin, root));
    store.close().unwrap();
    fs::remove_dir(dir).unwrap();
}
