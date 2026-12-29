//! Read-only soft selection on the current edit columns, in local metres.
//! No cache survives a change of geometry, active rows, seam data or generation.
mod bounds;
mod graph;
mod kernel;
mod overlap;
mod position;
use crate::expansion::wide::Number as N;
use crate::{Gaussians, Mesh, Object, Scene, StorageError, selection::ObjectHandle};
use energon_core::ActiveRows;
pub(crate) use kernel::{Kernel, Scaled};
pub(crate) use position::{Offset, Position};
use std::array::from_fn;

pub type Point = [f64; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Euclidean,
    Geodesic,
}

/// Physical row IDs in the borrowed input. Empty fixed sets are allowed.
#[derive(Debug, Clone, Copy)]
pub struct Constraints<'a> {
    pub mode: Mode,
    pub radius_m: f64,
    pub controls: &'a [u32],
    pub fixed: &'a [u32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Storage(StorageError),
    EmptyControl,
    Conflict(u32),
    InvalidRadius,
    NonFinite,
    InvalidSurface,
    MissingBinding,
    UnitUnknown,
}

impl From<StorageError> for Error {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}

impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::Storage(StorageError::StaleHandle) => "stale_rev",
            Self::Storage(e) => e.code(),
            Self::EmptyControl => "empty_selection",
            Self::Conflict(_) => "constraint_conflict",
            Self::InvalidRadius => "invalid_radius",
            Self::NonFinite => "non_finite",
            Self::InvalidSurface => "invalid_surface",
            Self::MissingBinding => "missing_binding",
            Self::UnitUnknown => "unit_unknown",
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Distance {
    pub metres: f64,
    pub gradient: Point,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Control,
    Transition,
    Fixed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// None denotes an unreachable vertex, including seam locks.
    pub distance: Option<Distance>,
    pub weight: f64,
    pub gradient: Point,
}

impl Sample {
    pub fn region(self) -> Region {
        if self.is_fixed() {
            Region::Fixed
        } else if self.weight == 1. {
            Region::Control
        } else {
            Region::Transition
        }
    }

    // A positive interior weight can round to zero while its spatial
    // derivative is still representable. Only the zero jet is fixed.
    pub(crate) fn is_fixed(self) -> bool {
        self.weight == 0. && self.gradient == [0.; 3]
    }

    fn checked(distance: Option<Distance>, weight: f64, gradient: Point) -> Result<Self> {
        if !weight.is_finite() {
            return Err(Error::NonFinite);
        }
        // Rounding a near-one transition to unity must not add a control.
        let upper = if distance.is_some_and(|d| d.metres > 0.) {
            1f64.next_down()
        } else {
            1.
        };
        let weight = weight.clamp(0., upper);
        let gradient = if weight == 1. {
            [0.; 3]
        } else {
            finite(gradient)?
        };
        Ok(Self {
            distance,
            weight,
            gradient,
        })
    }
}

fn finite(p: Point) -> Result<Point> {
    if !p.into_iter().all(f64::is_finite) {
        return Err(Error::NonFinite);
    }
    Ok(p.map(|v| if v == 0. { 0. } else { v }))
}

pub(crate) fn order(a: &Point, b: &Point) -> std::cmp::Ordering {
    a.iter()
        .zip(b)
        .map(|(a, b)| a.total_cmp(b))
        .find(|o| !o.is_eq())
        .unwrap_or(std::cmp::Ordering::Equal)
}

// Leave ordinary lengths alone: a right shift can round a small component
// to a subnormal before the division. At the low end even 2^-1074 scales
// to 2^-52. At the high end the scaled norm stays below 2^513.
const SMALL: f64 = f64::from_bits((1023 - 500) << 52);
const LARGE: f64 = f64::from_bits((1023 + 500) << 52);
const UP: f64 = f64::from_bits((1023 + 1022) << 52);
const DOWN: f64 = f64::from_bits((1023 - 512) << 52);

fn direction_scale(compare_max: impl Fn(f64) -> std::cmp::Ordering) -> f64 {
    if compare_max(SMALL).is_lt() {
        UP
    } else if compare_max(LARGE).is_gt() {
        DOWN
    } else {
        1.
    }
}

