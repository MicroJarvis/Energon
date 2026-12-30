//! Resolve the registration at an immutable scene root, compute both
//! replacements privately and publish under the two original object fences.
use super::*;
use crate::{
    Options, Outcome, SceneStore, Step,
    deform::{Differential, Field, LocalField, Orientation, ffd::FaceChange},
    weight_field::{Constraints, WeightField},
};

#[derive(Clone, Copy)]
pub enum Driver<'a> {
    /// x' = R x + t in the proxy's local metre frame. Only this path
    /// carries an independent proper rotation witness for turns >= 90°.
    Rigid { rotation: Mat3, translation: Point },
    /// N2 or N3, with the N1 mask and full product derivative.
    Weighted {
        field: Field<'a>,
        constraints: Constraints<'a>,
    },
    Arap {
        constraints: Constraints<'a>,
        displacements: &'a [Point],
        iterations: u32,
    },
    /// Explicit position writes to this version of the proxy. Conservative
    /// old-normal check, as for local ARAP. Unlisted vertices remain fixed.
    Positions(&'a [(u32, [f32; 3])]),
}

fn moves(rotation: Mat3, translation: Point, p: Exact) -> bool {
    (0..3).any(|i| {
        let delta = (0..3).fold(N::new(translation[i]).sub(&p[i]), |s, j| {
            s.add(&N::new(rotation.at(i, j)).mul(&p[j]))
        });
        !delta.sign().is_eq()
    })
}

struct Driven<'a> {
    target: Mesh,
    witness: Option<Mat3>,
    weights: Option<WeightField<'a>>,
}

impl Driver<'_> {
    fn apply<'a>(
        self,
        mesh: &'a Mesh,
        masks: &mut gate::Masks,
        count: &mut usize,
    ) -> Result<Driven<'a>> {
        let mut mask = None;
        let mut target = mesh.clone();
        let mut witness = None;
        let mut set = |row, x: [f32; 3]| -> Result<()> {
            if !finite(x.map(f64::from)) {
                return Err(Error::NonFiniteVertex(row));
            }
            mesh.vertices().require_active(row)?;
            if mesh.position(row)? != x {
                target.set_position(row, x)?;
            }
            Ok(())
        };
        match self {
            Self::Rigid {
                rotation,
                translation,
            } => {
                if !valid(rotation) || !finite(translation) {
                    return Err(Error::InvalidRigid);
                }
                witness = Some(rotation);
                for row in mesh.vertices().iter()? {
                    let p = mesh.position(row)?.map(f64::from);
                    if masks.vertices[row as usize] && moves(rotation, translation, p.map(N::new)) {
                        return Err(Error::FixedVertex(row));
                    }
                    let x = crate::mesh::frame::affine_difference(
                        rotation,
                        p,
                        [0.; 3],
                        translation,
                        [0.; 3],
                    );
                    set(row, x.map(|x| x as f32))?;
                    *count += 1;
                }
            }
            Self::Weighted { field, constraints } => {
                let weights =
                    WeightField::mesh(mesh, constraints).map_err(|e| Error::Field(e.into()))?;
                let local = LocalField {
                    field,
                    weights: &weights,
                };
                for row in mesh.vertices().iter()? {
                    let d = local.deformation(row).map_err(Error::Field)?;
                    let sign = Orientation::from_sign(d.determinant_sign());
                    if sign != Orientation::Positive {
                        return Err(Error::VertexOrientation(row, sign));
                    }
                    if !d.above_minimum_determinant() || d.gradient().is_err() {
                        return Err(Error::InvalidGradient(row));
                    }
                    let p = mesh.position(row)?.map(f64::from);
                    masks.vertices[row as usize] |= weights
                        .sample(row)
                        .map_err(|e| Error::Field(e.into()))?
                        .is_fixed();
                    if masks.vertices[row as usize] && d.u != [0.; 3] {
                        return Err(Error::FixedVertex(row));
                    }
                    set(row, from_fn(|i| (p[i] + d.u[i]) as f32))?;
                    *count += 1;
                }
                mask = Some(weights);
            }
            Self::Arap {
                constraints,
                displacements,
                iterations,
            } => {
                let solution =
                    arap::Solver::proxy_draft(mesh, constraints, displacements, iterations)
                        .map_err(Error::Arap)?;
                let weights =
                    WeightField::mesh(mesh, constraints).map_err(|e| Error::Field(e.into()))?;
                for row in mesh.vertices().iter()? {
                    masks.vertices[row as usize] |= weights
                        .sample(row)
                        .map_err(|e| Error::Field(e.into()))?
                        .is_fixed();
                    *count += 1;
                }
                for (row, p) in solution.edits {
                    set(row, p)?;
                }
                mask = Some(weights);
            }
            Self::Positions(edits) => {
                let mut seen = std::collections::HashSet::new();
                for &(row, p) in edits {
                    if !seen.insert(row) {
                        return Err(Error::StaleRow(row));
                    }
                    set(row, p)?;
                }
                for row in mesh.vertices().iter()? {
                    masks.vertices[row as usize] |= !seen.contains(&row);
                    *count += 1;
                }
            }
        }
        Ok(Driven {
            target,
            witness,
            weights: mask,
        })
    }
}

