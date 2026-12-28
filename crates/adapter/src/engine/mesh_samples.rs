//! Sampling is a read-only capability. No sampled number enters Reading.
use super::{
    A, Check, Comparison, Dispatcher, Evidence, Reading, SceneRoot, error_receipt, json_obj, quote,
};
use crate::{plan::Code, registry::MESH_WALL};
use energon_domain::{
    ContractError, Mesh, Object,
    mesh_diagnostics::sampling::{self, Coverage, Direction, Witness},
};

fn fault(e: ContractError) -> Code {
    match e {
        ContractError::Storage(e) => Code::Storage(e),
        ContractError::UnknownUnits { .. } => Code::UnitUnknown,
        _ => Code::Indeterminate,
    }
}

// The second field identifies the certificate, or why one is unavailable.
pub(super) fn deviation(mesh: &Mesh, baseline: Option<&Mesh>) -> Check<(Evidence, &'static str)> {
    use sampling::deviation::{self, Deviation};
    Ok(match deviation::bounds(baseline, mesh).map_err(fault)? {
        Deviation::MissingBaseline => (Evidence::Unchecked, "missing_baseline"),
        Deviation::Bounded {
            lower_m,
            upper_m,
            corresponding_faces,
        } => (
            Evidence::Bounded {
                lower: Reading::Metres(lower_m),
                upper: Reading::Metres(upper_m),
            },
            if corresponding_faces {
                "axis_extrema_barycentric_l1_v1"
            } else {
                "axis_extrema_cross_box_l1_v1"
            },
        ),
        Deviation::Undefined => (Evidence::Undefined, "empty_or_degenerate"),
        Deviation::Overflow => (Evidence::Unchecked, "bound_overflow"),
    })
}

pub(super) fn guard(
    mesh: &Mesh,
    baseline: Option<&Mesh>,
    name: &str,
    cmp: Comparison,
    limit: &A,
) -> Check<bool> {
    let A::Metres(m) = *limit else {
        return Err(Code::BadArgs);
    };
    let evidence = match name {
        "wall_min_m" => {
            if sampling::wall(mesh).map_err(fault)?.minimum.is_none() {
                Evidence::Undefined
            } else {
                Evidence::Sampled
            }
        }
        "hausdorff_max" => {
            let a = baseline.ok_or(Code::Unsupported)?;
            if sampling::distance(a, mesh)
                .map_err(fault)?
                .symmetric
                .statistics
                .is_none()
            {
                Evidence::Undefined
            } else {
                Evidence::Sampled
            }
        }
        "deviation_max" => deviation(mesh, baseline)?.0,
        _ => return Err(Code::Unsupported),
    };
    evidence.satisfies(cmp, Reading::Metres(m))
}

fn witness(w: Witness) -> String {
    json_obj(&[
        ("source_face", &w.source_face.to_string()),
        ("target_face", &w.target_face.to_string()),
        ("source_m", &format!("{:?}", w.source_m)),
        ("target_m", &format!("{:?}", w.target_m)),
        ("distance_m", &w.distance_m.to_string()),
    ])
}

fn coverage(c: &Coverage) -> String {
    let stats = c.statistics.as_ref().map_or_else(
        || "null".to_owned(),
        |s| {
            let direction = match s.direction {
                Direction::AToB => "a_to_b",
                Direction::BToA => "b_to_a",
            };
            json_obj(&[
                ("max_m", &s.maximum.distance_m.to_string()),
                ("rms_m", &s.rms_m.to_string()),
                ("p95_m", &s.p95_m.to_string()),
                ("direction", &quote(direction)),
                ("witness", &witness(s.maximum)),
            ])
        },
    );
    json_obj(&[
        ("live", &c.live.to_string()),
        ("degenerate", &c.degenerate.to_string()),
        ("samples", &c.samples.to_string()),
        (
            "uncovered",
            &(c.live - c.samples - c.degenerate).to_string(),
        ),
        ("statistics", &stats),
    ])
}

