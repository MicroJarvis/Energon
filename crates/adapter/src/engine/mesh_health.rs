use super::{Evidence, Reading, error_receipt, json_obj, quote};
use crate::registry::MESH_HEALTH;
use energon_domain::{
    Mesh, Object, SceneStore, StorageError,
    mesh_diagnostics::{Metric, Reason, diagnose},
};

fn metric<T: std::fmt::Display>(metric: Metric<T>) -> String {
    match metric {
        Metric::Measured(value) => format!(r#"{{"quality":"measured","value":{value}}}"#),
        Metric::Unchecked => r#"{"quality":"unchecked"}"#.into(),
        Metric::Undefined(reason) | Metric::Indeterminate(reason) => {
            let quality = if matches!(metric, Metric::Indeterminate(_)) {
                "indeterminate"
            } else {
                "undefined"
            };
            let reason = match reason {
                Reason::Empty => "empty",
                Reason::Open => "open",
                Reason::NonManifold => "non_manifold",
                Reason::InconsistentWinding => "inconsistent_winding",
                Reason::Degenerate => "degenerate",
                Reason::Duplicate => "duplicate",
                Reason::BranchedBoundary => "branched_boundary",
            };
            format!(r#"{{"quality":"{quality}","reason":"{reason}"}}"#)
        }
    }
}

#[derive(Clone, Copy)]
struct Bounds {
    lo: [f64; 3],
    hi: [f64; 3],
}

impl Bounds {
    fn empty() -> Self {
        Self {
            lo: [f64::INFINITY; 3],
            hi: [f64::NEG_INFINITY; 3],
        }
    }

    fn include(&mut self, p: [f64; 3]) {
        for (i, x) in p.into_iter().enumerate() {
            self.lo[i] = self.lo[i].min(x);
            self.hi[i] = self.hi[i].max(x);
        }
    }
}

// Outward rounding keeps the L1 distance an upper bound even when the
// two binary32 coordinates have very different exponents.
fn distance_upper(a: [f64; 3], b: [f64; 3]) -> f64 {
    let mut d = 0.;
    for i in 0..3 {
        if a[i] != b[i] {
            d = (d + (a[i] - b[i]).abs().next_up()).next_up();
        }
    }
    d
}

/// Compare live triangles, never the vertex cloud. Isolated points do not
/// belong to the surface. A common origin shift cancels before subtraction.
pub(super) fn mesh_deviation_evidence(
    current: &Mesh,
    baseline: Option<&Mesh>,
) -> Result<Evidence, StorageError> {
    let Some(source) = baseline else {
        return Ok(Evidence::Unchecked);
    };
    if current.source_transform().origin_shift() != source.source_transform().origin_shift() {
        return Ok(Evidence::Unchecked);
    }
    let mut rows = [source.faces().iter()?, current.faces().iter()?];
    let mut bounds = [Bounds::empty(); 2];
    let mut same_topology = true;
    let mut upper = 0f64;
    loop {
        let pair = [rows[0].next(), rows[1].next()];
        if pair == [None, None] {
            break;
        }
        same_topology &= pair[0] == pair[1];
        let mut ids = [[0; 3]; 2];
        let mut points = [[[0.; 3]; 3]; 2];
        for (i, mesh) in [source, current].into_iter().enumerate() {
            let Some(row) = pair[i] else { continue };
            ids[i] = mesh.triangle(row)?;
            for (slot, v) in ids[i].into_iter().enumerate() {
                let p = mesh.position(v)?.map(f64::from);
                if !p.into_iter().all(f64::is_finite) {
                    return Ok(Evidence::Undefined);
                }
                bounds[i].include(p);
                points[i][slot] = p;
            }
        }
        same_topology &= ids[0] == ids[1];
        if same_topology {
            // Equal barycentric weights give a witness on the other surface
            // in both directions, bounded by the largest corner displacement.
            for (before, after) in points[0].into_iter().zip(points[1]) {
                upper = upper.max(distance_upper(before, after));
            }
        }
    }
    let [a, b] = bounds;
    if !a.lo[0].is_finite() || !b.lo[0].is_finite() {
        return Ok(Evidence::Undefined);
    }
    if same_topology && upper == 0. {
        return Ok(Evidence::Exact(Reading::Metres(0.)));
    }
    if !same_topology {
        // No correspondence after an append, deletion or corner rewrite.
        // Both surfaces lie inside the joint box. Its diameter bounds every
        // point pair, but a narrow tolerance will usually be indeterminate.
        let lo = std::array::from_fn(|i| a.lo[i].min(b.lo[i]));
        let hi = std::array::from_fn(|i| a.hi[i].max(b.hi[i]));
        upper = distance_upper(lo, hi);
        if upper == 0. {
            return Ok(Evidence::Undefined);
        }
    }
    // Extrema of each unit coordinate projection are 1-Lipschitz in
    // Hausdorff distance, unlike nearest-neighbour distances between vertices.
    let mut lower = 0f64;
    for i in 0..3 {
        lower = lower
            .max((a.lo[i] - b.lo[i]).abs().next_down())
            .max((a.hi[i] - b.hi[i]).abs().next_down());
    }
    Ok(Evidence::Bounded {
        lower: Reading::Metres(lower),
        upper: Reading::Metres(upper),
    })
}

pub(super) fn deviation_json(evidence: Evidence) -> String {
    match evidence {
        Evidence::Exact(Reading::Metres(value)) => {
            format!(r#"{{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"bounded","bounds":[{value},{value}],"witness":"active_triangles_equal"}}"#)
        }
        Evidence::Bounded {
            lower: Reading::Metres(lower),
            upper: Reading::Metres(upper),
        } => format!(r#"{{"method":"surface_bounds_v1","version":1,"unit":"m","quality":"bounded","bounds":[{lower},{upper}],"witness":"triangle_correspondence_or_joint_box"}}"#),
        Evidence::Sampled => r#"{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"sampled","value":null,"witness":"vertex_sampling_v1"}"#.into(),
        Evidence::Unchecked => r#"{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"unchecked","value":null,"witness":"none"}"#.into(),
        Evidence::Undefined => r#"{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"undefined","value":null,"witness":"none"}"#.into(),
        _ => r#"{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"unchecked","value":null,"witness":"none"}"#.into(),
    }
}

pub(super) fn inspect(
    store: Option<&SceneStore>,
    id: Option<&str>,
    baseline: Option<&energon_domain::Mesh>,
) -> String {
    let Some(id) = id else {
        return json_obj(&[
            ("ok", "true"),
            ("topic", &quote(MESH_HEALTH)),
            ("id", r#""mesh object ID, e.g. m1""#),
            (
                "rows",
                r#""zero-based physical IDs, duplicate pairs [first, repeat]""#,
            ),
            (
                "self_intersections",
                r#""unique closed triangle contacts beyond shared topology, self_intersection_pairs = [lower, higher], indeterminate on empty or degenerate input""#,
            ),
            ("units", r#""canonical m, m2, m3""#),
            (
                "volume",
                r#""signed integral only for closed oriented meshes, solid volume requires self-intersection checks""#,
            ),
        ]);
    };
    let Some(root) = store.map(SceneStore::snapshot) else {
        return error_receipt("stale_rev", 1);
    };
    let state = root.state();
    let Ok(handle) = state.objects().resolve(id) else {
        return error_receipt("stale_rev", 1);
    };
    let Ok(Object::Mesh(mesh)) = state.objects().get(handle) else {
        return error_receipt("bad_args", 1);
    };
    let Some(metadata) = state.metadata(handle) else {
        return error_receipt("stale_rev", 1);
    };
    let rev = metadata.rev;
    let report = match diagnose(mesh) {
        Ok(value) => value,
        Err(energon_domain::ContractError::Storage(e)) => return error_receipt(e.code(), 1),
        Err(energon_domain::ContractError::NonFiniteValue { .. }) => {
            return error_receipt("indeterminate", 1);
        }
        Err(_) => return error_receipt("bad_args", 1),
    };
    let evidence = match mesh_deviation_evidence(mesh, baseline) {
        Ok(value) => value,
        Err(e) => return error_receipt(e.code(), 1),
    };
    let deviation = deviation_json(evidence);
    json_obj(&[
        ("ok", "true"),
        ("topic", &quote(MESH_HEALTH)),
        ("src", &quote(&format!("{id}@{rev}"))),
        ("scene_rev", &state.rev().to_string()),
        ("faces", &report.faces.to_string()),
        ("boundary_edges", &report.boundary_edges.to_string()),
        ("boundary_loops", &metric(report.boundary_loops)),
        ("non_manifold_edges", &report.non_manifold_edges.to_string()),
        (
            "non_manifold_vertices",
            &report.non_manifold_vertices.len().to_string(),
        ),
        (
            "non_manifold_vertex_ids",
            &format!("{:?}", report.non_manifold_vertices),
        ),
        (
            "inconsistent_winding_edges",
            &report.inconsistent_winding_edges.to_string(),
        ),
        (
            "degenerate_faces",
            &report.degenerate_faces.len().to_string(),
        ),
        (
            "degenerate_face_ids",
            &format!("{:?}", report.degenerate_faces),
        ),
        ("duplicate_faces", &report.duplicate_faces.len().to_string()),
        (
            "duplicate_face_pairs",
            &format!("{:?}", report.duplicate_faces),
        ),
        ("area_m2", &report.area_m2.to_string()),
        ("deviation_max", &deviation),
        ("signed_volume_m3", &metric(report.signed_volume_m3)),
        ("volume_m3", &metric(report.volume_m3)),
        ("self_intersections", &metric(report.self_intersections)),
        (
            "self_intersection_pairs",
            &format!("{:?}", report.self_intersection_pairs),
        ),
        ("wall_min_m", &metric(report.wall_min_m)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use energon_domain::{Metadata, Scene, SourceTransform, read_mesh_obj_bytes};

    #[test]
    fn equal_vertex_columns_do_not_certify_deleted_or_rewired_faces() {
        let read = |faces: &str| {
            let obj = format!("v 0 0 0\nv 3 0 0\nv 0 3 0\nv 0 0 -3\n{faces}");
            read_mesh_obj_bytes(obj.as_bytes(), &SourceTransform::identity()).unwrap()
        };
        let source = read("f 1 2 3\nf 2 4 3\n");
        let rewired = read("f 1 2 4\nf 2 4 3\n");
        let mut deleted = source.clone();
        deleted.delete_face(0).unwrap();
        for current in [&deleted, &rewired] {
            assert!(
                matches!(mesh_deviation_evidence(current, Some(&source)).unwrap(),
                Evidence::Bounded{upper:Reading::Metres(hi), ..} if hi>=3.)
            );
        }
        deleted.delete_face(1).unwrap();
        assert_eq!(
            mesh_deviation_evidence(&deleted, Some(&source)),
            Ok(Evidence::Undefined)
        );
        assert_eq!(
            mesh_deviation_evidence(&source, Some(&source)),
            Ok(Evidence::Exact(Reading::Metres(0.)))
        );
    }

    #[test]
    fn non_finite_positions_block_even_single_face_inspection() -> Result<(), String> {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut mesh = read_mesh_obj_bytes(
                b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
                &SourceTransform::identity(),
            )
            .map_err(|e| format!("{e:?}"))?;
            mesh.set_position(0, [value, 0., 0.])
                .map_err(|e| format!("{e:?}"))?;
            let mut scene = Scene::default();
            scene
                .insert(Object::Mesh(mesh))
                .map_err(|e| format!("{e:?}"))?;
            let store = SceneStore::new(scene, 0, usize::MAX, |id| Metadata {
                name: id.to_owned(),
                rev: 1,
            })
            .map_err(|e| format!("{e:?}"))?;
            assert_eq!(
                inspect(Some(&store), Some("m1"), None),
                error_receipt("indeterminate", 1)
            );
        }
        Ok(())
    }
}
