use super::{A, Axis, Editor, ObjectHandle, error_receipt_scene};
use energon_domain::{
    Fault, Field, Gaussians, Mesh,
    arap::{Error, Solver},
    weight_field::{self, Constraints},
};

pub(super) const HELP: &str = r#"{"ok":true,"topic":"mesh.arap","scope":"working mesh, no selection","args":["euclidean | geodesic","positive radius","control rows","fixed rows","one or N displacement triples","iterations 0..512"],"units":"metres or length strings","rows":"zero-based active vertices","result":"measurements[].arap","reversible":true}"#;

pub(super) fn edit(
    editor: &mut Editor<'_, '_, Mesh, Gaussians>,
    solver: &mut Solver,
    handle: ObjectHandle,
    step: usize,
    args: &[A],
) -> Result<Result<(u64, String), Error>, Fault> {
    let [
        A::WeightMode(mode),
        A::Metres(radius),
        A::Rows(controls),
        A::Rows(fixed),
        A::Displacements(deltas),
        A::Count(limit),
    ] = args
    else {
        return Err(Fault::InvalidPlan);
    };
    let spec = Constraints {
        mode: *mode,
        radius_m: *radius,
        controls,
        fixed,
    };
    let solution =
        match solver.solve_for(Some(handle), &editor.mesh()?, spec, deltas, *limit as u32) {
            Ok(value) => value,
            Err(error) => return Ok(Err(error)),
        };
    for &(row, xyz) in &solution.edits {
        for (axis, x) in [Axis::X, Axis::Y, Axis::Z].into_iter().zip(xyz) {
            editor.write(Field::Position(axis), row, x)?;
        }
    }
    let stats = solver.stats();
    let value = format!(
        r#"{{"step":{step},"arap":{{"free":{},"iterations":{},"residual_m":{:?},"tolerance_m":{:?},"cache_hit":{},"builds":{},"hits":{},"invalidations":{}}}}}"#,
        solution.free,
        solution.iterations,
        solution.residual_m,
        solution.tolerance_m,
        solution.cache_hit,
        stats.builds,
        stats.hits,
        stats.invalidations
    );
    Ok(Ok((solution.edits.len() as u64, value)))
}

pub(super) fn failure(scene: &str, error: Error, step: usize) -> String {
    let mut body = error_receipt_scene(scene, error.code(), step);
    let extra = match error {
        Error::NotConverged {
            iterations,
            residual_m,
            tolerance_m,
        } => format!(
            r#","iterations":{iterations},"residual_m":{residual_m:?},"tolerance_m":{tolerance_m:?}"#
        ),
        Error::Underconstrained(row)
        | Error::Precision(row)
        | Error::Field(weight_field::Error::Conflict(row)) => format!(r#","row":{row}"#),
        Error::Fold(face) | Error::Intersection(face) | Error::InvalidFace(face) => {
            format!(r#","face":{face}"#)
        }
        _ => return body,
    };
    body.insert_str(body.len() - 1, &extra);
    body
}

#[cfg(test)]
mod tests;
