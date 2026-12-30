//! Registered triangle bindings in canonical metres. The caller identifies
//! both assets and explicitly declares the maximum permitted shell radius.
//! No registration is inferred. Bindings are immutable, session-local proofs.
mod drive;
mod gate;
pub use drive::{Driver, Follow, follow, follow_checked};
pub use gate::{Attribute, Check, Codec, Coverage, Fixed, Rejection, Report, Status};

use crate::{
    Failure, Gaussians, Mat3, Mesh, Object, Root, StorageError, arap,
    coord::cross3,
    deform::{self, gaussian_pose, sh_rotation},
    expansion::wide::Number as N,
    mesh::frame::length,
    mesh_diagnostics::intersection::{
        Face,
        sampling::proxy::{Index, cross, diff, dot},
    },
    selection::Stamp,
    weight_field::{self, Point, Position},
};
use energon_core::{Handle, PAGE_LEN, transaction::Asset};
use std::array::from_fn;

type Snapshot = Root<Mesh, Gaussians>;
type Result<T> = std::result::Result<T, Error>;
type Exact = [N; 3];
type Triangle = [[f32; 3]; 3];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Registration {
    pub mesh: Handle,
    pub mesh_rev: u64,
    pub gs: Handle,
    pub gs_rev: u64,
    pub max_distance_m: f64,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    FixedSelection(Handle, crate::selection::SelectionError),
    FixedVertex(u32),
    FixedGaussian(u32, Attribute),
    VertexOrientation(u32, deform::Orientation),
    CenterOrientation(u32, deform::Orientation),
    InvalidGaussian(u32, Attribute),
    NewIntersection([u32; 2]),
    Codec(Codec, String),
    Mismatch(Handle, Option<u32>, Attribute),
    Incomplete(Check),
    MissingBinding,
    MissingObject(Handle),
    MissingRow(u32),
    StaleBinding,
    StaleRevision(Handle),
    StaleFace(u32),
    StaleRow(u32),
    Unregistered,
    OutsideShell(u32),
    EmptySurface,
    NonFiniteVertex(u32),
    NonFiniteCenter(u32),
    DegenerateFace(u32),
    InvalidFrame(u32),
    InvalidBarycentric(u32),
    InvalidOffset(u32),
    InvalidRigid,
    Fold(u32),
    InvalidGradient(u32),
    PrecisionLoss(u32),
    Field(deform::Error),
    Arap(arap::Error),
    Pose(gaussian_pose::BatchError),
    Appearance(sh_rotation::Error),
    Storage(StorageError),
    Transaction(Failure),
}