fn cube(x: &N) -> N {
    x.mul(x).mul(x)
}

// Preserve Mat3's strict det(F)/max_abs(F)^3 > 10^-15 inverse guard.
// With h=(q'/q)^(1/4), Fij=(T + N/h)/q and det F=h³. Change the
// signs of T,N together so T>=0. Since |N|<=sqrt(q q'), only the upper
// bound T h < 10^5 sqrt(q q') - N can fail. Both sides are nonnegative.
// Square, move the rational terms to the left, then square only when
// the coefficient of h² on the right is positive.
fn inverse_entry_ok(t: &N, normal: &N, q: &N, target_q: &N) -> bool {
    let n = if t.sign().is_lt() {
        N::new(0.).sub(normal)
    } else {
        normal.clone()
    };
    let right = t.mul(t).add(&q.mul(&n).mul(&N::new(200_000.)));
    if !right.sign().is_gt() {
        return true;
    }
    let left = q.mul(target_q).mul(&N::new(1e10)).add(&n.mul(&n));
    left.mul(&left)
        .mul(q)
        .sub(&right.mul(&right).mul(target_q))
        .sign()
        .is_gt()
}

impl Basis {
    fn gradient(&self, target: &Self) -> Option<Mat3> {
        // det F = (q'/q)^(3/4). The fourth power gives a strict integer
        // comparison even when q^3 needs exponents beyond binary64.
        if !cube(&target.q)
            .mul(&N::new(160_000.))
            .sub(&cube(&self.q))
            .sign()
            .is_gt()
        {
            return None;
        }
        let [u, v] = &self.edges;
        let [a, b] = &target.edges;
        if u.iter()
            .chain(v)
            .zip(a.iter().chain(b))
            .all(|(x, y)| x.clone().sub(y).sign().is_eq())
        {
            return Some(Mat3::IDENTITY);
        }

        // Tangential singular values s,t bracket the normal stretch sqrt(st).
        // trace = q (s² + t²), q' = q s² t². Check the P3 limit s/t < 10^12
        // (s >= t) on the actual triangles before rounding their gradient.
        let trace = dot(a, a)
            .mul(&dot(v, v))
            .add(&dot(b, b).mul(&dot(u, u)))
            .sub(&dot(a, b).mul(&dot(u, v)).mul(&N::new(2.)));
        let trace_squared = trace.mul(&trace);
        let area_product = self.q.mul(&target.q);
        let limit = N::new(1e12);
        let k = limit.mul(&limit);
        let plus = k.clone().add(&N::new(1.));
        if !trace_squared
            .mul(&k)
            .sub(&plus.mul(&plus).mul(&area_product))
            .sign()
            .is_lt()
        {
            return None;
        }

        // E' E^-1 via the two dual tangent rows. The summed numerators
        // and oriented normal products are invariant under cycling corners.
        // For f32 vertices both squared areas and their square roots fit f64.
        let du = cross(v, &self.normal);
        let dv = cross(&self.normal, u);
        let old_area = self.q.ratio(&N::new(1.)).sqrt();
        let new_area = target.q.ratio(&N::new(1.)).sqrt();
        let normal_den = N::new(old_area * (old_area * new_area).sqrt());
        let same_area = self.q.clone().sub(&target.q).sign().is_eq();
        // ||F||_max <= s. A trace bound certifies ordinary faces at once.
        let per_entry = !trace_squared
            .sub(&area_product.mul(&N::new(1e20)))
            .sign()
            .is_lt();
        let mut rows = [[0.; 3]; 3];
        for (i, row) in rows.iter_mut().enumerate() {
            for (j, value) in row.iter_mut().enumerate() {
                let tangent = a[i].mul(&du[j]).add(&b[i].mul(&dv[j]));
                let normal = target.normal[i].mul(&self.normal[j]);
                if per_entry && !inverse_entry_ok(&tangent, &normal, &self.q, &target.q) {
                    return None;
                }
                *value = if same_area {
                    tangent.add(&normal).ratio(&self.q)
                } else {
                    tangent.ratio(&self.q) + normal.ratio(&normal_den)
                };
            }
        }
        let f = Mat3::from_rows(rows);
        if !f.is_finite() {
            return None;
        }
        // The rounded matrix must still have full rank and positive orientation.
        // Do not reapply the geometric volume threshold to rounded entries.
        (orientation(f) == Orientation::Positive).then_some(f)
    }
}