fn radial(x: Point, centre: Point) -> Result<(Distance, Scaled)> {
    let delta: Point = from_fn(|i| x[i] - centre[i]);
    let largest = delta.into_iter().map(f64::abs).fold(0., f64::max);
    if !largest.is_finite() {
        return Err(Error::NonFinite);
    }
    let scale = direction_scale(|bound| largest.total_cmp(&bound));
    let [a, b, c] = delta.map(|v| v * scale);
    let norm = a.hypot(b).hypot(c);
    if norm == 0. {
        return Ok((
            Distance {
                metres: 0.,
                gradient: [0.; 3],
            },
            Scaled::default(),
        ));
    }
    let length = Scaled::new(norm) / Scaled::new(scale);
    let metres = length.rounded();
    if !metres.is_finite() {
        return Err(Error::NonFinite);
    }
    let gradient = delta.map(|v| {
        if scale == DOWN && v.abs() < SMALL {
            // Restore the normal, finite denominator exactly. Scaling the
            // quotient instead could round twice at a subnormal midpoint.
            v / metres
        } else {
            (v * scale) / norm
        }
    });
    Ok((Distance { metres, gradient }, length))
}

// When the cutoff is close, subtracting a rounded norm loses significant
// digits in the gap (cubed for the slope, raised to four for the value).
// Switch to the squared residual before cancellation costs more than ten bits.
pub(crate) fn near_cutoff(t: f64) -> bool {
    (1. - t).abs() <= 1. / 1024.
}

struct Ball {
    centre: Point,
    radius: f64,
    // A fixed anchor can clip the radius to a non-representable length.
    fixed_square: Option<N>,
}

impl Ball {
    fn sample(&self, x: &Position) -> Result<Sample> {
        let distance = x.distance(self.centre, None, self.radius)?;
        let k = distance.kernel(self.radius, self.fixed_square.as_ref());
        distance.sample(x, k, self.radius, self.fixed_square.as_ref())
    }

    fn square(&self) -> N {
        self.fixed_square.clone().unwrap_or_else(|| {
            let r = N::new(self.radius);
            r.mul(&r)
        })
    }

    fn clip(&mut self, anchor: Point, row: u32) -> Result<()> {
        let (distance, _) = radial(self.centre, anchor)?;
        let d = distance.metres;
        if d == 0. {
            return Err(Error::Conflict(row));
        }
        if d > self.radius && !near_cutoff(d / self.radius) {
            return Ok(());
        }
        let offset = Offset::new(&anchor.map(N::new), self.centre);
        if self.square().sub(&offset.square).sign().is_gt() {
            self.radius = offset.length();
            self.fixed_square = Some(offset.square);
        }
        Ok(())
    }
}

enum Metric {
    Balls(Vec<Ball>),
    Graph(graph::Graph),
}

pub struct WeightField<'a> {
    source: Object<&'a Mesh, &'a Gaussians>,
    metric: Metric,
    origin: Point,
}

fn point(source: &Object<&Mesh, &Gaussians>, row: u32) -> Result<Point> {
    let p = match source {
        Object::Mesh(mesh) => mesh.position(row)?,
        Object::Gaussians(gs) => gs.center(row)?,
    };
    finite(p.map(f64::from))
}

impl<'a> WeightField<'a> {
    /// Resolve the full slot + generation before accessing any rows.
    pub fn at(scene: &'a Scene, handle: ObjectHandle, spec: Constraints<'_>) -> Result<Self> {
        match scene.get(handle)? {
            Object::Mesh(m) => Self::mesh(m, spec),
            Object::Gaussians(g) => Self::gaussians(g, spec),
        }
    }

    pub fn mesh(mesh: &'a Mesh, spec: Constraints<'_>) -> Result<Self> {
        Self::build(Object::Mesh(mesh), spec)
    }

    pub fn gaussians(gs: &'a Gaussians, spec: Constraints<'_>) -> Result<Self> {
        Self::build(Object::Gaussians(gs), spec)
    }

