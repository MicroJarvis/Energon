//! Append-only caps. The input mesh remains the source of every corner.
//! Geometry determines order, physical rows only identify adjacency and provenance.
mod attributes;
mod boundary;
mod triangulate;

use super::{BTreeMap, BTreeSet, Fault, Mesh, UnionFind};
use crate::mesh_diagnostics::{
    intersection::{Face, Tree as Index, side},
    volume,
};
use attributes::Chart;
use boundary::{Loop, Surface};
use energon_core::{ActiveRows, Column, StorageError};
use std::sync::Arc;

const LIMIT: usize = 256;
type Point = [f32; 3];
type Tri = [u32; 3];

pub enum FillScope {
    /// Enumerate the current boundaries without authorizing a write.
    List,
    Vertices(BTreeSet<u32>),
    /// Every boundary half-edge must belong to a selected face.
    Faces(BTreeSet<u32>),
    Id(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FillStatus {
    Preserved,
    Unrepaired(&'static str),
    Closed {
        first_face: u32,
        /// One physical input corner per new corner in output face order.
        corner_sources: Vec<Tri>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Boundary {
    pub id: String,
    pub edges: usize,
    /// Bit patterns of componentwise min and max in normalized local coordinates.
    pub bounds: [[u32; 3]; 2],
    pub status: FillStatus,
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct FillReport {
    pub boundaries: Vec<Boundary>,
    pub added_faces: usize,
}

fn next(c: u32) -> u32 {
    c / 3 * 3 + (c % 3 + 1) % 3
}

fn read<T: energon_core::Scalar>(col: &Column<T>) -> Result<Vec<T>, StorageError> {
    col.values().collect()
}

fn canonical(x: f32) -> f32 {
    if x == 0. { 0. } else { x }
}

struct Space {
    input: Index,
    added: Vec<Face>,
}

impl Space {
    fn blocked(&self, face: &Face) -> bool {
        self.input.hits(face) || self.added.iter().any(|other| face.hits(other))
    }
}

pub fn fill_holes(mesh: &Mesh, scope: FillScope) -> Result<(Option<Mesh>, FillReport), Fault> {
    let surface = Surface::read(mesh)?;
    let loops = surface.boundaries(&scope);
    if let FillScope::Id(ref id) = scope
        && loops.iter().filter(|l| &l.record.id == id).count() != 1
    {
        return Err(Fault::InvalidPlan);
    }
    let mut report = FillReport::default();
    let mut patches = Vec::new();
    let mut geometry = None;
    let mut charts = Vec::new();
    let mut seen = BTreeSet::new();
    let mut ambiguous = BTreeSet::new();
    for l in &loops {
        if !seen.insert(&l.record.id) {
            ambiguous.insert(l.record.id.clone());
        }
    }
    let base = mesh.columns.corner_vertices.len() / 3;
    for mut l in loops {
        if l.selected {
            let failure = if ambiguous.contains(&l.record.id) {
                Some("ambiguous_boundary")
            } else if let Some(reason) = l.issue {
                Some(reason)
            } else if let Some(reason) = surface.check_fans(mesh, &l)? {
                Some(reason)
            } else {
                if geometry.is_none() {
                    geometry = Some(triangulate::Geometry::new(&surface, mesh)?);
                    for set in &mesh.columns.uv_sets {
                        charts.push(Chart::new(mesh, &surface, set)?);
                    }
                }
                let geometry = geometry.as_mut().ok_or(Fault::InvalidPlan)?;
                match triangulate::cap(mesh, &surface, &l, geometry, &mut charts)? {
                    Err(reason) => Some(reason),
                    Ok(corners) => {
                        let first = base + patches.len();
                        if first + corners.len() > u32::MAX as usize / 3 {
                            return Err(Fault::ResourceLimit);
                        }
                        patches.extend_from_slice(&corners);
                        l.record.status = FillStatus::Closed {
                            first_face: first as u32,
                            corner_sources: corners,
                        };
                        None
                    }
                }
            };
            if let Some(reason) = failure {
                l.record.status = FillStatus::Unrepaired(reason);
            }
        }
        report.boundaries.push(l.record);
    }
    report.added_faces = patches.len();
    if patches.is_empty() {
        return Ok((None, report));
    }
    Ok((Some(append(mesh, &patches)?), report))
}

fn append(mesh: &Mesh, patches: &[Tri]) -> Result<Mesh, StorageError> {
    let mut out = mesh.clone();
    let base = mesh.columns.corner_vertices.len() / 3;
    let mut active = ActiveRows::new((base + patches.len()) as u32);
    for row in 0..base as u32 {
        if !mesh.faces.is_active(row)? {
            active.delete(row)?;
        }
    }
    out.faces = active;
    let obj = &mut Arc::make_mut(&mut out.source).obj;
    for &sources in patches {
        for col in [
            &mut out.columns.face_materials,
            &mut out.columns.face_groups,
        ]
        .into_iter()
        .flatten()
        {
            col.extend_from_slice(&[col.get((sources[0] / 3) as usize)?])?;
        }
        for col in [&mut out.marked, &mut out.repair_marked]
            .into_iter()
            .flatten()
        {
            col.extend_from_slice(&[0])?;
        }
        for c in sources {
            out.columns
                .corner_vertices
                .extend_from_slice(&[mesh.corner_vertex(c)?])?;
            for col in out
                .columns
                .uv_sets
                .iter_mut()
                .flatten()
                .chain(out.columns.corner_normals.iter_mut().flatten())
            {
                col.extend_from_slice(&[canonical(col.get(c as usize)?)])?;
            }
            if let Some(obj) = obj {
                for ids in obj.corner_columns_mut() {
                    ids.extend_from_slice(&[ids.get(c as usize)?])?;
                }
            }
        }
    }
    out.stamp.topology_changed();
    out.record_edit(mesh, Vec::new(), [], [], [])?;
    Ok(out)
}
