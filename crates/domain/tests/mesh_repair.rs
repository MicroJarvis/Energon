use energon_core::Column;
use energon_domain::{
    Mesh, MeshColumns,
    mesh_repair::{RepairOptions, repair_mesh},
};

fn mesh(positions: &[[f32; 3]], corners: &[u32]) -> Mesh {
    Mesh::new(MeshColumns {
        positions: std::array::from_fn(|axis| {
            Column::from_slice(&positions.iter().map(|p| p[axis]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(corners),
        ..MeshColumns::default()
    })
    .unwrap()
}

#[test]
fn removes_exact_degenerate_and_duplicate_faces_with_source_rows() {
    let source = mesh(
        &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        &[0, 1, 2, 2, 1, 0, 1, 0, 3],
    );
    let (repaired, report) = repair_mesh(
        &source,
        RepairOptions {
            weld: false,
            weld_tolerance: None,
        },
    )
    .unwrap();
    let repaired = repaired.unwrap();
    assert_eq!(report.removed_degenerate_faces, vec![]);
    assert_eq!(report.removed_duplicate_faces, vec![[0, 1]]);
    assert_eq!(repaired.faces().iter().collect::<Vec<_>>(), vec![0, 2]);
    assert_eq!(repaired.triangle(0).unwrap(), [0, 1, 2]);
}

#[test]
fn splits_two_shells_touching_at_one_vertex() {
    let source = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [-1., 0., 0.],
            [0., -1., 0.],
        ],
        &[0, 1, 2, 0, 3, 4],
    );
    let (repaired, report) = repair_mesh(
        &source,
        RepairOptions {
            weld: false,
            weld_tolerance: None,
        },
    )
    .unwrap();
    let repaired = repaired.unwrap();
    assert!(report.split_vertices.contains(&0));
    assert!(repaired.columns().positions[0].len() > source.columns().positions[0].len());
    assert_eq!(repaired.faces().iter().count(), 2);
}

#[test]
fn welds_coincident_islands_then_deduplicates_faces() {
    let source = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
        ],
        &[0, 1, 2, 3, 4, 5],
    );
    let (repaired, report) = repair_mesh(&source, RepairOptions::default()).unwrap();
    let repaired = repaired.unwrap();
    assert_eq!(repaired.faces().iter().collect::<Vec<_>>(), vec![0]);
    assert_eq!(report.welds.len(), 3);
    assert_eq!(report.removed_duplicate_faces, vec![[0, 1]]);
}

#[test]
fn splits_three_face_shared_edge_and_rejects_winding_defects() {
    let source = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [0., -1., 0.],
            [0., 0., 1.],
        ],
        &[0, 1, 2, 1, 0, 3, 0, 1, 4],
    );
    let (repaired, report) = repair_mesh(
        &source,
        RepairOptions {
            weld: false,
            weld_tolerance: None,
        },
    )
    .unwrap();
    assert!(report.split_vertices.contains(&0));
    assert!(report.split_vertices.contains(&1));
    assert_eq!(repaired.unwrap().faces().iter().count(), 3);

    let winding = mesh(
        &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., -1., 0.]],
        &[0, 1, 2, 0, 1, 3],
    );
    assert!(repair_mesh(&winding, RepairOptions::default()).is_err());
}

#[test]
fn unchanged_mesh_returns_no_replacement() {
    let source = mesh(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]], &[0, 1, 2]);
    let (repaired, report) = repair_mesh(&source, RepairOptions::default()).unwrap();
    assert!(repaired.is_none());
    assert!(!report.changed);
}

#[test]
fn explicit_marked_seam_blocks_coincident_weld() {
    let mut source = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
        ],
        &[0, 1, 2, 3, 4, 5],
    );
    source.mark_seam(0).unwrap();
    let (repaired, report) = repair_mesh(&source, RepairOptions::default()).unwrap();
    assert!(repaired.is_some());
    assert!(
        report
            .welds
            .iter()
            .all(|weld| weld.first != 0 && weld.first != 1)
    );
    assert!(
        report
            .rejected_welds
            .iter()
            .any(|rejection| { rejection.reason.contains("Marked") })
    );
}
