//! Read-only soft selection on the current edit columns, in local metres.
//! No cache survives a change of geometry, active rows, seam data or generation.
mod graph;
mod position;
use crate::expansion::wide::Number as N;
use crate::{Gaussians, Mesh, Object, Scene, StorageError, selection::ObjectHandle};
use energon_core::ActiveRows;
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
        match self.weight {
            0. => Region::Fixed,
            1. => Region::Control,
            _ => Region::Transition,
        }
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
        let gradient = if weight == 0. || weight == 1. {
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

fn radial(x: Point, centre: Point) -> Result<Distance> {
    let [a, b, c] = from_fn(|i| x[i] - centre[i]);
    let metres = a.hypot(b).hypot(c);
    if !metres.is_finite() {
        return Err(Error::NonFinite);
    }
    let gradient = if metres == 0. {
        [0.; 3]
    } else {
        [a, b, c].map(|v| v / metres)
    };
    Ok(Distance { metres, gradient })
}

// When the cutoff is close, subtracting a rounded norm loses significant
// digits in the gap (cubed for the slope, raised to four for the value).
// Switch to the squared residual before cancellation costs more than ten bits.
pub(crate) fn near_cutoff(t: f64) -> bool {
    (1. - t).abs() <= 1. / 1024.
}

// The normalized distance and its complement can round independently.
// A positive gap is meaningful even when t has already rounded to one.
pub(crate) fn kernel_value(t: f64, gap: f64) -> f64 {
    if t < 0.25 {
        1. - t * t * (10. - t * (20. - t * (15. - 4. * t)))
    } else {
        gap.powi(4) * (1. + 4. * t)
    }
}

fn kernel(t: f64, gap: f64) -> (f64, f64) {
    if gap <= 0. {
        return (0., 0.);
    }
    (kernel_value(t, gap), -20. * t * gap.powi(3))
}

struct Ball {
    centre: Point,
    radius: f64,
    // A fixed anchor can clip the radius to a non-representable length.
    fixed_square: Option<N>,
}

impl Ball {
    fn clip(&mut self, anchor: Point, row: u32) -> Result<()> {
        let d = radial(self.centre, anchor)?.metres;
        if d == 0. {
            return Err(Error::Conflict(row));
        }
        if d > self.radius && !near_cutoff(d / self.radius) {
            return Ok(());
        }
        let offset = Offset::new(&anchor.map(N::new), self.centre);
        let bound = self
            .fixed_square
            .clone()
            .unwrap_or_else(|| N::new(self.radius).mul(&N::new(self.radius)));
        if bound.sub(&offset.square).sign().is_gt() {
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
        let p = finite(gs.center(row)?.map(f64::from))?;
        Ok(Position::registered(p, finite(origin)?, self.origin))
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
                let mut distance = None;
                let mut odds = 0.;
                let mut gradient = [0.; 3];
                for ball in balls {
                    let radius = x.distance(ball.centre, None, ball.radius)?;
                    let d = radius.distance;
                    if distance.is_none_or(|old: Distance| d.metres < old.metres) {
                        distance = Some(d);
                    }
                    let (k, dk) = radius.kernel(ball.radius, ball.fixed_square.as_ref());
                    // For a single support the normalized odds reduce to K.
                    // Avoid overflowing the unnormalized derivative near its centre.
                    if balls.len() == 1 {
                        return Sample::checked(
                            Some(d),
                            k,
                            d.gradient.map(|a| a * (dk / ball.radius)),
                        );
                    }
                    // Sum K/(1-K) then normalize. Unlike a product of
                    // complements this retains contrast in dense handle sets.
                    if d.metres == 0. {
                        return Sample::checked(Some(d), 1., [0.; 3]);
                    }
                    let complement = (1. - k).max(f64::EPSILON / 2.);
                    odds += k / complement;
                    let factor = (dk / ball.radius) / complement.powi(2);
                    gradient = from_fn(|i| gradient[i] + factor * d.gradient[i]);
                }
                let scale = 1. / (1. + odds);
                Sample::checked(distance, odds * scale, gradient.map(|a| a * scale.powi(2)))
            }
        }
    }
}
