use super::geometry::{
    Bounds, Point, Shape,
    integer::{Int, Unit},
    normal,
};
use super::{Domain, FrozenSelection, Object, Result, SelectionError::*, SelectionIndex, SetOp};
use crate::{Axis, LogScale, SH_C0, sigmoid};
use energon_core::{Column, PAGE_LEN, selection::RowSet};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    Red,
    Green,
    Blue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Attribute {
    /// Physical row ID, including gaps left by tombstones.
    Row,
    /// Activated Gaussian alpha.
    Opacity,
    /// Gaussian standard deviation in canonical meters.
    Scale(Axis),
    ScaleMax,
    /// Gaussian linear base color without clamping or normalized Mesh RGB8.
    Color(Channel),
    /// Stored vertex normal or geometric face unit normal.
    Normal(Axis),
    Group,
    Component,
    /// World-space vertex position or face centroid axis.
    Position(Axis),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Lt,
    Le,
    Eq,
    Ne,
    Ge,
    Gt,
}

impl Comparison {
    fn matches<T: PartialOrd>(self, x: T, value: T) -> bool {
        match self {
            Self::Lt => x < value,
            Self::Le => x <= value,
            Self::Eq => x == value,
            Self::Ne => x != value,
            Self::Ge => x >= value,
            Self::Gt => x > value,
        }
    }

    fn possible(self, [min, max]: [f64; 2], value: f64) -> bool {
        min <= max
            && match self {
                Self::Eq => min <= value && value <= max,
                _ => self.matches(min, value) || self.matches(max, value),
            }
    }
}

/// Geometry is closed. Faces use the world-space centroid by default. For component
/// queries each leaf selects component IDs having a matching live vertex.
/// Boolean operations then combine IDs in the requested domain only.
#[derive(Debug, Clone, PartialEq)]
pub enum Predicate {
    All,
    Aabb {
        min: Point,
        max: Point,
    },
    Sphere {
        center: Point,
        radius: f64,
    },
    /// Explicit triangle intersection for one Aabb or Sphere on the face domain.
    Intersect(Box<Self>),
    Compare(Attribute, Comparison, f64),
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
    Not(Box<Self>),
    Difference(Box<Self>, Box<Self>),
}

#[derive(Default)]
pub(super) struct Pages {
    spatial: Option<Box<[Bounds]>>,
    ranges: HashMap<Attribute, Box<[[f64; 2]]>>,
}

fn xyz(columns: &[Column<f32>; 3], row: u32) -> Result<Point> {
    let [x, y, z] = columns;
    let i = row as usize;
    let point = [x.get(i)?, y.get(i)?, z.get(i)?].map(f64::from);
    if !point.into_iter().all(f64::is_finite) {
        return Err(InvalidValue);
    }
    Ok(point)
}

// Use the same exact dyadic arithmetic as Shape::centroid. Do not form
// 3 * bound, shift + x, or a rounded mean in floating point. In particular
// an offset of one bit can survive cancellation at either end of the range.
fn axis_matches(coords: [f64; 3], shift: f64, op: Comparison, bound: f64) -> bool {
    if shift == 0. && coords[0] == coords[1] && coords[1] == coords[2] {
        return op.matches(coords[0], bound);
    }
    let unit = Unit::common(coords.into_iter().chain([shift, bound]));
    let [a, b, c] = coords.map(|x| unit.length(x));
    let rhs = &Int::Small(3) * &(&unit.length(bound) - &unit.length(shift));
    op.matches(&(&a + &b) + &c, rhs)
}

