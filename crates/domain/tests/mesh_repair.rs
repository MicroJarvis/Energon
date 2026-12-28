use energon_core::Column;
use energon_domain::{
    Mesh, MeshColumns, mesh_diagnostics,
    mesh_repair::{RepairOptions, VertexDisposition, repair_mesh},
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
    assert!(repaired.is_none());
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

#[test]
fn f1_degeneracy_is_axis_and_corner_order_invariant() {
    let base = [[0., 0., 0.], [2., 2., 0.], [1., 1., 2_f32.powi(-40)]];
    for axis in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        for corners in [
            [0, 1, 2],
            [1, 2, 0],
            [2, 0, 1],
            [0, 2, 1],
            [2, 1, 0],
            [1, 0, 2],
        ] {
            let positions = base.map(|p| [p[axis[0]], p[axis[1]], p[axis[2]]]);
            let source = mesh(&positions, &corners);
            let (_, report) = repair_mesh(
                &source,
                RepairOptions {
                    weld: false,
                    weld_tolerance: None,
                },
            )
            .unwrap();
            assert_eq!(report.removed_degenerate_faces, vec![0]);
        }
    }
}

#[test]
fn old_tombstones_stay_deleted_on_a_second_repair() {
    let source = mesh(
        &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 0.]],
        &[0, 1, 2, 3, 2, 1],
    );
    let (first, first_report) = repair_mesh(&source, RepairOptions::default()).unwrap();
    let first = first.unwrap();
    assert!(first_report.changed);
    assert_eq!(first.faces().iter().collect::<Vec<_>>(), vec![0]);
    assert!(!first.faces().is_active(1).unwrap());
    let (second, second_report) = repair_mesh(&first, RepairOptions::default()).unwrap();
    assert!(second.is_none());
    assert!(!second_report.changed);
    assert_eq!(second_report.changed_count(), 0);
    assert!(!first.faces().is_active(1).unwrap());
}

#[test]
fn single_corner_attribute_barriers_are_checked_before_any_weld() {
    let positions = [
        [0., 0., 0.],
        [1., 0., 0.],
        [0., 1., 0.],
        [1., 0., 0.],
        [0., 0., 0.],
        [1., -1., 0.],
    ];
    let mut source = Mesh::new(MeshColumns {
        positions: std::array::from_fn(|axis| {
            Column::from_slice(&positions.iter().map(|p| p[axis]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(&[0, 1, 2, 3, 4, 5]),
        uv_sets: vec![[Column::filled(6, 0.), Column::filled(6, 0.)]],
        ..MeshColumns::default()
    })
    .unwrap();
    source.set_corner_uv(0, 3, [1., 1.]).unwrap();
    let (repaired, report) = repair_mesh(&source, RepairOptions::default()).unwrap();
    assert!(repaired.is_none());
    assert!(report.welds.is_empty());
    assert!(
        report
            .rejected_welds
            .iter()
            .any(|r| r.reason.contains("Uv"))
    );
}

#[test]
fn representative_distance_blocks_chain_welding() {
    let e = 2_f32.powi(-20);
    let source = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [e, 0., 0.],
            [0., -1., 0.],
            [2. * e, 0., 0.],
            [-1., 0., 0.],
        ],
        &[0, 1, 2, 1, 3, 4, 4, 5, 6],
    );
    let (_, report) = repair_mesh(
        &source,
        RepairOptions {
            weld: true,
            weld_tolerance: Some(f64::from(e)),
        },
    )
    .unwrap();
    assert_eq!(report.welds.len(), 1);
    assert!(
        report
            .rejected_welds
            .iter()
            .any(|r| r.reason.contains("representative_distance"))
    );
}

#[test]
fn dangerous_welds_preserve_openings_and_reject_pinches() {
    let e = 2_f32.powi(-20);
    let close = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [0., 0., 1.],
            [0., 0., -e],
        ],
        &[0, 2, 1, 4, 1, 3, 4, 3, 2, 1, 2, 3],
    );
    let (close_out, close_report) = repair_mesh(&close, RepairOptions::default()).unwrap();
    assert!(close_out.is_none());
    assert!(close_report.welds.is_empty());

    let pinch = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [e, 0., 0.],
            [-1., 0., 0.],
            [0., -1., 0.],
        ],
        &[0, 1, 2, 3, 4, 5],
    );
    let (pinch_out, pinch_report) = repair_mesh(&pinch, RepairOptions::default()).unwrap();
    assert!(pinch_out.is_none());
    assert!(pinch_report.welds.is_empty());
}

#[test]
fn split_outputs_and_ids_are_deterministic() {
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
    let mut expected = None;
    for _ in 0..16 {
        let (repaired, report) = repair_mesh(
            &source,
            RepairOptions {
                weld: false,
                weld_tolerance: None,
            },
        )
        .unwrap();
        let repaired = repaired.unwrap();
        let value = (
            repaired
                .faces()
                .iter()
                .filter_map(|f| repaired.triangle(f).ok())
                .collect::<Vec<_>>(),
            report.vertices,
        );
        if let Some(expected) = &expected {
            assert_eq!(expected, &value);
        } else {
            expected = Some(value);
        }
    }
    let (first, _) = repair_mesh(
        &source,
        RepairOptions {
            weld: false,
            weld_tolerance: None,
        },
    )
    .unwrap();
    let first = first.unwrap();
    let (second, second_report) = repair_mesh(&first, RepairOptions::default()).unwrap();
    assert!(second.is_none());
    assert!(!second_report.changed);
}