fn orientation(f: Mat3) -> Orientation {
    let [x, y, z] = f.cols.map(|col| col.map(N::new));
    Orientation::from_sign(dot(&x, &cross(&y, &z)).sign())
}

struct Transport {
    before: Triangle,
    after: Triangle,
    f: Mat3,
}
impl Transport {
    fn new(face: u32, before: Triangle, after: Triangle, witness: Option<Mat3>) -> Result<Self> {
        let old = Basis::new(face, before)?;
        let new = Basis::new(face, after)?;
        let change = FaceChange::reversed(before, after)
            .map_err(|_| Error::DegenerateFace(face))?
            .ok_or(Error::DegenerateFace(face))?;
        if !change
            .rotated_alignment(witness.unwrap_or(Mat3::IDENTITY))
            .is_gt()
        {
            return Err(Error::Fold(face));
        }

        let f = old.gradient(&new).ok_or(Error::InvalidGradient(face))?;
        // Stored f32 vertices can change individual edge lengths even under
        // translation. Check their agreement, then retain the analytic jet
        // so a rigid translation cannot rotate the SH or change the shape.
        if let Some(r) = witness
            && (f.max_abs_diff(&r) > 1e-4 || orientation(r) != Orientation::Positive)
        {
            return Err(Error::InvalidGradient(face));
        }
        Ok(Self {
            before,
            after,
            f: witness.unwrap_or(f),
        })
    }

    fn center(&self, w: Point, p: Point, origins: Origins) -> Exact {
        // Re-evaluate the certified residual from the original edit column
        // before rounding to t,b,n. This is B' + F (p - B), including the
        // tangential offset at a clamped edge or vertex. For interior points
        // F n = sqrt(area'/area) n'. Subtract origins only in wide arithmetic.
        let a = anchor(self.before, w);
        let b = anchor(self.after, w);
        let x = origins.registered(p);
        let delta: Exact = from_fn(|i| x[i].clone().sub(&a[i]));
        origins.local(from_fn(|i| {
            (0..3).fold(b[i].clone(), |s, j| {
                s.add(&delta[j].mul(&N::new(self.f.at(i, j))))
            })
        }))
    }

    fn differential(&self, v: Point) -> Differential {
        Differential {
            v,
            f: self.f,
            determinant: Some(self.f.determinant()),
            orientation: Orientation::Positive,
        }
    }
}

// The binary64 seed can land exactly on a binary32 midpoint. Decide that
// tie using the original dyadic, including at zero and the overflow boundary.
fn store_coordinate(x: &N) -> f64 {
    let seed = x.ratio(&N::new(1.));
    let candidate = (seed as f32).clamp(-f32::MAX, f32::MAX);
    let y = f64::from(candidate);
    let residual = x.clone().sub(&N::new(y));
    let side = residual.sign();
    if side.is_eq() {
        return y;
    }
    let next = if side.is_gt() {
        candidate.next_up()
    } else {
        candidate.next_down()
    };
    let gap = if next.is_finite() {
        f64::from(next) - y
    } else {
        (y.abs() - f64::from(f32::MAX.next_down())).copysign(y)
    };
    let midpoint = residual.clone().add(&residual).sub(&N::new(gap)).sign();
    if midpoint == side || (midpoint.is_eq() && candidate.to_bits() & 1 != 0) {
        f64::from(next)
    } else {
        y
    }
}

#[derive(Debug)]
pub struct Follow {
    pub outcome: Outcome,
    pub report: Report,
    pub active: usize,
    /// Maximum distance between the transported centre and its stored f32 value.
    pub max_error_m: f64,
}

/// Follow one immutable binding. No binding survives a changed object
/// revision. Call bind again on the new root for a subsequent edit.
pub fn follow(
    store: &SceneStore,
    binding: Option<&ProxyBinding>,
    version: u64,
    driver: Driver<'_>,
    options: Options,
) -> Result<Follow> {
    follow_checked(store, binding, version, driver, Fixed::default(), options).map_err(|e| e.cause)
}

