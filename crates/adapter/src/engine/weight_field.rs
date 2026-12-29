//! Read and validate every active row, but return only requested witnesses.
use super::{A, Editor, Object, ObjectHandle, SceneRoot, error_receipt_scene};
use energon_domain::{
    Fault, Gaussians, Mesh,
    weight_field::{Constraints, Error, Mode, Region, WeightField},
};

pub(super) const HELP: &str = r#"{"ok":true,"topic":"weight.field","scope":"read-only working object","args":["euclidean | geodesic (mesh)","positive radius in metres or length string","control rows","fixed rows","probe rows (max 256)"],"rows":"active zero-based vertex or world splat IDs","result":"measurements[].weight_field","lookup":"inspect topic=receipt id=eval-key"}"#;

pub(super) fn failure(scene: &str, error: Error, step: usize) -> String {
    let mut json = error_receipt_scene(scene, error.code(), step);
    if let Error::Conflict(row) = error {
        json.pop();
        json.push_str(&format!(r#","row":{row}}}"#));
    }
    json
}

pub(super) fn measure(
    editor: &Editor<'_, '_, Mesh, Gaussians>,
    root: &SceneRoot,
    handle: ObjectHandle,
    step: usize,
    args: &[A],
) -> Result<Result<String, Error>, Fault> {
    let [
        A::WeightMode(mode),
        A::Metres(radius),
        A::Rows(controls),
        A::Rows(fixed),
        A::Rows(probes),
    ] = args
    else {
        return Err(Fault::InvalidPlan);
    };
    if probes.len() > 256 {
        return Err(Fault::ResourceLimit);
    }
    let spec = Constraints {
        mode: *mode,
        radius_m: *radius,
        controls,
        fixed,
    };
    let objects = root.state().objects();
    let id = objects.short_id(handle)?;
    let rev = root.state().metadata(handle).ok_or(Fault::StaleRev)?.rev;
    let mesh;
    let gs;
    let field = match objects.get(handle)? {
        Object::Mesh(_) => {
            mesh = editor.mesh()?;
            WeightField::mesh(&mesh, spec)
        }
        Object::Gaussians(_) => {
            gs = editor.gaussians()?;
            WeightField::gaussians(&gs, spec)
        }
    };
    let scene = root.state().rev();
    let mode = match mode {
        Mode::Euclidean => "euclidean",
        Mode::Geodesic => "geodesic",
    };
    Ok(field.and_then(|field| {
        let samples = details(&field, probes)?;
        Ok(format!(
            r#"{{"step":{step},"weight_field":{{"src":"{id}@{rev}","scene_rev":{scene},"mode":"{mode}","radius_m":{radius:?},"validated":true,{samples}}}}}"#
        ))
    }))
}

fn details(field: &WeightField<'_>, probes: &[u32]) -> Result<String, Error> {
    let mut counts = [0usize; 3];
    let mut unreachable = 0usize;
    for row in field.rows().iter()? {
        let sample = field.sample(row)?;
        unreachable += usize::from(sample.distance.is_none());
        counts[match sample.region() {
            Region::Control => 0,
            Region::Transition => 1,
            Region::Fixed => 2,
        }] += 1;
    }
    let [control, transition, fixed] = counts;
    let mut samples = Vec::with_capacity(probes.len());
    for &row in probes {
        let sample = field.sample(row)?;
        let (d, g) = match sample.distance {
            Some(d) => (format!("{:?}", d.metres), format!("{:?}", d.gradient)),
            None => ("null".into(), "null".into()),
        };
        samples.push(format!(
            r#"{{"row":{row},"distance_m":{d},"distance_gradient":{g},"w":{:?},"gradient":{:?}}}"#,
            sample.weight, sample.gradient
        ));
    }
    Ok(format!(
        r#""control":{control},"transition":{transition},"fixed":{fixed},"unreachable":{unreachable},"samples":[{}]"#,
        samples.join(",")
    ))
}
