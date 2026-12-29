//! Position-only edits on a single pinned object. Evaluate against an immutable
//! materialization of this step's input, never against partially written rows.
use super::{
    A, Editor, FrozenSelection, Object, ObjectHandle, ObjectProgress, SceneRoot, SelectionDomain,
    registry::Scope,
};
use energon_domain::{
    Axis, Fault, Field, Gaussians, Mat3, Mesh, StorageError,
    coord::{cross3, dot3},
    deform::ffd::{Lattice, Sample},
    weight_field::{Constraints, Error, Point, WeightField},
};
use std::{array::from_fn, collections::HashSet};

pub(super) const HELP: &str = r#"{"ok":true,"topic":"deform.ffd","args":["whole | selection","world | local","[[nx,ny,nz], min_xyz, max_xyz, offsets_xyz]","euclidean | geodesic (mesh)","radius","control rows","fixed rows"],"cage":"closed box, cubic clamped, >=4 per axis, x fastest, lengths in metres or unit strings, outside zero","scope":"vertex or world splat positions only, same rows as weight.field","reversible":true}"#;

pub(super) enum Failure {
    Fault(Fault),
    Field(Error),
}

impl From<Fault> for Failure {
    fn from(value: Fault) -> Self {
        Self::Fault(value)
    }
}
impl From<StorageError> for Failure {
    fn from(value: StorageError) -> Self {
        Self::Fault(value.into())
    }
}
impl From<Error> for Failure {
    fn from(value: Error) -> Self {
        Self::Field(value)
    }
}

struct Edit<'a> {
    cage: &'a Lattice,
    origin: Point,
    weights: WeightField<'a>,
}

impl Edit<'_> {
    fn sample(&self, row: u32, p: Point) -> Result<Sample, Error> {
        let w = self.weights.sample(row)?;
        if w.weight == 0. {
            return Ok(Sample::ZERO);
        }
        self.cage
            .eval_local(p, self.origin)
            .and_then(|s| s.weighted(w))
            .map_err(|_| Error::NonFinite)
    }
}

fn gradient(s: Sample) -> Mat3 {
    let mut f = s.ju;
    for j in 0..3 {
        f.cols[j][j] += 1.;
    }
    f
}

fn guard(s: Sample, row: u32) -> Result<f64, Error> {
    let f = gradient(s);
    if f == Mat3::IDENTITY {
        return Ok(1.);
    }
    let det = f.determinant();
    if !det.is_finite() {
        return Err(Error::NonFinite);
    }
    let (_, sigma, _) = f.svd_3x3().map_err(|_| Error::NonFinite)?;
    let stretch = sigma[0] / sigma[2].max(1e-6);
    if det <= 0.05 || stretch > 10. {
        return Err(Error::Conflict(row));
    }
    Ok(stretch)
}

// A discrete triangle can flip even with positive pointwise determinants
// (e.g. moving just one handle past a fixed edge). Check stored f32 positions.
// For large rotations compare against the transported normal instead.
fn guard_faces(
    before: &Mesh,
    after: &Mesh,
    edit: &Edit<'_>,
    selection: Option<&FrozenSelection>,
) -> Result<(), Failure> {
    let mut mask = None;
    let points = |m: &Mesh, tri: [u32; 3]| -> Result<_, StorageError> {
        let [a, b, c] = tri.map(|row| m.position(row).map(|p| p.map(f64::from)));
        Ok([a?, b?, c?])
    };
    let edges = |[a, b, c]: [Point; 3]| [b, c].map(|p| from_fn(|i| p[i] - a[i]));
    for face in before.faces().iter()? {
        let tri = before.triangle(face)?;
        let old = points(before, tri)?;
        let new = points(after, tri)?;
        if old == new {
            continue;
        }
        let [u, v] = edges(old);
        let [a, b] = edges(new);
        let normal = cross3(a, b);
        let original = cross3(u, v);
        if original == [0.; 3] || dot3(original, normal) > 0. {
            continue;
        }
        for (row, p) in tri.into_iter().zip(old) {
            // Only rows in this step's scope underwent the local map. Include
            // stationary points of a rotation, even if they needed no write.
            let in_scope = selection.is_none_or(|s| {
                mask.get_or_insert_with(|| s.members().iter().collect::<HashSet<_>>())
                    .contains(&row)
            });
            let f = if in_scope {
                gradient(edit.sample(row, p)?)
            } else {
                Mat3::IDENTITY
            };
            let expected = cross3(f.mul_vec3(u), f.mul_vec3(v));
            let alignment = dot3(expected, normal);
            if !alignment.is_finite() || alignment <= 0. {
                return Err(Error::Conflict(row).into());
            }
        }
    }
    Ok(())
}