/// Additional fixed masks must belong to the same session, object and
/// revision. All drivers, including explicit writes, use this same gate.
pub fn follow_checked(
    store: &SceneStore,
    binding: Option<&ProxyBinding>,
    version: u64,
    driver: Driver<'_>,
    fixed: Fixed<'_>,
    options: Options,
) -> std::result::Result<Follow, Box<Rejection>> {
    let mut report = Report::new(binding, version);
    match stage(store, binding, driver, fixed, options, &mut report) {
        Ok((outcome, max_error_m)) => Ok(Follow {
            outcome,
            max_error_m,
            active: binding.map_or(0, |b| b.rows.len()),
            report,
        }),
        Err(cause) => Err(Box::new(Rejection { cause, report })),
    }
}

fn stage(
    store: &SceneStore,
    binding: Option<&ProxyBinding>,
    driver: Driver<'_>,
    fixed: Fixed<'_>,
    options: Options,
    report: &mut Report,
) -> Result<(Outcome, f64)> {
    let root = store.snapshot();
    let version = report.version;
    let (binding, mesh, gs, mut masks) = report.run(Check::Registration, |count| {
        let b = binding.ok_or(Error::MissingBinding)?;
        let (m, g) = b.resolve(&root, version)?;
        let masks = gate::Masks::new(&root, b.registration, m, g, fixed)?;
        *count = 1;
        Ok((b, m, g, masks))
    })?;
    let reg = binding.registration;
    let Driven {
        target,
        witness,
        weights,
    } = report.run(Check::DriverVertices, |n| driver.apply(mesh, &mut masks, n))?;
    report.fixed_vertices = report.run(Check::FixedVertices, |count| {
        let mut fixed = 0;
        for id in mesh.vertices().iter()? {
            let p = target.position(id)?;
            if !finite(p.map(f64::from)) {
                return Err(Error::NonFiniteVertex(id));
            }
            if masks.vertices[id as usize] {
                if p != mesh.position(id)? {
                    return Err(Error::FixedVertex(id));
                }
                fixed += 1;
            }
            *count += 1;
        }
        Ok(fixed)
    })?;
    let faces = report.run(Check::FaceOrientationAndGradient, |count| {
        let mut faces: Vec<Option<Transport>> = (0..mesh.columns().corner_vertices.len() / 3)
            .map(|_| None)
            .collect();
        for face in mesh.faces().iter()? {
            let (ids, before) = triangle(mesh, face)?;
            let (next, after) = triangle(&target, face)?;
            if ids != next {
                return Err(Error::StaleFace(face));
            }
            faces[face as usize] = Some(Transport::new(face, before, after, witness)?);
            *count += 1;
        }
        Ok(faces)
    })?;
    report.retained_intersections = report.run(Check::NewIntersections, |n| {
        gate::intersections(mesh, &target, n)
    })?;
    let origins = Origins::new(mesh, gs)?;
    // Both consumers traverse active physical rows in increasing order.
    let lookup = || {
        let mut rows = binding.rows.iter();
        let faces = &faces;
        move |id| {
            let row = rows
                .next()
                .filter(|r| r.row == id)
                .ok_or(weight_field::Error::MissingBinding)?;
            let face = faces
                .get(row.face as usize)
                .and_then(Option::as_ref)
                .ok_or(weight_field::Error::MissingBinding)?;
            Ok::<_, deform::Error>((row, face))
        }
    };
    let mut max_error_m = 0f64;
    let posed = report.run(Check::CenterTransport, |count| {
        let mut next = lookup();
        let mut cause = None;
        gaussian_pose::deform_to(gs, |id, p| {
            let (row, face) = next(id)?;
            let mut transport = || -> Result<_> {
                let fixed = &mut masks.gs[id as usize];
                *fixed |= row.vertices.iter().all(|&v| masks.vertices[v as usize]);
                if let Some(w) = &weights {
                    let x = w
                        .registered_position(p, origins.gs)
                        .map_err(|e| Error::Field(e.into()))?;
                    // Geodesic chart of the largest barycentric component.
                    // Respect binding corner order on exact ties.
                    let k = (1..3).fold(0, |i, j| {
                        if row.barycentric[j] > row.barycentric[i] {
                            j
                        } else {
                            i
                        }
                    });
                    let sample = w
                        .evaluate_position(&x, Some(row.vertices[k]))
                        .map_err(|e| Error::Field(e.into()))?;
                    *fixed |= sample.is_fixed();
                    if let Driver::Weighted { field, .. } = driver {
                        let d = field.deformation(&x, sample).map_err(Error::Field)?;
                        let sign = Orientation::from_sign(d.determinant_sign());
                        if sign != Orientation::Positive {
                            return Err(Error::CenterOrientation(id, sign));
                        }
                        if !d.above_minimum_determinant() || d.gradient().is_err() {
                            return Err(Error::InvalidGradient(id));
                        }
                    }
                }
                if *fixed
                    && let Driver::Rigid {
                        rotation,
                        translation,
                    } = driver
                    && moves(rotation, translation, origins.registered(p))
                {
                    return Err(Error::FixedGaussian(id, Attribute::Position));
                }
                let x = face.center(row.barycentric, p, origins);
                if *fixed
                    && x.iter()
                        .zip(p)
                        .any(|(a, b)| !a.clone().sub(&N::new(b)).sign().is_eq())
                {
                    return Err(Error::FixedGaussian(id, Attribute::Position));
                }
                let stored = x.each_ref().map(store_coordinate);
                let error = measured_error(x, stored, &binding.diagonal_squared)
                    .ok_or(Error::PrecisionLoss(id))?;
                max_error_m = max_error_m.max(error);
                *count += 1;
                Ok((face.differential(sub(stored, p)), stored))
            };
            transport().map_err(|e| {
                cause = Some(e);
                deform::Error::NonFinite
            })
        })
        .map_err(|e| cause.unwrap_or(Error::Pose(e)))
    })?;
    report.fixed_gaussians = masks.gs.iter().filter(|x| **x).count();
    let colored = report.run(Check::Appearance, |count| {
        let mut next = lookup();
        sh_rotation::rotate_sh(&posed, |id| {
            let (_, face) = next(id)?;
            *count += 1;
            Ok(face.differential([0.; 3]))
        })
        .map_err(Error::Appearance)
    })?;
    #[cfg(test)]
    let colored = gate::tests::inject_draft(colored);
    report.run(Check::FixedAndPositiveDefinite, |n| {
        gate::draft(gs, &colored, &masks, n)
    })?;
    gate::mesh_readback(report, reg.mesh, &target)?;
    report.run(Check::GaussianReadback, |n| {
        gate::gaussian_readback(reg.gs, &colored, &masks, n)
    })?;
    #[cfg(test)]
    gate::tests::inject_report(report);
    report.require_complete()?;
    report.run(Check::Publication, |count| {
        // Delay even the reservation until both readbacks have passed. Recheck
        // input pages and both revision fences at the publication boundary.
        mesh.verify_pages()?;
        gs.verify_pages()?;
        let mut batch = store.begin(
            options,
            &[
                Step::On(reg.mesh, reg.mesh_rev),
                Step::On(reg.gs, reg.gs_rev),
            ],
        )?;
        batch
            .step(|e| e.edit_mesh(|_| Ok(((mesh.stamp != target.stamp).then_some(target), ()))))?;
        batch.step(|e| {
            e.edit_gaussians(|_| Ok(((gs.stamp != colored.stamp).then_some(colored), ())))
        })?;
        let outcome = batch.commit()?;
        *count = 1;
        Ok((outcome, max_error_m))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary32_midpoints_keep_tiny_residuals_and_round_ties_to_even() {
        let tail = N::new(2f64.powi(-300));
        for low in [0f32, f32::from_bits(1), 1., 1f32.next_up(), f32::MAX] {
            let a = f64::from(low);
            let b = f64::from(low.next_up());
            let mid = if b.is_finite() {
                (a + b) / 2.
            } else {
                a + 2f64.powi(103)
            };
            let tied = if low.to_bits() & 1 == 0 { a } else { b };
            for sign in [1., -1.] {
                let value = N::new(sign * mid);
                let offset = tail.mul(&N::new(sign));
                assert_eq!(store_coordinate(&value), sign * tied);
                assert_eq!(store_coordinate(&value.clone().sub(&offset)), sign * a);
                assert_eq!(store_coordinate(&value.add(&offset)), sign * b);
            }
        }
    }

    #[test]
    fn error_limit_is_closed_even_with_a_subnormal_tail() {
        let x = N::new(2f64.powi(80));
        let stored = [2f64.powi(80), 0., 0.];
        let check = |dx| {
            measured_error(
                [x.clone().add(&dx), N::new(0.), N::new(0.)],
                stored,
                &N::new(1e8),
            )
        };
        let tail = N::new(f64::from_bits(1));
        assert_eq!(check(N::new(1.)), Some(1.));
        assert_eq!(check(N::new(1.).sub(&tail)), Some(1.));
        assert_eq!(check(N::new(1.).add(&tail)), None);
    }
}