impl From<StorageError> for Error {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}
impl From<Failure> for Error {
    fn from(e: Failure) -> Self {
        Self::Transaction(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attachment {
    pub row: u32,
    pub face: u32,
    pub vertices: [u32; 3],
    pub barycentric: Point,
    /// Right-handed orthonormal columns (t,b,n) in mesh coordinates.
    pub frame: Mat3,
    /// Components along (t,b,n). The last is the signed shell height.
    pub offset_m: Point,
    /// Low part of the same components. A distant origin can otherwise
    /// erase an entire Gaussian coordinate while rounding the height.
    pub offset_tail_m: Point,
}

#[derive(Debug)]
pub struct ProxyBinding {
    version: u64,
    session: u64,
    registration: Registration,
    mesh_stamp: Stamp,
    gs_stamp: Stamp,
    vertices: usize,
    faces: usize,
    rows: Vec<Attachment>,
    max_error_m: f64,
    diagonal_squared: N,
}

fn finite(p: Point) -> bool {
    p.into_iter().all(f64::is_finite)
}
fn sub(x: Point, y: Point) -> Point {
    from_fn(|i| x[i] - y[i])
}
fn scale(p: Point, f: f64) -> Point {
    p.map(|x| x * f)
}
fn unit(p: Point) -> Point {
    scale(p, length(p).recip())
}

struct Basis {
    edges: [Exact; 2],
    normal: Exact,
    q: N,
    frame: Mat3,
}

impl Basis {
    fn new(face: u32, tri: Triangle) -> Result<Self> {
        let [a, b, c] = tri.map(|v| v.map(|x| N::new(f64::from(x))));
        let (u, v) = (diff(&b, &a), diff(&c, &a));
        let normal = cross(&u, &v);
        let q = dot(&normal, &normal);
        // Compare to every edge, including ties for the longest. 10^16
        // is exactly representable. No square root enters the aspect test.
        let scaled = q.mul(&N::new(1e16));
        for edge in [&u, &v, &diff(&b, &c)] {
            let squared = dot(edge, edge);
            if !scaled.clone().sub(&squared.mul(&squared)).sign().is_gt() {
                return Err(Error::DegenerateFace(face));
            }
        }
        let t = unit(rounded(u.clone()));
        let b = unit(cross3(rounded(normal.clone()), t));
        let frame = Mat3::from_cols([t, b, cross3(t, b)]);
        if !valid(frame) {
            return Err(Error::InvalidFrame(face));
        }
        Ok(Self {
            edges: [u, v],
            normal,
            q,
            frame,
        })
    }
}

fn valid(r: Mat3) -> bool {
    r.is_finite() && r.is_orthogonal(1e-12) && r.determinant() > 0.
}

fn triangle(mesh: &Mesh, face: u32) -> Result<([u32; 3], Triangle)> {
    let ids = mesh.triangle(face)?;
    let points = crate::try_three(ids, |id| mesh.position(id))?;
    Ok((ids, points))
}

impl Registration {
    fn resolve(self, root: &Snapshot) -> Result<(&Mesh, &Gaussians)> {
        let state = root.state();
        let get = |id, rev| {
            let obj = state
                .objects()
                .get(id)
                .map_err(|_| Error::MissingObject(id))?;
            if state.metadata(id).map(|m| m.rev) != Some(rev) {
                return Err(Error::StaleRevision(id));
            }
            Ok(obj)
        };
        let Object::Mesh(mesh) = get(self.mesh, self.mesh_rev)? else {
            return Err(Error::MissingObject(self.mesh));
        };
        let Object::Gaussians(gs) = get(self.gs, self.gs_rev)? else {
            return Err(Error::MissingObject(self.gs));
        };
        if !self.max_distance_m.is_finite()
            || self.max_distance_m < 0.
            || gs.origin_shift().is_none_or(|x| !finite(x))
            || !finite(mesh.source_transform().origin_shift())
        {
            return Err(Error::Unregistered);
        }
        mesh.verify_pages()?;
        gs.verify_pages()?;
        Ok((mesh, gs))
    }
}

#[derive(Clone, Copy)]
struct Origins {
    mesh: Point,
    gs: Point,
}
impl Origins {
    fn new(mesh: &Mesh, gs: &Gaussians) -> Result<Self> {
        Ok(Self {
            mesh: mesh.source_transform().origin_shift(),
            gs: gs.origin_shift().ok_or(Error::Unregistered)?,
        })
    }

    fn registered(self, p: Point) -> Exact {
        Position::registered(p, self.gs, self.mesh).coordinates()
    }
    fn local(self, p: Exact) -> Exact {
        from_fn(|i| {
            p[i].clone()
                .add(&N::new(self.mesh[i]).sub(&N::new(self.gs[i])))
        })
    }
}

fn rounded(p: Exact) -> Point {
    p.map(|x| x.ratio(&N::new(1.)))
}

// Compare squared lengths before converting the residual to report metres.
// Both points may be in a frame whose origin dwarfs the entire scene.
fn measured_error(x: Exact, stored: Point, diagonal_squared: &N) -> Option<f64> {
    if !finite(stored) {
        return None;
    }
    let residual = diff(&x, &stored.map(N::new));
    if dot(&residual, &residual)
        .mul(&N::new(100_000_000.))
        .sub(diagonal_squared)
        .sign()
        .is_gt()
    {
        return None;
    }
    Some(length(rounded(residual)))
}

fn anchor(tri: Triangle, w: Point) -> Exact {
    from_fn(|i| {
        (0..3).fold(N::new(0.), |s, j| {
            s.add(&N::new(f64::from(tri[j][i])).mul(&N::new(w[j])))
        })
    })
}

fn reconstruct(row: &Attachment, tri: Triangle, origins: Origins) -> Exact {
    let a = anchor(tri, row.barycentric);
    origins.local(from_fn(|i| {
        (0..3).fold(a[i].clone(), |sum, j| {
            let component = N::new(row.offset_m[j]).add(&N::new(row.offset_tail_m[j]));
            sum.add(&N::new(row.frame.at(i, j)).mul(&component))
        })
    }))
}

// Read each centre page once, including the final partial page. Inactive
// tombstones retain stable IDs and have no binding.
fn centers(gs: &Gaussians, mut visit: impl FnMut(u32, Point) -> Result<()>) -> Result<()> {
    let columns = &gs.columns().centers;
    let n = columns[0].len();
    for start in (0..n).step_by(PAGE_LEN) {
        let mut page: [Vec<f32>; 3] = from_fn(|_| vec![0.; PAGE_LEN.min(n - start)]);
        for (c, v) in columns.iter().zip(&mut page) {
            c.read(start, v)?;
        }
        for row in gs.active().iter_page(start / PAGE_LEN)? {
            let p = from_fn(|i| f64::from(page[i][row as usize - start]));
            if !finite(p) {
                return Err(Error::NonFiniteCenter(row));
            }
            visit(row, p)?;
        }
    }
    Ok(())
}

/// Find the nearest point on the closed active surface. Physical face ID
/// breaks exact ties. A bad active face invalidates the entire registration.
pub fn bind(root: &Snapshot, registration: Registration) -> Result<ProxyBinding> {
    let (mesh, gs) = registration.resolve(root)?;
    let origins = Origins::new(mesh, gs)?;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for v in mesh.vertices().iter()? {
        let point = mesh.position(v)?.map(f64::from);
        lo = from_fn(|i| lo[i].min(point[i]));
        hi = from_fn(|i| hi[i].max(point[i]));
        if !finite(point) {
            return Err(Error::NonFiniteVertex(v));
        }
    }
    let mut faces = Vec::with_capacity(mesh.faces().count()?);
    let mut source = vec![None; mesh.columns().corner_vertices.len() / 3];
    for id in mesh.faces().iter()? {
        let (ids, tri) = triangle(mesh, id)?;
        let frame = Basis::new(id, tri)?.frame;
        faces.push(Face::new(id, ids, tri).ok_or(Error::DegenerateFace(id))?);
        source[id as usize] = Some((ids, tri, frame));
    }
    if faces.is_empty() {
        return Err(Error::EmptySurface);
    }
    let extent = diff(&hi.map(N::new), &lo.map(N::new));
    let diagonal_squared = dot(&extent, &extent);
    let index = Index::new(faces);
    let mut rows = Vec::with_capacity(gs.active_count()?);
    let mut max_error_m = 0f64;
    centers(gs, |row, p| {
        let q = origins.registered(p);
        let hit = index.nearest(&q).ok_or(Error::EmptySurface)?;
        if !hit.within(registration.max_distance_m) {
            return Err(Error::OutsideShell(row));
        }
        let face = hit.face;
        let (vertices, tri, frame) = source[face as usize].ok_or(Error::StaleFace(face))?;
        let barycentric = hit.barycentric();
        let a = anchor(tri, barycentric);
        let delta: Exact = from_fn(|i| q[i].clone().sub(&a[i]));
        let local: Exact = from_fn(|i| {
            (0..3).fold(N::new(0.), |s, j| {
                s.add(&delta[j].mul(&N::new(frame.at(j, i))))
            })
        });
        let offset_m = from_fn(|i| local[i].ratio(&N::new(1.)));
        if !finite(offset_m) {
            return Err(Error::InvalidOffset(row));
        }
        let attachment = Attachment {
            row,
            face,
            vertices,
            barycentric,
            frame,
            offset_m,
            offset_tail_m: from_fn(|i| {
                local[i]
                    .clone()
                    .sub(&N::new(offset_m[i]))
                    .ratio(&N::new(1.))
            }),
        };
        let error = measured_error(reconstruct(&attachment, tri, origins), p, &diagonal_squared)
            .ok_or(Error::PrecisionLoss(row))?;
        max_error_m = max_error_m.max(error);
        rows.push(attachment);
        Ok(())
    })?;
    if rows.is_empty() {
        return Err(Error::MissingBinding);
    }
    Ok(ProxyBinding {
        version: Stamp::new().revisions().0,
        session: root.session_id(),
        registration,
        mesh_stamp: mesh.stamp,
        gs_stamp: gs.stamp,
        vertices: mesh.vertices().count()?,
        faces: mesh.faces().count()?,
        rows,
        max_error_m,
        diagonal_squared,
    })
}

impl ProxyBinding {
    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn registration(&self) -> Registration {
        self.registration
    }
    pub fn rows(&self) -> &[Attachment] {
        &self.rows
    }
    pub fn max_reconstruction_error_m(&self) -> f64 {
        self.max_error_m
    }

    fn resolve<'a>(&self, root: &'a Snapshot, version: u64) -> Result<(&'a Mesh, &'a Gaussians)> {
        if self.version != version || self.session != root.session_id() {
            return Err(Error::StaleBinding);
        }
        let (mesh, gs) = self.registration.resolve(root)?;
        if mesh.stamp != self.mesh_stamp || gs.stamp != self.gs_stamp {
            return Err(Error::StaleBinding);
        }
        Ok((mesh, gs))
    }

    /// Check externally supplied rows against the immutable nearest-site
    /// certificate. No tolerance permits changed weights or a different tie.
    pub fn check(&self, root: &Snapshot, version: u64, rows: &[Attachment]) -> Result<()> {
        self.resolve(root, version)?;
        for (i, expected) in self.rows.iter().enumerate() {
            let id = expected.row;
            let row = rows.get(i).ok_or(Error::MissingRow(id))?;
            if row.row != id {
                return Err(if rows.len() < self.rows.len() {
                    Error::MissingRow(id)
                } else {
                    Error::StaleRow(row.row)
                });
            }
            if row.face != expected.face || row.vertices != expected.vertices {
                return Err(Error::StaleFace(row.face));
            }
            if row.barycentric != expected.barycentric {
                return Err(Error::InvalidBarycentric(id));
            }
            if row.frame != expected.frame {
                return Err(Error::InvalidFrame(row.face));
            }
            if row.offset_m != expected.offset_m || row.offset_tail_m != expected.offset_tail_m {
                return Err(Error::InvalidOffset(id));
            }
        }
        if let Some(extra) = rows.get(self.rows.len()) {
            return Err(Error::StaleRow(extra.row));
        }
        Ok(())
    }

    /// Reconstruct in the Gaussian asset's local metre frame, in rows() order.
    pub fn reconstruct(&self, root: &Snapshot, version: u64) -> Result<Vec<Point>> {
        let (mesh, gs) = self.resolve(root, version)?;
        let origins = Origins::new(mesh, gs)?;
        self.rows
            .iter()
            .map(|r| Ok(rounded(reconstruct(r, triangle(mesh, r.face)?.1, origins))))
            .collect()
    }
}
