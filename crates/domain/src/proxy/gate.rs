//! Closed coverage requirements, constructed only from a certified binding.
//! Each counter is advanced after checking the corresponding physical row.
#[cfg(test)]
pub(super) mod tests;

use super::*;
use crate::{
    Gaussians, Mesh, QuaternionWxyz, SourceTransform,
    mesh_diagnostics::intersection::Tree,
    selection::{Domain, FrozenSelection, SelectionIndex},
};

#[derive(Default, Clone, Copy)]
pub struct Fixed<'a> {
    pub vertices: Option<&'a FrozenSelection>,
    pub gaussians: Option<&'a FrozenSelection>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Attribute {
    Layout,
    Frame,
    Position,
    Triangle,
    Scale,
    Rotation,
    Covariance,
    Opacity,
    Sh,
    Normal,
    Color,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Codec {
    MeshPly,
    MeshObj,
    GaussianPly,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Check {
    Registration,
    DriverVertices,
    FixedVertices,
    FaceOrientationAndGradient,
    NewIntersections,
    CenterTransport,
    Appearance,
    FixedAndPositiveDefinite,
    MeshReadbackVertices,
    MeshReadbackFaces,
    GaussianReadback,
    Publication,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Status {
    Checked,
    Skipped,
    Indeterminate,
    Failed,
}

#[derive(Debug)]
pub struct Coverage {
    pub check: Check,
    pub required: usize,
    pub checked: usize,
    pub status: Status,
    pub elapsed: std::time::Duration,
}

#[derive(Debug)]
pub struct Report {
    pub registration: Option<Registration>,
    pub version: u64,
    pub coverage: [Coverage; 12],
    pub fixed_vertices: usize,
    pub fixed_gaussians: usize,
    pub retained_intersections: usize,
}

#[derive(Debug)]
pub struct Rejection {
    pub cause: Error,
    pub report: Report,
}

impl Report {
    pub(super) fn new(b: Option<&ProxyBinding>, version: u64) -> Self {
        use Check::*;
        let (v, f, g) = b.map_or((0, 0, 0), |b| (b.vertices, b.faces, b.rows.len()));
        let coverage = [
            (Registration, 1),
            (DriverVertices, v),
            (FixedVertices, v),
            (FaceOrientationAndGradient, f),
            (NewIntersections, f),
            (CenterTransport, g),
            (Appearance, g),
            (FixedAndPositiveDefinite, g),
            (MeshReadbackVertices, v),
            (MeshReadbackFaces, f),
            (GaussianReadback, g),
            (Publication, 1),
        ]
        .map(|(check, required)| Coverage {
            check,
            required,
            checked: 0,
            status: Status::Skipped,
            elapsed: std::time::Duration::ZERO,
        });
        Self {
            registration: b.map(ProxyBinding::registration),
            version,
            coverage,
            fixed_vertices: 0,
            fixed_gaussians: 0,
            retained_intersections: 0,
        }
    }

    pub(super) fn run<T>(
        &mut self,
        check: Check,
        test: impl FnOnce(&mut usize) -> Result<T>,
    ) -> Result<T> {
        let c = self
            .coverage
            .iter_mut()
            .find(|c| c.check == check)
            .ok_or(Error::Incomplete(check))?;
        let start = std::time::Instant::now();
        let result = test(&mut c.checked);
        c.elapsed = start.elapsed();
        c.status = match &result {
            Ok(_) if c.required != 0 && c.checked == c.required => Status::Checked,
            Ok(_) => {
                c.status = Status::Indeterminate;
                return Err(Error::Incomplete(check));
            }
            Err(
                Error::Storage(_)
                | Error::Incomplete(_)
                | Error::Appearance(sh_rotation::Error::Polar(
                    _,
                    sh_rotation::PolarError::Unresolved | sh_rotation::PolarError::IllConditioned,
                ))
                | Error::Appearance(sh_rotation::Error::Storage(_))
                | Error::Transaction(Failure {
                    fault: crate::Fault::Storage(_),
                    ..
                })
                | Error::InvalidFrame(_)
                | Error::Pose(gaussian_pose::BatchError {
                    cause: gaussian_pose::Error::IllConditioned | gaussian_pose::Error::Storage(_),
                    ..
                }),
            ) => Status::Indeterminate,
            Err(_) => Status::Failed,
        };
        result
    }

    pub(super) fn require_complete(&mut self) -> Result<()> {
        for item in &mut self.coverage {
            if item.check != Check::Publication
                && (item.status != Status::Checked
                    || item.required == 0
                    || item.checked != item.required)
            {
                if item.status == Status::Checked {
                    item.status = Status::Indeterminate;
                }
                return Err(Error::Incomplete(item.check));
            }
        }
        Ok(())
    }
}

pub(super) struct Masks {
    pub vertices: Vec<bool>,
    pub gs: Vec<bool>,
}

impl Masks {
    pub fn new(
        root: &Snapshot,
        reg: Registration,
        mesh: &Mesh,
        gs: &Gaussians,
        fixed: Fixed<'_>,
    ) -> Result<Self> {
        let mask = |selection: Option<&FrozenSelection>, object, domain, len| {
            let mut bits = vec![false; len];
            if let Some(s) = selection {
                let members = SelectionIndex::at(root, object, domain)
                    .and_then(|index| index.validate(s))
                    .map_err(|e| Error::FixedSelection(object, e))?;
                for id in members.iter() {
                    bits[id as usize] = true;
                }
            }
            Ok::<_, Error>(bits)
        };
        Ok(Self {
            vertices: mask(
                fixed.vertices,
                reg.mesh,
                Domain::Vertex,
                mesh.columns().positions[0].len(),
            )?,
            gs: mask(
                fixed.gaussians,
                reg.gs,
                Domain::Gaussian,
                gs.columns().centers[0].len(),
            )?,
        })
    }
}

// It suffices to look up exactly the pairs in the new surface. A pair
// absent there cannot be new. No quadratic list of old witnesses is needed.
pub(super) fn intersections(mesh: &Mesh, target: &Mesh, count: &mut usize) -> Result<usize> {
    let mut old: Vec<_> = (0..mesh.columns().corner_vertices.len() / 3)
        .map(|_| None)
        .collect();
    let mut next = Vec::new();
    for face in mesh.faces().iter()? {
        let (ids, before) = triangle(mesh, face)?;
        let after = triangle(target, face)?.1;
        old[face as usize] = Some(Face::new(face, ids, before).ok_or(Error::DegenerateFace(face))?);
        next.push(Face::new(face, ids, after).ok_or(Error::DegenerateFace(face))?);
    }
    let n = next.len();
    let mut result = Ok(0);
    Tree::new(next).visit_pairs(|a, b| {
        if let (Some(x), Some(y)) = (&old[a as usize], &old[b as usize]) {
            if x.hits(y) {
                if let Ok(hits) = &mut result {
                    *hits += 1;
                }
                return true;
            }
            result = Err(Error::NewIntersection([a.min(b), a.max(b)]));
        } else {
            result = Err(Error::Incomplete(Check::NewIntersections));
        }
        false
    });
    if result.is_ok() {
        *count = n;
    }
    result
}

// Sylvester's criterion on the actual binary64 covariance. A positive
// mathematical scale vector alone does not certify its rounded Gram matrix.
fn positive(c: Mat3) -> bool {
    if !c.is_finite() || c != c.transpose() || c.at(0, 0) <= 0. {
        return false;
    }
    let [x, y, z] = c.cols.map(|v| v.map(N::new));
    let minor = cross(&x, &y);
    minor[2].sign().is_gt() && dot(&minor, &z).sign().is_gt()
}

// Read whole column pages, including sparse physical rows. Decoded PLY
// columns are dense and must advance separately across tombstones.
const WIDTH: usize = 14 + crate::SH3_REST_TOTAL_RGB;
type Row = [f32; WIDTH];
struct Rows<'a> {
    source: &'a Gaussians,
    start: usize,
    page: Vec<Row>,
}
impl<'a> Rows<'a> {
    fn new(source: &'a Gaussians) -> Self {
        Self {
            source,
            start: 0,
            page: Vec::new(),
        }
    }
    fn get(&mut self, id: u32) -> Result<&Row> {
        let i = id as usize;
        if i < self.start || i >= self.start + self.page.len() {
            self.start = i / PAGE_LEN * PAGE_LEN;
            let c = self.source.columns();
            if i >= c.opacity_logits.len() {
                return Err(Error::MissingRow(id));
            }
            let len = PAGE_LEN.min(c.opacity_logits.len() - self.start);
            self.page.resize(len, [0.; WIDTH]);
            let mut data = vec![0.; len];
            for (j, col) in c
                .centers
                .iter()
                .chain(&c.log_scales)
                .chain(&c.rotations_wxyz)
                .chain([&c.opacity_logits])
                .chain(&c.sh_dc)
                .chain(&c.sh_rest)
                .enumerate()
            {
                col.read(self.start, &mut data)?;
                for (row, x) in self.page.iter_mut().zip(&data) {
                    row[j] = *x;
                }
            }
        }
        Ok(&self.page[i - self.start])
    }
}

fn attribute(i: usize) -> Attribute {
    match i {
        0..3 => Attribute::Position,
        3..6 => Attribute::Scale,
        6..10 => Attribute::Rotation,
        10 => Attribute::Opacity,
        _ => Attribute::Sh,
    }
}

fn rotation(row: &Row) -> [f32; 4] {
    from_fn(|i| row[i + 6])
}

fn validate(id: u32, row: &Row) -> Result<()> {
    let bad = |a| Error::InvalidGaussian(id, a);
    if let Some(i) = row.iter().position(|x| !x.is_finite()) {
        return Err(bad(attribute(i)));
    }
    let log = from_fn::<_, 3, _>(|i| row[i + 3]);
    if log.iter().any(|x| {
        let s = x.exp();
        s <= 0. || !s.is_finite()
    }) {
        return Err(bad(Attribute::Scale));
    }
    let q = rotation(row).map(f64::from);
    if (q.iter().map(|x| x * x).sum::<f64>() - 1.).abs() > 2. * f64::from(f32::EPSILON) {
        return Err(bad(Attribute::Rotation));
    }
    let r = QuaternionWxyz::from_raw(q)
        .map_err(|_| bad(Attribute::Rotation))?
        .to_rotation_matrix();
    if !valid(r) {
        return Err(bad(Attribute::Rotation));
    }
    let rs = r.mul_mat(&Mat3::from_diagonal(log.map(|x| f64::from(x).exp())));
    if !positive(rs.mul_mat(&rs.transpose())) {
        return Err(bad(Attribute::Covariance));
    }
    Ok(())
}

fn difference(x: &Row, y: &Row) -> Option<Attribute> {
    x.iter()
        .zip(y)
        .position(|(a, b)| a.to_bits() != b.to_bits())
        .map(attribute)
}

pub(super) fn draft(
    gs: &Gaussians,
    next: &Gaussians,
    masks: &Masks,
    count: &mut usize,
) -> Result<()> {
    let mut old = Rows::new(gs);
    let mut new = Rows::new(next);
    for id in gs.active().iter()? {
        let row = new.get(id)?;
        validate(id, row)?;
        if masks.gs[id as usize]
            && let Some(attr) = difference(old.get(id)?, row)
        {
            return Err(Error::FixedGaussian(id, attr));
        }
        *count += 1;
    }
    Ok(())
}

pub(super) fn mesh_readback(report: &mut Report, id: Handle, mesh: &Mesh) -> Result<()> {
    let mismatch = |row, attr| Error::Mismatch(id, row, attr);
    let (live, remap) = report.run(Check::MeshReadbackVertices, |count| {
        let tx = mesh.source_transform();
        let live = if mesh.source.obj.is_some() {
            crate::write_mesh_obj_bytes(mesh)
                .and_then(|bytes| crate::read_mesh_obj_bytes(&bytes, tx))
                .map_err(|e| Error::Codec(Codec::MeshObj, e.to_string()))?
        } else {
            crate::write_mesh_ply_bytes(mesh)
                .and_then(|bytes| crate::read_mesh_ply_bytes(&bytes, tx))
                .map_err(|e| Error::Codec(Codec::MeshPly, e.to_string()))?
        };
        if tx != live.source_transform() {
            return Err(mismatch(None, Attribute::Frame));
        }
        if mesh.vertices().count()? != live.vertices().count()?
            || mesh.faces().count()? != live.faces().count()?
        {
            return Err(mismatch(None, Attribute::Layout));
        }
        let mut remap = vec![u32::MAX; mesh.columns().positions[0].len()];
        for (a, b) in mesh.vertices().iter()?.zip(live.vertices().iter()?) {
            remap[a as usize] = b;
            if mesh.position(a)? != live.position(b)? {
                return Err(mismatch(Some(a), Attribute::Position));
            }
            if mesh.vertex_normal(a)? != live.vertex_normal(b)? {
                return Err(mismatch(Some(a), Attribute::Normal));
            }
            if mesh.vertex_rgb(a)? != live.vertex_rgb(b)? {
                return Err(mismatch(Some(a), Attribute::Color));
            }
            *count += 1;
        }
        Ok((live, remap))
    })?;
    // Same frame, exact same f32 vertices and ordered triangles. This
    // transfers the full orientation, gradient and R4 proofs without
    // approximating or re-sampling any decoded face.
    report.run(Check::MeshReadbackFaces, |count| {
        for (a, b) in mesh.faces().iter()?.zip(live.faces().iter()?) {
            if mesh.triangle(a)?.map(|i| remap[i as usize]) != live.triangle(b)? {
                return Err(mismatch(Some(a), Attribute::Triangle));
            }
            *count += 1;
        }
        Ok(())
    })
}

pub(super) fn gaussian_readback(
    id: Handle,
    gs: &Gaussians,
    masks: &Masks,
    count: &mut usize,
) -> Result<()> {
    let mismatch = |row, attr| Error::Mismatch(id, row, attr);
    let codec = |e: crate::ContractError| Error::Codec(Codec::GaussianPly, e.to_string());
    let identity = SourceTransform::identity();
    let tx = gs
        .import
        .as_ref()
        .and_then(|s| s.transform.as_ref())
        .unwrap_or(&identity);
    let policy = crate::PlyShPolicy::CompleteSh0ToSh3;
    let bytes = crate::write_gaussian_ply_bytes(
        gs,
        tx,
        &crate::GaussianPlyExportOptions::default().with_sh_policy(policy),
    )
    .map_err(codec)?;
    #[cfg(test)]
    let bytes = tests::inject_bytes(bytes);
    let doc = crate::read_gaussian_ply_bytes(
        &bytes,
        &crate::GaussianPlyImportOptions::default().with_sh_policy(policy),
    )
    .map_err(codec)?;
    drop(bytes);
    if doc.source_transform() != Some(tx) || doc.gaussians.origin_shift() != gs.origin_shift() {
        return Err(mismatch(None, Attribute::Frame));
    }
    let live = &doc.gaussians;
    if gs.sh_degree() != live.sh_degree() || gs.active_count()? != live.active_count()? {
        return Err(mismatch(None, Attribute::Layout));
    }
    let mut old = Rows::new(gs);
    let mut new = Rows::new(live);
    for (a, b) in gs.active().iter()?.zip(live.active().iter()?) {
        let row = new.get(b)?;
        validate(a, row)?;
        let mut expected = *old.get(a)?;
        // C4 normalizes and canonicalizes wxyz at both file boundaries.
        // Only accept the deterministic result of those two roundings.
        // Fixed rows do not get even that allowance.
        if !masks.gs[a as usize] && rotation(&expected) != rotation(row) {
            for _ in 0..2 {
                let q =
                    QuaternionWxyz::from_raw(rotation(&expected).map(f64::from)).map_err(codec)?;
                expected[6..10].copy_from_slice(&q.as_array().map(|x| x as f32));
            }
        }
        if let Some(attr) = difference(&expected, row) {
            return Err(mismatch(Some(a), attr));
        }
        *count += 1;
    }
    Ok(())
}
