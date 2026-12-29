//! Compact 3-D Wendland C² interpolation in local metres. No polynomial
//! tail, regularization or nearest-point extrapolation outside the balls.
use crate::{
    expansion::{Exact, wide::Number as N},
    selection::geometry::{
        cross, dot,
        integer::{Int, Unit},
        sub,
    },
    weight_field::{self, Offset, Point, Position, Sample, WeightField},
};
use std::{array::from_fn, cmp::Ordering, collections::BTreeMap};

pub const MAX_CONTROLS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Control {
    pub centre: Point,
    pub delta: Point,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Error {
    Empty,
    TooMany,
    InvalidRadius,
    NonFinite,
    NonFiniteDisplacement(Point),
    Conflict(Point),
    IllConditioned,
    Weight(weight_field::Error),
}

impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::Empty => "empty_selection",
            Self::TooMany => "resource_limit",
            Self::InvalidRadius => "invalid_radius",
            Self::NonFinite | Self::NonFiniteDisplacement(_) => "non_finite",
            Self::Conflict(_) => "constraint_conflict",
            Self::IllConditioned => "ill_conditioned",
            Self::Weight(e) => e.code(),
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct Evaluation {
    pub displacement: Point,
    /// Row a, column b = ∂u_a/∂x_b. Does not include the identity.
    pub jacobian: [Point; 3],
}

fn checked(p: Point) -> Result<Point> {
    if !p.iter().all(|v| v.is_finite()) {
        return Err(Error::NonFinite);
    }
    Ok(p.map(|v| if v == 0. { 0. } else { v }))
}

impl Evaluation {
    fn checked_jacobian(mut self) -> Result<Self> {
        for row in &mut self.jacobian {
            *row = checked(*row)?;
        }
        Ok(self)
    }

    /// Exact sign of det(I + J) for the stored binary64 Jacobian. A
    /// non-finite component has no sign and must fail the foldover guard.
    pub fn orientation(&self) -> Option<Ordering> {
        let mut min = 0;
        let mut max = 0; // Include the identity in the exponent range.
        for &v in self.jacobian.as_flattened() {
            if !v.is_finite() {
                return None;
            }
            if v != 0. {
                let exponent = (v.abs().to_bits() >> 52) as i32 - 1023;
                min = min.min(exponent);
                max = max.max(exponent);
            }
        }

        // Keep all nonzero factors in [2^-280, 2^301) before adding I.
        // Every triple product is then a multiple of 2^-996 and even
        // the sum of absolute products fits below 2^910. A common positive
        // power of two preserves the sign and every bit of each input.
        let lo = -280 - min;
        let hi = 300 - max;
        if lo > hi {
            // No safe common expansion scale (includes all subnormals).
            // Measure all nine entries and the identity in one dyadic unit.
            let unit = Unit::common(self.jacobian.into_iter().flatten().chain([1.]));
            let one = unit.length(1.);
            let mut rows = self.jacobian.map(|row| row.map(|v| unit.length(v)));
            for (i, row) in rows.iter_mut().enumerate() {
                row[i] = &row[i] + &one;
            }
            return Some(dot(&rows[0], &cross(&rows[1], &rows[2])).cmp(&Int::Small(0)));
        }
        let scale = 2f64.powi(0.clamp(lo, hi));
        let one = Exact::new(scale);
        let mut rows = self.jacobian.map(|row| row.map(|v| Exact::new(v * scale)));
        for (i, row) in rows.iter_mut().enumerate() {
            // TwoSum retains the tail even when a rounded 1 + J_ii is 1.
            row[i] = one.clone().add(&row[i]);
        }
        let [[a, b, c], [d, e, f], [g, h, i]] = rows;
        Some(
            a.mul(&e.mul(&i).sub(&f.mul(&h)))
                .sub(&b.mul(&d.mul(&i).sub(&f.mul(&g))))
                .add(&c.mul(&d.mul(&h).sub(&e.mul(&g))))
                .sign(),
        )
    }

    /// Apply a previously evaluated N1 sample, including the outer product.
    pub fn weighted(self, sample: Sample) -> Result<Self> {
        let w = sample.weight;
        if !(0. ..=1.).contains(&w) {
            return Err(Error::NonFinite);
        }
        Self {
            displacement: checked(self.displacement.map(|v| w * v))?,
            jacobian: from_fn(|a| {
                from_fn(|b| w * self.jacobian[a][b] + self.displacement[a] * sample.gradient[b])
            }),
        }
        .checked_jacobian()
    }
}

// A rounded norm can put an oblique boundary one ulp inside. In this
// narrow band use common dyadic units, even for mixed-scale coordinates
// whose squared residuals would underflow after scaling by the radius.
fn outside(x: Point, centre: Point, radius: f64) -> bool {
    let unit = Unit::common(x.into_iter().chain(centre).chain([radius]));
    let d = from_fn(|i| &unit.length(x[i]) - &unit.length(centre[i]));
    let r = unit.length(radius);
    dot(&d, &d) >= &r * &r
}

// Reject outside axes first: subtraction may overflow for opposite finite
// extremes, which already proves disjointness. Never form R² or divide by r.
fn support(x: Point, centre: Point, radius: f64) -> Option<(f64, Point)> {
    let offset: Point = from_fn(|i| x[i] - centre[i]);
    if offset.iter().any(|d| d.abs() >= radius) {
        return None;
    }
    let d = offset.map(|v| v / radius);
    let r = d[0].hypot(d[1]).hypot(d[2]);
    if r >= 1. || (r >= 1. - 8. * f64::EPSILON && outside(x, centre, radius)) {
        return None;
    }
    Some((r, d))
}

// Return K(r), 1-r and the normalized offset. Near the cutoff, computing
// 1-r from a rounded norm can erase an interior value or admit an exterior one.
fn query_support(x: &Position, centre: Point, radius: f64) -> Option<(f64, f64, Point)> {
    let p = match x {
        Position::Local(p) => {
            let (r, d) = support(*p, centre, radius)?;
            return Some((weight_field::kernel_value(r), 1. - r, d));
        }
        Position::Registered(p) => p,
    };
    let offset = Offset::new(p, centre);
    let d = offset.scaled(radius);
    let r = norm(d);
    if r > 1. + 8. * f64::EPSILON {
        return None;
    }
    if r >= 1. - 8. * f64::EPSILON {
        let gap = offset.support_gap(radius);
        return (gap > 0.).then_some((gap.powi(4) * (1. + 4. * r), gap, d));
    }
    Some((weight_field::kernel_value(r), 1. - r, d))
}

fn norm([x, y, z]: Point) -> f64 {
    x.hypot(y).hypot(z)
}

// Dense lower triangle, one factorization and three right-hand sides.
// Diagonal of K is one, so the Schur pivot test is scale independent.
fn solve(controls: &[Control], radius: f64) -> Result<Vec<Point>> {
    let n = controls.len();
    let mut lower = vec![0.; n * n];
    let mut rhs = Vec::<Point>::with_capacity(n);
    for (i, control) in controls.iter().enumerate() {
        let mut y = control.delta;
        for j in 0..=i {
            let mut entry = support(control.centre, controls[j].centre, radius)
                .map_or(0., |(r, _)| weight_field::kernel_value(r));
            for k in 0..j {
                entry -= lower[i * n + k] * lower[j * n + k];
            }
            if i == j {
                if !entry.is_finite() || entry <= 1e-10 {
                    return Err(Error::IllConditioned);
                }
                lower[i * n + j] = entry.sqrt();
                rhs.push(checked(y.map(|v| v / lower[i * n + j]))?);
            } else {
                let l = entry / lower[j * n + j];
                lower[i * n + j] = l;
                y = from_fn(|a| y[a] - l * rhs[j][a]);
            }
        }
    }
    for i in (0..n).rev() {
        let mut y = rhs[i];
        for j in i + 1..n {
            y = from_fn(|a| y[a] - lower[j * n + i] * rhs[j][a]);
        }
        rhs[i] = checked(y.map(|v| v / lower[i * n + i]))?;
    }
    Ok(rhs)
}

type Cell = [i64; 3];
type Grid = BTreeMap<Cell, Vec<usize>>;

fn cell(x: Point, radius: f64) -> Option<Cell> {
    let mut result = [0; 3];
    for (i, v) in x.into_iter().enumerate() {
        let q = v / radius;
        if q.abs() >= (1u64 << 52) as f64 {
            return None;
        }
        // Division can round up across a cell boundary. Resolve the side
        // with one fused remainder, including q = -0 for tiny negatives.
        let floor = q.floor();
        result[i] = floor as i64 - i64::from((-floor).mul_add(radius, v) < 0.);
    }
    Some(result)
}

// The grid is an optimization only. Use the exact side of integer cell
// boundaries even when the rebased position itself cannot fit in binary64.
fn query_cell(x: &Position, radius: f64) -> Option<Cell> {
    let p = match x {
        Position::Local(y) => return cell(*y, radius),
        Position::Registered(p) => p,
    };
    let mut result = [0; 3];
    let width = N::new(radius);
    for (i, coordinate) in p.iter().enumerate() {
        let q = coordinate.ratio(&width);
        if q.abs() >= (1u64 << 52) as f64 {
            return None;
        }
        let floor = q.floor();
        let remainder = coordinate.clone().sub(&N::new(floor).mul(&width));
        result[i] = floor as i64 - i64::from(remainder.sign().is_lt());
    }
    Some(result)
}

fn index(controls: &[Control], radius: f64) -> Option<Grid> {
    let mut grid = Grid::new();
    for (id, control) in controls.iter().enumerate() {
        let [x, y, z] = cell(control.centre, radius)?;
        // Scatter once, so each query reads a single already sorted list.
        for i in x - 1..=x + 1 {
            for j in y - 1..=y + 1 {
                for k in z - 1..=z + 1 {
                    grid.entry([i, j, k]).or_default().push(id);
                }
            }
        }
    }
    Some(grid)
}

pub struct CompactRbf {
    radius: f64,
    controls: Vec<Control>,
    coefficients: Vec<Point>,
    grid: Option<Grid>,
    residual: f64,
}

impl CompactRbf {
    /// Exact duplicate constraints coalesce. No partially fitted field
    /// escapes on a conflicting target, unstable solve or failed residual.
    pub fn fit(radius: f64, input: &[Control]) -> Result<Self> {
        if !radius.is_finite() || radius <= 0. || !radius.recip().is_finite() {
            return Err(Error::InvalidRadius);
        }
        if input.is_empty() {
            return Err(Error::Empty);
        }
        if input.len() > MAX_CONTROLS {
            return Err(Error::TooMany);
        }
        let mut controls = input.to_vec();
        for c in &mut controls {
            c.centre = checked(c.centre)?;
            c.delta = checked(c.delta)?;
        }
        controls.sort_unstable_by(|a, b| weight_field::order(&a.centre, &b.centre));
        for pair in controls.windows(2) {
            if pair[0].centre == pair[1].centre && pair[0].delta != pair[1].delta {
                return Err(Error::Conflict(pair[0].centre));
            }
        }
        controls.dedup();
        let mut field = Self {
            radius,
            coefficients: solve(&controls, radius)?,
            grid: index(&controls, radius),
            controls,
            residual: 0.,
        };
        let mut scale = 0f64;
        for c in &field.controls {
            // Derivatives can overflow even with exact interpolation. Only
            // the row evaluation has the context to report that failure.
            let u = field.displacement(&Position::Local(c.centre), None)?;
            let error = norm(from_fn(|a| u[a] - c.delta[a]));
            field.residual = field.residual.max(error);
            scale = scale.max(norm(c.delta));
        }
        if !scale.is_finite() || !field.residual.is_finite() || field.residual > scale * 1e-9 {
            return Err(Error::IllConditioned);
        }
        Ok(field)
    }

    pub fn max_residual_m(&self) -> f64 {
        self.residual
    }

    pub fn control_count(&self) -> usize {
        self.controls.len()
    }

    pub fn evaluate(&self, x: Point) -> Result<Evaluation> {
        self.evaluate_position(&Position::Local(checked(x)?))
    }

    pub(crate) fn evaluate_position(&self, x: &Position) -> Result<Evaluation> {
        let mut jacobian = [[0.; 3]; 3];
        let displacement = self.displacement(x, Some(&mut jacobian))?;
        Evaluation {
            displacement,
            jacobian,
        }
        .checked_jacobian()
    }

    fn displacement(&self, x: &Position, jacobian: Option<&mut [Point; 3]>) -> Result<Point> {
        let value = if let Some(grid) = &self.grid
            && let Some(key) = query_cell(x, self.radius)
        {
            match grid.get(&key) {
                Some(ids) => self.sum(x, ids.iter().copied(), jacobian),
                None => [0.; 3],
            }
        } else {
            self.sum(x, 0..self.controls.len(), jacobian)
        };
        checked(value).map_err(|_| match x {
            Position::Local(p) => Error::NonFiniteDisplacement(*p),
            Position::Registered(_) => Error::NonFinite,
        })
    }

    fn sum(
        &self,
        x: &Position,
        ids: impl Iterator<Item = usize>,
        mut jacobian: Option<&mut [Point; 3]>,
    ) -> Point {
        let mut value = [0.; 3];
        for i in ids {
            let Some((phi, gap, d)) = query_support(x, self.controls[i].centre, self.radius) else {
                continue;
            };
            for (v, coefficient) in value.iter_mut().zip(self.coefficients[i]) {
                *v += coefficient * phi;
            }
            if let Some(rows) = jacobian.as_deref_mut() {
                let factor = -20. * gap.powi(3);
                let gradient = d.map(|v| (factor * v) / self.radius);
                for (row, coefficient) in rows.iter_mut().zip(self.coefficients[i]) {
                    for (entry, derivative) in row.iter_mut().zip(gradient) {
                        *entry += coefficient * derivative;
                    }
                }
            }
        }
        value
    }

    /// Both fields must be expressed in the same local frame. For geodesic
    /// weights the caller supplies the matching chart, as in WeightField.
    pub fn evaluate_weighted(
        &self,
        x: Point,
        weights: &WeightField<'_>,
        chart: Option<u32>,
    ) -> Result<Evaluation> {
        let sample = weights.evaluate(x, chart).map_err(Error::Weight)?;
        if sample.weight == 0. {
            return Ok(Evaluation::default());
        }
        self.evaluate(x)?.weighted(sample)
    }
}

/// Conservative guard on the stored, rounded geometry of a position-only
/// edit. Test changed triangles in the same coordinate frame and topology.
/// A nonpositive normal dot also rejects a collapsed or edge-on result.
pub fn first_flipped_face(
    before: &crate::Mesh,
    after: &crate::Mesh,
) -> std::result::Result<Option<u32>, crate::StorageError> {
    for face in before.faces().iter()? {
        let [a, b, c] = before.triangle(face)?;
        let points = |m: &crate::Mesh| -> std::result::Result<_, crate::StorageError> {
            Ok([m.position(a)?, m.position(b)?, m.position(c)?])
        };
        let original = points(before)?;
        let moved = points(after)?;
        if original
            .iter()
            .chain(&moved)
            .flatten()
            .any(|v| !v.is_finite())
        {
            return Ok(Some(face));
        }
        if original == moved {
            continue;
        }
        let unit = Unit::common(original.into_iter().chain(moved).flatten().map(f64::from));
        let normal = |tri: [[f32; 3]; 3]| {
            let [a, b, c] = tri.map(|p| p.map(|v| unit.length(f64::from(v))));
            cross(&sub(&b, &a), &sub(&c, &a))
        };
        if dot(&normal(original), &normal(moved)) <= Int::Small(0) {
            return Ok(Some(face));
        }
    }
    Ok(None)
}