    fn build(source: Object<&'a Mesh, &'a Gaussians>, spec: Constraints<'_>) -> Result<Self> {
        let radius = spec.radius_m;
        if !radius.is_finite() || radius <= 0. || !radius.recip().is_finite() {
            return Err(Error::InvalidRadius);
        }
        if spec.controls.is_empty() {
            return Err(Error::EmptyControl);
        }
        let (rows, origin) = match source {
            Object::Mesh(m) => {
                m.verify_pages()?;
                (m.vertices(), m.source_transform().origin_shift())
            }
            Object::Gaussians(g) => (g.active(), g.origin_shift().ok_or(Error::UnitUnknown)?),
        };
        let origin = finite(origin)?;
        let mut fixed = spec.fixed.to_vec();
        fixed.sort_unstable();
        for &row in spec.controls.iter().chain(&fixed) {
            rows.require_active(row)?;
        }
        for &row in spec.controls {
            if fixed.binary_search(&row).is_ok() {
                return Err(Error::Conflict(row));
            }
        }
        let metric = match spec.mode {
            Mode::Geodesic => {
                let Object::Mesh(m) = source else {
                    return Err(Error::MissingBinding);
                };
                Metric::Graph(graph::Graph::build(m, spec)?)
            }
            Mode::Euclidean => {
                for row in rows.iter()? {
                    point(&source, row)?;
                }
                let mut centres = spec
                    .controls
                    .iter()
                    .map(|&row| point(&source, row))
                    .collect::<Result<Vec<_>>>()?;
                centres.sort_unstable_by(order);
                centres.dedup();
                // Keep each compact support outside every fixed anchor. The
                // field is smooth even at a bisector of two control points.
                let mut balls = Vec::with_capacity(centres.len());
                for centre in centres {
                    let mut ball = Ball {
                        centre,
                        radius,
                        fixed_square: None,
                    };
                    for &row in &fixed {
                        ball.clip(point(&source, row)?, row)?;
                    }
                    balls.push(ball);
                }
                Metric::Balls(balls)
            }
        };
        Ok(Self {
            source,
            metric,
            origin,
        })
    }

    pub fn rows(&self) -> &ActiveRows {
        match self.source {
            Object::Mesh(m) => m.vertices(),
            Object::Gaussians(g) => g.active(),
        }
    }

    /// Active vertex or centre in the same local frame as evaluate().
    pub fn position(&self, row: u32) -> Result<Point> {
        point(&self.source, row)
    }

    pub fn sample(&self, row: u32) -> Result<Sample> {
        self.evaluate(self.position(row)?, Some(row))
    }

    /// Evaluate another registered asset in this field's local frame. A
    /// geodesic query needs the caller's explicit proxy vertex association.
    pub fn center(&self, gs: &Gaussians, row: u32, proxy: Option<u32>) -> Result<Sample> {
        self.evaluate_position(&self.center_position(gs, row)?, proxy)
    }

    pub(crate) fn center_position(&self, gs: &Gaussians, row: u32) -> Result<Position> {
        let origin = gs.origin_shift().ok_or(Error::UnitUnknown)?;
        self.registered_position(gs.center(row)?.map(f64::from), origin)
    }

    /// Also used with centres read a page at a time from cold storage.
    pub(crate) fn registered_position(&self, p: Point, origin: Point) -> Result<Position> {
        Ok(Position::registered(
            finite(p)?,
            finite(origin)?,
            self.origin,
        ))
    }

    /// Spatial evaluation in local metres. A graph chart holds the shortest
    /// prefix fixed and varies its last endpoint, never searching by proximity.
    pub fn evaluate(&self, x: Point, chart: Option<u32>) -> Result<Sample> {
        self.evaluate_position(&Position::Local(finite(x)?), chart)
    }

    pub(crate) fn evaluate_position(&self, x: &Position, chart: Option<u32>) -> Result<Sample> {
        match &self.metric {
            Metric::Graph(graph) => {
                let v = chart.ok_or(Error::MissingBinding)?;
                self.rows().require_active(v)?;
                graph.evaluate(x, v)
            }
            Metric::Balls(balls) => {
                if let [ball] = balls.as_slice() {
                    ball.sample(x)
                } else {
                    overlap::evaluate(x, balls)
                }
            }
        }
    }
}