pub(super) struct Report {
    pub changed: u64,
    pub max_stretch: f64,
}

pub(super) fn apply(
    editor: &mut Editor<'_, '_, Mesh, Gaussians>,
    root: &SceneRoot,
    handle: ObjectHandle,
    args: &[A],
    selection: Option<&FrozenSelection>,
    local: &mut ObjectProgress,
) -> Result<Report, Failure> {
    let [
        A::Scope(scope),
        A::Text(space),
        A::Ffd(cage),
        A::WeightMode(mode),
        A::Metres(radius),
        A::Rows(controls),
        A::Rows(fixed),
    ] = args
    else {
        return Err(Fault::InvalidPlan.into());
    };
    let spec = Constraints {
        mode: *mode,
        radius_m: *radius,
        controls,
        fixed,
    };
    let mesh;
    let gs;
    let (source, weights, shift, domain) = match root.state().objects().get(handle)? {
        Object::Mesh(_) => {
            mesh = editor.mesh()?;
            (
                Object::Mesh(&mesh),
                WeightField::mesh(&mesh, spec)?,
                mesh.source_transform().origin_shift(),
                SelectionDomain::Vertex,
            )
        }
        Object::Gaussians(_) => {
            gs = editor.gaussians()?;
            (
                Object::Gaussians(&gs),
                WeightField::gaussians(&gs, spec)?,
                gs.origin_shift().ok_or(Error::UnitUnknown)?,
                SelectionDomain::Gaussian,
            )
        }
    };
    let edit = Edit {
        cage,
        weights,
        origin: if space == "world" { shift } else { [0.; 3] },
    };
    let rows: Box<dyn Iterator<Item = u32> + '_> = match (scope, selection) {
        (Scope::Object, None) => Box::new(edit.weights.rows().iter()?),
        (Scope::Selection, Some(s))
            if s.binding().object == handle && s.binding().domain == domain =>
        {
            if s.members().is_empty() {
                return Err(Fault::EmptySelection.into());
            }
            Box::new(s.members().iter())
        }
        _ => return Err(Fault::InvalidPlan.into()),
    };
    let mut report = Report {
        changed: 0,
        max_stretch: 1.,
    };
    for row in rows {
        let p = match source {
            Object::Mesh(m) => m.position(row)?,
            Object::Gaussians(g) => g.center(row)?,
        };
        let sample = edit.sample(row, p.map(f64::from))?;
        report.max_stretch = report.max_stretch.max(guard(sample, row)?);
        let mut moved = false;
        for (i, axis) in [Axis::X, Axis::Y, Axis::Z].into_iter().enumerate() {
            let value = (f64::from(p[i]) + sample.u[i]) as f32;
            if !value.is_finite() {
                return Err(Error::NonFinite.into());
            }
            if value != p[i] {
                editor.write(Field::Position(axis), row, value)?;
                moved = true;
            }
        }
        report.changed += u64::from(moved);
    }
    if report.changed != 0 {
        match source {
            Object::Mesh(before) => {
                let after = editor.mesh()?;
                guard_faces(before, &after, &edit, selection)?;
                local.update_mesh(after)?;
            }
            Object::Gaussians(_) => local.splats = Some(editor.gaussians()?),
        }
    }
    Ok(report)
}
