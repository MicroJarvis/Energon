//! Explicit position-only editing. Borrow one materialized draft throughout
//! the solve and row pass, staging scalar writes in the owning transaction.
use super::{A, Editor, Object, ObjectHandle, SceneRoot, error_receipt_scene};
use energon_domain::{
    Axis, Fault, Field, Gaussians, Mesh, StorageError,
    rbf::{self, CompactRbf, Control, Evaluation},
    weight_field::{self, Constraints, Mode, WeightField},
};
use std::array::from_fn;

pub(super) const HELP: &str = r#"{"ok":true,"topic":"deform.rbf","scope":"whole working mesh or world splats, positions only","args":["positions","euclidean | geodesic (mesh)","positive radius in metres or length string","[[row,dx,dy,dz],...] (1..512, lengths)","fixed rows","probe rows (max 256)"],"rows":"active zero-based physical IDs","result":"measurements[].deform_rbf","appearance":"unchanged columns, no appearance guarantee","lookup":"inspect topic=receipt id=eval-key"}"#;

pub(super) enum Error {
    Fault(Fault),
    Fit(rbf::Error),
    Conflict(u32),
    Foldover(u32),
    NonFinite(u32),
    FlippedFace(u32),
}

impl From<Fault> for Error {
    fn from(e: Fault) -> Self {
        Self::Fault(e)
    }
}
impl From<StorageError> for Error {
    fn from(e: StorageError) -> Self {
        Self::Fault(e.into())
    }
}
impl From<weight_field::Error> for Error {
    fn from(e: weight_field::Error) -> Self {
        Self::Fit(rbf::Error::Weight(e))
    }
}