fn resolve<'a>(root: &'a SceneRoot, id: &str) -> Check<(&'a Mesh, String)> {
    let state = root.state();
    let handle = state.objects().resolve(id).map_err(|_| Code::StaleRev)?;
    let Object::Mesh(mesh) = state.objects().get(handle).map_err(|_| Code::StaleRev)? else {
        return Err(Code::BadArgs);
    };
    let rev = state.metadata(handle).ok_or(Code::StaleRev)?.rev;
    Ok((mesh, format!("{id}@{rev}")))
}

pub(super) fn inspect(
    dispatcher: &Dispatcher,
    topic: &str,
    id: Option<&str>,
    reference: Option<&str>,
) -> String {
    let Some(id) = id else {
        return json_obj(&[
            ("ok", "true"),
            ("topic", &quote(topic)),
            ("id", r#""target mesh ID""#),
            (
                "method",
                if topic == MESH_WALL {
                    r#""one inward centroid ray per closed oriented face, sampled only, wall_min_m requires a certified lower bound""#
                } else {
                    r#""q.reference mesh ID or load baseline, pooled centroid-to-surface samples, hausdorff_max requires a certified upper bound""#
                },
            ),
        ]);
    };
    report(dispatcher, topic, id, reference).unwrap_or_else(|code| error_receipt(code.as_str(), 1))
}

fn report(
    dispatcher: &Dispatcher,
    topic: &str,
    id: &str,
    reference: Option<&str>,
) -> Check<String> {
    let root = dispatcher.store.as_ref().ok_or(Code::StaleRev)?.snapshot();
    let (mesh, src) = resolve(&root, id)?;
    let (method, valid, details) = if topic == MESH_WALL {
        let w = sampling::wall(mesh).map_err(fault)?;
        let minimum = w.minimum.map_or_else(|| "null".into(), witness);
        let direction = w
            .direction
            .map_or_else(|| "null".into(), |d| format!("{d:?}"));
        (
            "centroid_inward_first_exit_v1",
            w.hits,
            json_obj(&[
                (
                    "strategy",
                    r#""one negative unit normal ray per closed consistently wound face, first positive exit""#,
                ),
                ("live", &w.live.to_string()),
                ("degenerate", &w.degenerate.to_string()),
                ("open", &w.open.to_string()),
                ("unoriented", &w.unoriented.to_string()),
                ("rays", &(w.hits + w.misses + w.ambiguous).to_string()),
                ("hits", &w.hits.to_string()),
                ("misses", &w.misses.to_string()),
                ("ambiguous", &w.ambiguous.to_string()),
                ("direction", &direction),
                ("minimum", &minimum),
            ]),
        )
    } else {
        let (a, source) = match reference {
            Some(name) => resolve(&root, name)?,
            None => (
                dispatcher.mesh_baselines.get(id).ok_or(Code::StaleRev)?,
                format!("{id}@1"),
            ),
        };
        let d = sampling::distance(a, mesh).map_err(fault)?;
        (
            "centroid_to_surface_v1",
            d.symmetric.samples,
            json_obj(&[
                ("reference", &quote(&source)),
                ("target", &quote(&src)),
                (
                    "strategy",
                    r#""one centroid per valid face to nearest valid triangle, pooled equal weights, nearest-rank p95""#,
                ),
                ("a_to_b", &coverage(&d.a_to_b)),
                ("b_to_a", &coverage(&d.b_to_a)),
                ("symmetric", &coverage(&d.symmetric)),
            ]),
        )
    };
    Ok(json_obj(&[
        ("ok", "true"),
        ("topic", &quote(topic)),
        ("src", &quote(&src)),
        ("scene_rev", &root.state().rev().to_string()),
        ("method", &quote(method)),
        ("version", "1"),
        ("unit", r#""m""#),
        ("frame", r#""world RH +Y""#),
        ("coverage", r#""live faces, zero-based physical rows""#),
        (
            "quality",
            if valid == 0 {
                r#""undefined""#
            } else {
                r#""sampled""#
            },
        ),
        ("error", r#""f64 estimate, no global error guarantee""#),
        ("bounds", "null"),
        ("value", &details),
    ]))
}

#[cfg(test)]
mod tests;
