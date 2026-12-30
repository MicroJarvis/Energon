//! Local ARAP on a verified, immutable mesh draft. Only return sparse
//! position writes after convergence and validation of the stored geometry.
mod factor;
mod rotation;
mod surface;

use crate::{
    Mesh, StorageError,
    selection::ObjectHandle,
    weight_field::{self, Constraints, Mode, Point, WeightField},
};
use factor::Factor;
use rotation::{accumulate, apply, polar};
use std::{array::from_fn, collections::BTreeMap, sync::Arc};
use surface::Reference;

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Error {
    Field(weight_field::Error),
    BadTargets,
    Underconstrained(u32),
    IllConditioned,
    InvalidFace(u32),
    Fold(u32),
    Intersection(u32),
    Precision(u32),
    Limit,
    NotConverged {
        iterations: u32,
        residual_m: f64,
        tolerance_m: f64,
    },
}

impl From<StorageError> for Error {
    fn from(e: StorageError) -> Self {
        Self::Field(e.into())
    }
}
impl From<weight_field::Error> for Error {
    fn from(e: weight_field::Error) -> Self {
        Self::Field(e)
    }
}

impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::Field(e) => e.code(),
            Self::BadTargets => "bad_args",
            Self::Underconstrained(_) => "underconstrained",
            Self::IllConditioned => "ill_conditioned",
            Self::InvalidFace(_) => "invalid_surface",
            Self::Fold(_) => "fold",
            Self::Intersection(_) => "self_intersection",
            Self::Precision(_) => "precision_loss",
            Self::Limit => "resource_limit",
            Self::NotConverged { .. } => "not_converged",
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Stats {
    pub builds: u64,
    pub hits: u64,
    pub invalidations: u64,
}

#[derive(Debug, PartialEq)]
pub struct Solution {
    pub edits: Vec<(u32, [f32; 3])>,
    pub iterations: u32,
    pub residual_m: f64,
    pub tolerance_m: f64,
    pub free: usize,
    pub cache_hit: bool,
}

#[derive(Clone, Default)]
pub struct Solver {
    cached: Option<Arc<System>>,
    stats: Stats,
}

impl Solver {
    pub fn stats(&self) -> Stats {
        self.stats
    }

    pub fn invalidate(&mut self) {
        if self.cached.take().is_some() {
            self.stats.invalidations += 1;
        }
    }

    /// One translation shared by all controls, or one displacement per
    /// control in request order. All quantities are in canonical metres.
    pub fn solve(
        &mut self,
        mesh: &Mesh,
        spec: Constraints<'_>,
        deltas: &[Point],
        limit: u32,
    ) -> Result<Solution> {
        self.solve_for(None, mesh, spec, deltas, limit)
    }

    /// Scene callers supply the session's generation-bearing handle, even
    /// when two entries started from clones of the very same asset.
    pub fn solve_for(
        &mut self,
        object: Option<ObjectHandle>,
        mesh: &Mesh,
        spec: Constraints<'_>,
        deltas: &[Point],
        limit: u32,
    ) -> Result<Solution> {
        self.run(object, mesh, spec, deltas, limit, false)
    }

    // P5 owns the final full-surface checks, including the distinction
    // between retained and newly intersecting face pairs. Keep standalone
    // N4 on its original, stricter moving-face policy.
    pub(crate) fn proxy_draft(
        mesh: &Mesh,
        spec: Constraints<'_>,
        deltas: &[Point],
        limit: u32,
    ) -> Result<Solution> {
        Self::default().run(None, mesh, spec, deltas, limit, true)
    }

    fn run(
        &mut self,
        object: Option<ObjectHandle>,
        mesh: &Mesh,
        spec: Constraints<'_>,
        deltas: &[Point],
        limit: u32,
        proxy: bool,
    ) -> Result<Solution> {
        if limit > 512 {
            return Err(Error::Limit);
        }
        if deltas.is_empty() || (deltas.len() != 1 && deltas.len() != spec.controls.len()) {
            return Err(Error::BadTargets);
        }
        if !deltas
            .iter()
            .flatten()
            .all(|x| x.is_finite() && x.abs() <= f32::MAX as f64)
        {
            return Err(weight_field::Error::NonFinite.into());
        }
        // Read even on a hit: a cold page failure must never be hidden by
        // a previously materialized reference or an unchanged revision.
        let reference = Reference::read(object, mesh, spec)?;
        let hit = self.cached.as_ref().filter(|s| s.reference == reference);
        let system = match hit {
            Some(s) => Arc::clone(s),
            None => Arc::new(reference.build()?),
        };
        let mut result = system.iterate(spec.controls, deltas, limit)?;
        if !proxy {
            system.reference.validate(&result.edits)?;
        }
        if hit.is_some() {
            result.cache_hit = true;
            self.stats.hits += 1;
        } else {
            self.invalidate();
            self.cached = Some(system);
            self.stats.builds += 1;
        }
        Ok(result)
    }
}