fn assert_split_shape(
    positions: &[[f32; 3]],
    corners: &[u32],
    vertices: usize,
    boundary_edges: usize,
    boundary_loops: usize,
) {
    let source = mesh(positions, corners);
    let (repaired, report) = repair_mesh(
        &source,
        RepairOptions {
            weld: false,
            weld_tolerance: None,
        },
    )
    .unwrap();
    let repaired = repaired.expect("non-manifold input must split");
    let diagnostic = mesh_diagnostics::diagnose(&repaired).unwrap();
    assert_eq!(repaired.faces().iter().count(), corners.len() / 3);
    assert_eq!(repaired.vertices().iter().count(), vertices);
    assert_eq!(diagnostic.boundary_edges, boundary_edges);
    assert_eq!(
        diagnostic.boundary_loops,
        mesh_diagnostics::Metric::Measured(boundary_loops)
    );
    assert_eq!(diagnostic.non_manifold_edges, 0);
    assert!(diagnostic.non_manifold_vertices.is_empty());
    assert_eq!(diagnostic.degenerate_faces, Vec::<u32>::new());
    assert!(report.changed);
}

#[test]
fn non_manifold_edge_pairing_prefers_connected_shell_sectors() {
    let positions = [
        [0., 0., 0.],
        [1., 0., 0.],
        [0., 1., 0.],
        [0., 0., 1.],
        [0., -1., 0.],
    ];
    assert_split_shape(
        &positions,
        &[0, 1, 2, 1, 0, 3, 0, 1, 4, 0, 4, 3, 1, 3, 4],
        7,
        3,
        1,
    );
}

#[test]
fn interleaved_and_reordered_closed_shells_remain_closed() {
    let positions = [
        [0., 0., 0.],
        [1., 0., 0.],
        [0., 1., 0.],
        [0., 0., 1.],
        [0., -1., 0.],
        [0., 0., -1.],
    ];
    let interleaved = [
        0, 2, 1, 0, 1, 5, 0, 1, 3, 0, 4, 1, 0, 3, 2, 1, 2, 3, 0, 5, 4, 1, 4, 5,
    ];
    assert_split_shape(&positions, &interleaved, 8, 0, 0);
    let tet_sane = [
        0, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3, 0, 4, 1, 0, 1, 5, 0, 5, 4, 1, 4, 5,
    ];
    assert_split_shape(&positions, &tet_sane, 8, 0, 0);
}

#[test]
fn coplanar_non_manifold_pairs_are_deterministic() {
    let positions = [
        [0., 0., 0.],
        [1., 0., 0.],
        [0., 1., 0.],
        [0., -1., 0.],
        [0., 0., 1.],
        [0., 0., -1.],
    ];
    let source = mesh(&positions, &[0, 1, 2, 1, 0, 3, 0, 1, 4, 1, 0, 5]);
    let (repaired, report) = repair_mesh(
        &source,
        RepairOptions {
            weld: false,
            weld_tolerance: None,
        },
    )
    .unwrap();
    let repaired = repaired.unwrap();
    let diagnostic = mesh_diagnostics::diagnose(&repaired).unwrap();
    assert_eq!(repaired.vertices().iter().count(), 8);
    assert_eq!(diagnostic.boundary_edges, 8);
    assert_eq!(
        diagnostic.boundary_loops,
        mesh_diagnostics::Metric::Measured(2)
    );
    assert_eq!(report.split_vertices, vec![0, 1]);
    assert_eq!(repaired.triangle(2).unwrap(), [6, 7, 4]);
    assert_eq!(repaired.triangle(3).unwrap(), [7, 6, 5]);
}

#[test]
fn source_vertex_map_tracks_only_its_surviving_corners() {
    let source = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [0., 0., 0.],
            [0., -1., 0.],
            [-1., 0., 0.],
            [0., 0., -1.],
            [2., 2., 2.],
        ],
        &[0, 1, 2, 0, 2, 1, 1, 3, 4, 3, 5, 6, 7, 7, 2],
    );
    let (repaired, report) = repair_mesh(&source, RepairOptions::default()).unwrap();
    assert!(repaired.is_some());
    let map = |source: u32| {
        report
            .vertices
            .iter()
            .find(|entry| entry.source == source)
            .unwrap()
            .disposition
            .clone()
    };
    assert_eq!(map(0), VertexDisposition::Retained { output: 0 });
    assert_eq!(
        map(3),
        VertexDisposition::Split {
            outputs: vec![0, 8]
        }
    );
}

#[test]
fn signed_zero_is_an_exact_zero_candidate() {
    let source = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 1., 0.],
            [-0., 0., 0.],
            [0., -1., 0.],
        ],
        &[0, 1, 2, 1, 3, 4],
    );
    let (_, report) = repair_mesh(
        &source,
        RepairOptions {
            weld: true,
            weld_tolerance: Some(0.),
        },
    )
    .unwrap();
    assert_eq!(report.welds.len(), 1);
    assert!(report.split_vertices.is_empty());
}