impl Error {
    pub(super) fn receipt(self, scene: &str, step: usize) -> String {
        let (code, row) = match self {
            Self::Fit(rbf::Error::Weight(e)) => {
                return super::weight_field::failure(scene, e, step);
            }
            Self::Fit(e) => return error_receipt_scene(scene, e.code(), step),
            Self::Conflict(row) => ("constraint_conflict", row),
            Self::Foldover(row) => ("foldover", row),
            Self::NonFinite(row) => ("non_finite", row),
            Self::FlippedFace(face) => {
                let mut json = error_receipt_scene(scene, "foldover", step);
                json.pop();
                json.push_str(&format!(r#","face":{face}}}"#));
                return json;
            }
            Self::Fault(_) => return error_receipt_scene(scene, "bad_args", step),
        };
        let mut json = error_receipt_scene(scene, code, step);
        json.pop();
        json.push_str(&format!(r#","row":{row}}}"#));
        json
    }
}

fn at_row(row: u32, result: Result<Evaluation, rbf::Error>) -> Result<Evaluation, Error> {
    result.map_err(|e| match e {
        rbf::Error::NonFiniteDisplacement(_) => Error::NonFinite(row),
        rbf::Error::NonFinite => Error::Foldover(row),
        other => Error::Fit(other),
    })
}

pub(super) fn apply(
    editor: &mut Editor<'_, '_, Mesh, Gaussians>,
    root: &SceneRoot,
    handle: ObjectHandle,
    step: usize,
    args: &[A],
    local: &mut super::ObjectProgress,
) -> Result<(u64, String), Error> {
    let [
        A::Text(_),
        A::WeightMode(mode),
        A::Metres(radius),
        A::RbfControls(targets),
        A::Rows(fixed),
        A::Rows(probes),
    ] = args
    else {
        return Err(Fault::InvalidPlan.into());
    };
    if probes.len() > 256 {
        return Err(Fault::ResourceLimit.into());
    }
    let rows = targets.iter().map(|t| t.0).collect::<Vec<_>>();
    let spec = Constraints {
        mode: *mode,
        radius_m: *radius,
        controls: &rows,
        fixed,
    };
    let objects = root.state().objects();
    let id = objects.short_id(handle)?;
    let rev = root.state().metadata(handle).ok_or(Fault::StaleRev)?.rev;
    let mesh;
    let gs;
    let (weights, before) = match objects.get(handle)? {
        Object::Mesh(_) => {
            mesh = editor.mesh()?;
            (WeightField::mesh(&mesh, spec)?, Some(&mesh))
        }
        Object::Gaussians(_) => {
            gs = editor.gaussians()?;
            (WeightField::gaussians(&gs, spec)?, None)
        }
    };
    let mut controls = Vec::with_capacity(rows.len());
    for &(row, delta) in targets {
        controls.push(Control {
            centre: weights.position(row)?,
            delta,
        });
    }
    let field = CompactRbf::fit(*radius, &controls).map_err(|e| {
        let control_row = |p| controls.iter().position(|c| c.centre == p).map(|i| rows[i]);
        match e {
            rbf::Error::Conflict(p) => control_row(p).map(Error::Conflict),
            rbf::Error::NonFiniteDisplacement(p) => control_row(p).map(Error::NonFinite),
            _ => None,
        }
        .unwrap_or(Error::Fit(e))
    })?;

    // Validate probe IDs up front, but diagnose numerical failures in
    // physical row order regardless of which probes were requested.
    let mut probe_positions = Vec::with_capacity(probes.len());
    for &row in probes {
        probe_positions.push((row, weights.position(row)?));
    }
    let weight_at = |row, x| {
        weights.evaluate(x, Some(row)).map_err(|e| match e {
            weight_field::Error::NonFinite => Error::Foldover(row),
            other => Error::from(other),
        })
    };

    let mut changed = 0;
    let mut active = 0;
    for row in weights.rows().iter()? {
        active += 1;
        let x = weights.position(row)?;
        let raw = at_row(row, field.evaluate(x))?;
        // Both terms vanish outside all supports. Avoid a nearest-control
        // scan there, especially on a million-splat asset.
        if raw == Evaluation::default() {
            continue;
        }
        let v = at_row(row, raw.weighted(weight_at(row, x)?))?;
        if v.orientation() != Some(std::cmp::Ordering::Greater) {
            return Err(Error::Foldover(row));
        }
        let after: [f32; 3] = from_fn(|i| (x[i] + v.displacement[i]) as f32);
        if v.displacement.iter().any(|v| v.abs() > f64::from(f32::MAX))
            || !after.iter().all(|v| v.is_finite())
        {
            return Err(Error::NonFinite(row));
        }
        let mut moved = false;
        for (i, axis) in [Axis::X, Axis::Y, Axis::Z].into_iter().enumerate() {
            if f64::from(after[i]) != x[i] {
                editor.write(Field::Position(axis), row, after[i])?;
                moved = true;
            }
        }
        changed += u64::from(moved);
    }
    let mut samples = Vec::with_capacity(probes.len());
    for (row, x) in probe_positions {
        let sample = weight_at(row, x)?;
        let raw = at_row(row, field.evaluate(x))?;
        let v = at_row(row, raw.weighted(sample))?;
        samples.push(format!(
            r#"{{"row":{row},"position_m":{x:?},"w":{:?},"gradient":{:?},"u_m":{:?},"j_u":{:?},"v_m":{:?},"j_v":{:?}}}"#,
            sample.weight, sample.gradient, raw.displacement, raw.jacobian, v.displacement, v.jacobian
        ));
    }

    if changed > 0 {
        if let Some(before) = before {
            let after = editor.mesh()?;
            if let Some(face) = rbf::first_flipped_face(before, &after)? {
                return Err(Error::FlippedFace(face));
            }
            local.draft = Some(after);
        } else {
            local.splats = Some(editor.gaussians()?);
        }
    }
    let mode = match mode {
        Mode::Euclidean => "euclidean",
        Mode::Geodesic => "geodesic",
    };
    Ok((
        changed,
        format!(
            r#"{{"step":{step},"deform_rbf":{{"src":"{id}@{rev}","scene_rev":{},"policy":"positions","mode":"{mode}","radius_m":{radius:?},"controls":{},"max_residual_m":{:?},"active":{active},"changed":{changed},"samples":[{}]}}}}"#,
            root.state().rev(),
            field.control_count(),
            field.max_residual_m(),
            samples.join(",")
        ),
    ))
}

#[cfg(test)]
mod tests;