struct System {
    reference: Reference,
    patches: Vec<Patch>,
}

// One positive component plus its own copies of all incident fixed rows.
// Even fixed-fixed edges belong to a particular rotation neighbourhood.
struct Patch {
    rows: Vec<u32>,
    rest: Vec<Point>,
    adjacency: Vec<Vec<(usize, f64)>>,
    free: usize,
    factor: Factor,
}

fn add(a: Point, b: Point) -> Point {
    from_fn(|i| a[i] + b[i])
}
fn sub(a: Point, b: Point) -> Point {
    from_fn(|i| a[i] - b[i])
}
fn scale(a: Point, w: f64) -> Point {
    a.map(|x| x * w)
}
fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: Point) -> f64 {
    a[0].hypot(a[1]).hypot(a[2])
}
fn cross([x, y, z]: Point, [a, b, c]: Point) -> Point {
    [y * c - z * b, z * a - x * c, x * b - y * a]
}

impl Patch {
    // Work in displacements. This avoids cancellation of a large constant
    // reference translation in the global right-hand side.
    fn step(&self, u: &[Point]) -> Result<Vec<Point>> {
        let mut rotations = Vec::with_capacity(u.len());
        for (i, edges) in self.adjacency.iter().enumerate() {
            let mut c = [[0.; 3]; 3];
            for &(j, w) in edges {
                let p = sub(self.rest[i], self.rest[j]);
                accumulate(&mut c, add(p, sub(u[i], u[j])), p, w);
            }
            rotations.push(polar(c)?);
        }
        let mut rhs = vec![[0.; 3]; self.free];
        for (i, b) in rhs.iter_mut().enumerate() {
            for &(j, w) in &self.adjacency[i] {
                let p = sub(self.rest[i], self.rest[j]);
                let q = scale(add(apply(rotations[i], p), apply(rotations[j], p)), 0.5);
                let pinned = if j >= self.free { u[j] } else { [0.; 3] };
                *b = add(*b, scale(add(sub(q, p), pinned), w));
            }
        }
        self.factor.solve(&mut rhs);
        Ok(rhs)
    }

    fn relax(&self, u: &mut [Point], distance: f64, limit: u32) -> Result<(u32, f64)> {
        let tolerance_m = tolerance(distance);
        let mut residual_m = distance;
        for iterations in 1..=limit {
            let next = self.step(u)?;
            residual_m = 0.;
            for (old, new) in u.iter_mut().zip(next) {
                let delta = norm(sub(new, *old));
                if !delta.is_finite() {
                    return Err(Error::IllConditioned);
                }
                residual_m = residual_m.max(delta);
                *old = new;
            }
            if residual_m <= tolerance_m {
                return Ok((iterations, residual_m));
            }
        }
        Err(Error::NotConverged {
            iterations: limit,
            residual_m,
            tolerance_m,
        })
    }
}

fn tolerance(distance: f64) -> f64 {
    (distance * 1e-4).min(1e-6)
}

impl System {
    fn iterate(&self, controls: &[u32], deltas: &[Point], limit: u32) -> Result<Solution> {
        let targets: BTreeMap<_, _> = controls
            .iter()
            .copied()
            .zip(deltas.iter().copied().cycle())
            .collect();
        // Validate every component before considering the iteration budget.
        let mut initial = self
            .patches
            .iter()
            .map(|patch| patch.displacements(&self.reference, &targets))
            .collect::<Result<Vec<_>>>()?;
        let distance = deltas.iter().copied().map(norm).fold(0., f64::max);
        let tolerance_m = tolerance(distance);
        // Never infer identity from a squared length, rounded target or edit count.
        if limit == 0 && deltas.iter().flatten().any(|&x| x != 0.) {
            return Err(Error::NotConverged {
                iterations: 0,
                residual_m: distance,
                tolerance_m,
            });
        }
        let mut iterations = 0;
        let mut residual_m = 0f64;
        let mut edits = Vec::new();
        for (patch, u) in self.patches.iter().zip(&mut initial) {
            let pins = &u[patch.free..];
            if pins.iter().flatten().all(|&x| x == 0.) {
                // The exact identity fixed point needs no numerical polar fit.
                continue;
            }
            let local = pins.iter().copied().map(norm).fold(0., f64::max);
            let (steps, last) = patch.relax(u, local, limit)?;
            iterations = iterations.max(steps);
            residual_m = residual_m.max(last);
            patch.append_edits(&self.reference, u, &mut edits)?;
        }

        Ok(Solution {
            edits,
            iterations,
            residual_m,
            tolerance_m,
            free: self.patches.iter().map(|p| p.free).sum(),
            cache_hit: false,
        })
    }
}