impl SelectionIndex<'_> {
    /// Heap payload for cached summaries and component labels. Excludes
    /// input pages, hash table overhead and result/scratch masks.
    pub fn index_payload_bytes(&self) -> usize {
        self.pages.spatial.as_deref().map_or(0, size_of_val)
            + self
                .pages
                .ranges
                .values()
                .map(|r| size_of_val(&**r))
                .sum::<usize>()
            + self
                .components
                .get()
                .map_or(0, |v| v.capacity() * size_of::<u32>())
    }

    /// One mask per pending binary operand, one bit per physical row.
    /// Leaf summaries are built on first use while answering that same query.
    pub fn preview(&mut self, predicate: &Predicate) -> Result<FrozenSelection> {
        // A view stamp alone says nothing about which rows are visible.
        // Only explicit IDs from the visibility pass may form a screen set.
        if self.screen.is_some() {
            return Err(InvalidPredicate);
        }
        let rows = self.evaluate(predicate, 0)?;
        Ok(self.freeze(rows.freeze(), Some(predicate.clone())))
    }

    fn evaluate(&mut self, p: &Predicate, depth: usize) -> Result<RowSet> {
        use Predicate::*;
        if depth >= 64 {
            return Err(InvalidPredicate);
        }
        match p {
            All => {
                let mut out = RowSet::new(self.limit);
                for row in self.rows.iter()? {
                    out.insert(self.id(row)?)?;
                }
                Ok(out)
            }
            Aabb { .. } | Sphere { .. } => self.spatial(p, false),
            Intersect(shape) => {
                if self.binding.domain != Domain::Face {
                    return Err(InvalidDomain);
                }
                self.spatial(shape, true)
            }
            Compare(attr, op, value) => {
                if !value.is_finite() {
                    return Err(InvalidPredicate);
                }
                self.attribute(*attr, *op, *value)
            }
            Not(inner) => {
                let right = self.evaluate(inner, depth + 1)?;
                let mut live = self.evaluate(&All, depth)?;
                live.combine(SetOp::Difference, &right)?;
                Ok(live)
            }
            And(a, b) | Or(a, b) | Difference(a, b) => {
                let mut left = self.evaluate(a, depth + 1)?;
                let right = self.evaluate(b, depth + 1)?;
                let op = match p {
                    And(..) => SetOp::Intersection,
                    Or(..) => SetOp::Union,
                    _ => SetOp::Difference,
                };
                left.combine(op, &right)?;
                Ok(left)
            }
        }
    }

    pub(super) fn id(&self, row: u32) -> Result<u32> {
        if self.binding.domain == Domain::Component {
            self.component(row)
        } else {
            Ok(row)
        }
    }

    fn triangle(&self, face: u32) -> Result<[Point; 3]> {
        let Object::Mesh(m) = self.object else {
            return Err(InvalidDomain);
        };
        let [a, b, c] = m.triangle(face)?;
        let positions = &m.columns().positions;
        Ok([xyz(positions, a)?, xyz(positions, b)?, xyz(positions, c)?])
    }

    fn spatial(&mut self, predicate: &Predicate, intersect: bool) -> Result<RowSet> {
        let shape = match *predicate {
            Predicate::Aabb { min, max } => {
                let bounds = Bounds { lo: min, hi: max };
                if !bounds.valid() {
                    return Err(InvalidPredicate);
                }
                Shape::Box(bounds)
            }
            Predicate::Sphere { center, radius }
                if center.iter().all(|x| x.is_finite()) && radius.is_finite() && radius >= 0. =>
            {
                Shape::Sphere(center, radius)
            }
            _ => return Err(InvalidPredicate),
        };
        let shift = match self.object {
            Object::Mesh(m) => m.source_transform().origin_shift(),
            Object::Gaussians(g) => {
                g.origin_shift().ok_or(MissingAttribute)?;
                // Gaussian page bounds are in world space. Each edited axis
                // can have a different residual shift for the final test.
                [0.; 3]
            }
        };
        let mut out = RowSet::new(self.limit);
        let n = (self.limit as usize).div_ceil(PAGE_LEN);
        let mut build = self.pages.spatial.is_none().then(|| Vec::with_capacity(n));
        for page in 0..n {
            if self
                .pages
                .spatial
                .as_ref()
                .is_some_and(|pages| !shape.overlaps(pages[page], shift))
            {
                continue;
            }
            let mut bounds = Bounds::EMPTY;
            for row in self.rows.iter_page(page)? {
                let hit = match self.object {
                    Object::Mesh(_) if self.binding.domain == Domain::Face => {
                        let tri = self.triangle(row)?;
                        if build.is_some() {
                            for p in tri {
                                bounds.add(p);
                            }
                        }
                        if intersect {
                            shape.triangle(tri, shift)
                        } else {
                            shape.centroid(tri, shift)
                        }
                    }
                    Object::Mesh(m) => {
                        let p = xyz(&m.columns().positions, row)?;
                        if build.is_some() {
                            bounds.add(p);
                        }
                        shape.contains(p, shift)
                    }
                    Object::Gaussians(g) => {
                        let (p, offset) = g.world_parts(row)?;
                        if !p.into_iter().all(f64::is_finite) {
                            return Err(InvalidValue);
                        }
                        if build.is_some() {
                            bounds.add(std::array::from_fn(|i| p[i] + offset[i]));
                        }
                        shape.contains(p, offset)
                    }
                };
                if hit {
                    out.insert(self.id(row)?)?;
                }
            }
            if let Some(pages) = &mut build {
                pages.push(bounds);
            }
        }
        if let Some(pages) = build {
            self.pages.spatial = Some(pages.into());
        }
        Ok(out)
    }

    fn attribute(&mut self, attr: Attribute, op: Comparison, value: f64) -> Result<RowSet> {
        // Check support even on an empty domain and inside a negation.
        use Attribute::*;
        match (self.object, self.binding.domain, attr) {
            (_, _, Row)
            | (Object::Mesh(_), Domain::Vertex | Domain::Component | Domain::Face, Position(_))
            | (Object::Gaussians(_), _, Opacity | Scale(_) | ScaleMax | Color(_))
            | (Object::Mesh(_), _, Component)
            | (_, Domain::Face, Normal(_)) => {}
            (Object::Mesh(m), Domain::Face, Group) => {
                if m.columns().face_groups.is_none() {
                    return Err(MissingAttribute);
                }
            }
            (Object::Mesh(m), Domain::Vertex | Domain::Component, Color(_)) => {
                if m.columns().vertex_rgb.is_none() {
                    return Err(MissingAttribute);
                }
            }
            (Object::Mesh(m), Domain::Vertex | Domain::Component, Normal(_)) => {
                if m.columns().vertex_normals.is_none() {
                    return Err(MissingAttribute);
                }
            }
            _ => return Err(InvalidDomain),
        }
        let mut out = RowSet::new(self.limit);
        let n = (self.limit as usize).div_ceil(PAGE_LEN);
        let cached = self.pages.ranges.get(&attr);
        let mut build = cached.is_none().then(|| Vec::with_capacity(n));
        for page in 0..n {
            if cached.is_some_and(|pages| !op.possible(pages[page], value)) {
                continue;
            }
            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for row in self.rows.iter_page(page)? {
                let hit = if let (Object::Mesh(mesh), Position(axis)) = (self.object, attr) {
                    let k = axis as usize;
                    let shift = mesh.source_transform().origin_shift()[k];
                    let coords = if self.binding.domain == Domain::Face {
                        self.triangle(row)?.map(|p| p[k])
                    } else {
                        let x = f64::from(mesh.columns().positions[k].get(row as usize)?);
                        if !x.is_finite() {
                            return Err(InvalidValue);
                        }
                        [x; 3]
                    };
                    // Cache enclosing vertex intervals, never a rounded centroid.
                    // Widen shifted endpoints even for strict or != comparisons.
                    if build.is_some() {
                        for x in coords {
                            lo = lo.min((x + shift).next_down());
                            hi = hi.max((x + shift).next_up());
                        }
                    }
                    axis_matches(coords, shift, op, value)
                } else {
                    let x = self.scalar(attr, row)?;
                    lo = lo.min(x);
                    hi = hi.max(x);
                    op.matches(x, value)
                };
                if hit {
                    out.insert(self.id(row)?)?;
                }
            }
            if let Some(pages) = &mut build {
                pages.push([lo, hi]);
            }
        }
        if let Some(pages) = build {
            self.pages.ranges.insert(attr, pages.into());
        }
        Ok(out)
    }

    fn scalar(&self, attr: Attribute, row: u32) -> Result<f64> {
        use Attribute::*;
        let i = row as usize;
        let x = match (self.object, attr) {
            (_, Row) => self.id(row)? as f64,
            (Object::Gaussians(g), Opacity) => {
                sigmoid(g.columns().opacity_logits.get(i)? as f64).map_err(|_| InvalidValue)?
            }
            (Object::Gaussians(g), Scale(_) | ScaleMax) => {
                let sigma = LogScale::new(xyz(&g.columns().log_scales, row)?)
                    .map_err(|_| InvalidValue)?
                    .to_linear();
                if let Scale(axis) = attr {
                    sigma[axis as usize]
                } else {
                    sigma.into_iter().fold(0., f64::max)
                }
            }
            (Object::Gaussians(g), Color(ch)) => {
                0.5 + SH_C0 * g.columns().sh_dc[ch as usize].get(i)? as f64
            }
            (Object::Mesh(m), Color(ch)) => {
                m.vertex_rgb(row)?.ok_or(MissingAttribute)?[ch as usize] as f64 / 255.
            }
            (Object::Mesh(m), Normal(axis)) => {
                let n = if self.binding.domain == Domain::Face {
                    normal(self.triangle(row)?).ok_or(InvalidValue)?
                } else {
                    m.vertex_normal(row)?
                        .ok_or(MissingAttribute)?
                        .map(f64::from)
                };
                n[axis as usize]
            }
            (Object::Mesh(m), Group) => m
                .columns()
                .face_groups
                .as_ref()
                .ok_or(MissingAttribute)?
                .get(i)? as f64,
            (Object::Mesh(m), Component) => {
                let vertex = if self.binding.domain == Domain::Face {
                    m.triangle(row)?[0]
                } else {
                    row
                };
                self.component(vertex)? as f64
            }
            _ => return Err(InvalidDomain),
        };
        if !x.is_finite() {
            return Err(InvalidValue);
        }
        Ok(x)
    }
}
