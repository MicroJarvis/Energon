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
impl From<rbf::Error> for Error {
    fn from(e: rbf::Error) -> Self {
        Self::Fit(e)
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

fn determinant(sample: Evaluation) -> f64 {
    let [[a, b, c], [d, e, f], [g, h, i]] = sample.jacobian;
    (1. + a) * ((1. + e) * (1. + i) - f * h) - b * (d * (1. + i) - f * g)
        + c * (d * h - (1. + e) * g)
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
        if let rbf::Error::Conflict(p) = e
            && let Some(i) = controls.iter().position(|c| c.centre == p)
        {
            return Error::Conflict(rows[i]);
        }
        Error::Fit(e)
    })?;

    let mut samples = Vec::with_capacity(probes.len());
    for &row in probes {
        let x = weights.position(row)?;
        let sample = weights.evaluate(x, Some(row))?;
        let raw = field.evaluate(x)?;
        let v = raw.weighted(sample)?;
        samples.push(format!(
            r#"{{"row":{row},"position_m":{x:?},"w":{:?},"gradient":{:?},"u_m":{:?},"j_u":{:?},"v_m":{:?},"j_v":{:?}}}"#,
            sample.weight, sample.gradient, raw.displacement, raw.jacobian, v.displacement, v.jacobian
        ));
    }

    let mut changed = 0;
    let mut active = 0;
    for row in weights.rows().iter()? {
        active += 1;
        let x = weights.position(row)?;
        let raw = field.evaluate(x)?;
        // Both terms vanish outside all supports. Avoid a nearest-control
        // scan there, especially on a million-splat asset.
        if raw == Evaluation::default() {
            continue;
        }
        let v = raw.weighted(weights.evaluate(x, Some(row))?)?;
        let det = determinant(v);
        if !det.is_finite() {
            return Err(rbf::Error::NonFinite.into());
        }
        if det <= 0. {
            return Err(Error::Foldover(row));
        }
        let after: [f32; 3] = from_fn(|i| (x[i] + v.displacement[i]) as f32);
        if !after.iter().all(|v| v.is_finite()) {
            return Err(rbf::Error::NonFinite.into());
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
