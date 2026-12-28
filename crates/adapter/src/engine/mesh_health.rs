use super::{error_receipt, json_obj, quote};
use crate::registry::MESH_HEALTH;
use energon_domain::{
    Object, SceneStore,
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
    let evidence = match super::mesh_samples::identity(mesh, baseline) {
        Ok(value) => value,
        Err(e) => return error_receipt(e.as_str(), 1),
    };
    let deviation = match evidence {
        super::Evidence::Exact(super::Reading::Metres(value)) => {
            format!(r#"{{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"bounded","bounds":[{value},{value}],"witness":"vertex_bidirectional_plus_triangle_edge_v1"}}"#)
        }
        super::Evidence::Bounded {
            lower: super::Reading::Metres(lower),
            upper: super::Reading::Metres(upper),
        } => format!(r#"{{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"bounded","bounds":[{lower},{upper}],"witness":"vertex_bidirectional_plus_triangle_edge_v1"}}"#),
        super::Evidence::Sampled => r#"{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"sampled","value":null,"witness":"vertex_sampling_v1"}"#.into(),
        super::Evidence::Unchecked => r#"{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"unchecked","value":null,"witness":"none"}"#.into(),
        super::Evidence::Undefined => r#"{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"undefined","value":null,"witness":"none"}"#.into(),
        _ => r#"{"method":"vertex_bidirectional_v1","version":1,"unit":"m","quality":"unchecked","value":null,"witness":"none"}"#.into(),
    };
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
