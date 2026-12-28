//! Attribute-constrained QEM over stable physical rows. Work on a private
//! scratch mesh until the requested face count is met. An unreachable
//! exact target returns a diagnostic only, never a partial replacement.
mod attributes;
mod quadric;
mod topology;

use super::Mesh;
use crate::{
    Fault,
    mesh_diagnostics::intersection::{EditTree, Face},
    selection::FrozenSelection,
};
use attributes::{Attributes, rows};

use quadric::{Quadric, dot, normal};
use topology::slot;

type Tri = [u32; 3];
type Edge = [u32; 2];
type Point = [f32; 3];

/// Distinct input edges per reason. Categories may overlap.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Locks {
    pub total: usize,
    pub vertices: usize,
    pub boundary: usize,
    pub marked: usize,
    pub material: usize,
    pub group: usize,
    pub uv: Vec<usize>,
    pub normal: usize,
    pub topology: usize,
    pub invalid_vertices: usize,
    pub selection: usize,
}

/// Rejected trials per pass. Degenerate also includes input obstacles.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Blockers {
    pub link: usize,
    pub flip: usize,
    pub degenerate: usize,
    pub intersection: usize,
    pub attributes: usize,
    pub parity: bool,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    pub input_faces: usize,
    pub target: usize,
    /// Last count attained by this conservative run, not a global minimum.
    pub reachable_faces: usize,
    pub locks: Locks,
    pub blocked: Blockers,
    /// Sparse physical source map. Other active rows map to themselves.
    /// Surviving faces retain corner order. Rejections publish no mapping.
    pub removed_faces: Vec<u32>,
    /// [removed source vertex, final surviving vertex].
    pub merged: Vec<Edge>,
}
impl Report {
    pub fn conflict(&self) -> bool {
        self.reachable_faces > self.target
    }
    pub fn changed(&self) -> usize {
        self.merged.len()
    }
}

struct Work {
    pos: Vec<Point>,
    tri: Vec<Tri>,
    star: Vec<Vec<u32>>,
    locked: Vec<bool>,
    // Immutable input ranks order arithmetic and ties. Rows only address storage.
    rank: Vec<u32>,
    entry: Vec<quadric::Vector>,
    q: Vec<Quadric>,
    attrs: Attributes,
    tree: EditTree,
    min_cross: f64,
}

fn first(t: Tri) -> usize {
    if t[1] < t[0] && t[1] < t[2] {
        1
    } else if t[2] < t[0] {
        2
    } else {
        0
    }
}
fn canonical(mut t: Tri, rank: &[u32]) -> Tri {
    let i = first(t.map(|v| rank[v as usize]));
    t.rotate_left(i);
    t
}

impl Work {
    fn load(mesh: &Mesh, live: &[u32], report: &mut Report) -> Result<Self, Fault> {
        let pos = rows(&mesh.columns.positions)?;
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for v in mesh.vertices.iter()? {
            let p = pos[v as usize];
            if !p.iter().all(|x| x.is_finite()) {
                return Err(Fault::InvalidField);
            }
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        let diagonal = quadric::diff(hi, lo);
        let mut tri = vec![[0; 3]; mesh.columns.corner_vertices.len() / 3];
        let mut star = vec![Vec::new(); pos.len()];
        let mut locked = vec![false; pos.len()];
        let mut faces = Vec::with_capacity(live.len());
        let attrs = Attributes::load(mesh, live)?;
        for &f in live {
            let t = mesh.triangle(f)?;
            tri[f as usize] = t;
            for v in t {
                mesh.vertices.require_active(v)?;
                star[v as usize].push(f);
            }

            if let Some(face) = Face::new(f, t, t.map(|v| pos[v as usize])) {
                faces.push(face);
            } else {
                report.blocked.degenerate += 1;
                for v in t {
                    locked[v as usize] = true;
                }
                faces.push(Face::obstacle(f, t, t.map(|v| pos[v as usize])));
            }
        }
        // Same accumulation order for any permutation of faces and corner
        // rotations, including global winding reversal.
        let rank = attrs.ranks(&pos, &tri, &star, &mut locked);
        let key = |v: u32| rank[v as usize];
        let mut entry = vec![[0.; 3]; tri.len()];
        let mut ordered = Vec::with_capacity(live.len());
        for &f in live {
            let mut t = tri[f as usize];
            entry[f as usize] = normal(canonical(t, &rank).map(|v| pos[v as usize]));
            t.sort_unstable_by_key(|&v| key(v));
            ordered.push(t);
        }
        ordered.sort_unstable_by_key(|t| t.map(key));
        let mut q = vec![Quadric::default(); pos.len()];
        for key in ordered {
            if let Some(plane) = Quadric::plane(key.map(|v| pos[v as usize])) {
                for v in key {
                    q[v as usize] = q[v as usize] + plane;
                }
            }
        }
        Ok(Self {
            locked,
            pos,
            star,
            q,
            attrs,
            rank,
            entry,
            tree: EditTree::new(faces, tri.len()),
            tri,
            min_cross: 2e-12 * dot(diagonal, diagonal),
        })
    }

    fn candidates(&self) -> Vec<(f64, Edge, Point)> {
        let mut edges = Vec::new();
        for (a, star) in self.star.iter().enumerate() {
            if self.locked[a] {
                continue;
            }
            // Each interior edge has exactly one increasing half-edge.
            for &f in star {
                let t = self.tri[f as usize];
                let b = t[(slot(t, a as u32) + 1) % 3] as usize;
                if self.rank[a] < self.rank[b] && !self.locked[b] {
                    let (cost, p) = (self.q[a] + self.q[b]).best(self.pos[a], self.pos[b]);
                    edges.push((cost, [a as u32, b as u32], p));
                }
            }
        }
        let key = |edge: Edge| edge.map(|v| self.rank[v as usize]);
        edges.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| key(a.1).cmp(&key(b.1))));
        edges
    }

    fn collapse(&mut self, edge: Edge, p: Point, report: &mut Report) -> bool {
        let [a, b] = edge;
        let [u, v] = edge.map(|i| i as usize);
        let blocked = &mut report.blocked;
        let Some(removed) = self.legal(edge) else {
            blocked.link += 1;
            return false;
        };
        let f = removed[0] as usize;
        let refs = edge.map(|i| 3 * f + slot(self.tri[f], i));
        let mut incident = removed;
        incident.sort_unstable_by_key(|&face| {
            let mut key = self.tri[face as usize].map(|v| self.rank[v as usize]);
            key.sort_unstable();
            key
        });
        let incident = incident.map(|f| {
            let mut corners = [0, 1, 2];
            let t = self.tri[f as usize];
            corners.sort_unstable_by_key(|&i| self.rank[t[i] as usize]);
            (
                corners.map(|i| self.pos[t[i] as usize]),
                corners.map(|i| 3 * f as usize + i),
            )
        });
        let Some(sample) = self.attrs.sample(edge, refs, &self.pos, p, incident) else {
            blocked.attributes += 1;
            return false;
        };
        let mut ring: Vec<_> = self.star[u]
            .iter()
            .chain(&self.star[v])
            .copied()
            .filter(|f| !removed.contains(f))
            .collect();
        ring.sort_unstable_by_key(|&f| {
            canonical(self.tri[f as usize], &self.rank).map(|v| self.rank[v as usize])
        });
        let mut patch = Vec::with_capacity(ring.len());
        for &f in &ring {
            let t = self.tri[f as usize];
            let i = slot(t, if t.contains(&a) { a } else { b });
            let mut next = t;
            next[i] = a;
            let points = next.map(|x| if x == a { p } else { self.pos[x as usize] });
            let mut ordered = points;
            ordered.rotate_left(first(next.map(|v| self.rank[v as usize])));
            let n = normal(ordered);
            let old = normal(canonical(t, &self.rank).map(|x| self.pos[x as usize]));
            if dot(n, n) <= self.min_cross * self.min_cross {
                blocked.degenerate += 1;
                return false;
            }
            if dot(old, n) <= 0.
                || dot(self.entry[f as usize], n) <= 0.
                || !self.attrs.preserves_normals(f, t, i, &sample, n)
            {
                blocked.flip += 1;
                return false;
            }
            if !self.attrs.preserves_uv(f, i, &sample) {
                blocked.attributes += 1;
                return false;
            }
            let Some(face) = Face::new(f, next, points) else {
                blocked.degenerate += 1;
                return false;
            };
            patch.push(face);
        }
        if self.tree.collides(&patch, edge) {
            blocked.intersection += 1;
            return false;
        }
        self.tree.replace(removed, patch);
        for f in removed {
            for x in self.tri[f as usize] {
                self.star[x as usize].retain(|&i| i != f);
            }
        }
        for &f in &ring {
            let t = &mut self.tri[f as usize];
            let i = slot(*t, if t.contains(&a) { a } else { b });
            t[i] = a;
            self.attrs.update(u, 3 * f as usize + i, refs[0], &sample);
        }
        self.star[u] = ring;
        self.star[v].clear();
        self.pos[u] = p;
        self.q[u] = self.q[u] + self.q[v];
        report.reachable_faces -= 2;
        report.removed_faces.extend(removed);
        report.merged.push([b, a]);
        true
    }

    fn finish(self, mesh: &Mesh, report: &mut Report) -> Result<Mesh, Fault> {
        let mut out = mesh.clone();
        let mut parent: Vec<_> = (0..self.pos.len() as u32).collect();
        let mut moved = vec![false; self.pos.len()];
        for [v, u] in report.merged.iter_mut().rev() {
            *u = parent[*u as usize];
            parent[*v as usize] = *u;
            moved[*u as usize] = true;
            out.vertices.delete(*v)?;
        }
        report.merged.sort_unstable();
        report.removed_faces.sort_unstable();
        for &f in &report.removed_faces {
            out.faces.delete(f)?;
        }
        for (v, changed) in moved.into_iter().enumerate() {
            if !changed {
                continue;
            }
            out.set_position(v as u32, self.pos[v])?;
            for &f in &self.star[v] {
                let corner = f as usize * 3 + slot(self.tri[f as usize], v as u32);
                out.columns.corner_vertices.set(corner, v as u32)?;
                self.attrs.store(&mut out, v, corner)?;
            }
        }
        out.stamp.topology_changed();
        out.record_edit(
            mesh,
            Vec::new(),
            report.merged.iter().flatten().copied(),
            [],
            [],
        )?;
        Ok(out)
    }
}

/// Target counts the entire object. A vertex selection induces only faces
/// wholly inside it. Every vertex of every outside face is fixed.
/// A conflict returns (None, report) and must reject the enclosing batch.
pub fn simplify(
    mesh: &Mesh,
    target: u32,
    selection: Option<&FrozenSelection>,
) -> Result<(Option<Mesh>, Report), Fault> {
    if target == 0 {
        return Err(Fault::InvalidField);
    }
    mesh.verify_pages()?;
    let live: Vec<_> = mesh.faces.iter()?.collect();
    let mut report = Report {
        input_faces: live.len(),
        reachable_faces: live.len(),
        target: target as usize,
        ..Default::default()
    };
    let mut work = Work::load(mesh, &live, &mut report)?;
    report.locks = work.lock(mesh, &live, selection)?;
    if !report.conflict() {
        return Ok((None, report));
    }
    // Disjoint endpoint matching per pass. Costs stay current until either
    // endpoint moves. Recheck topology and collisions on every attempt.
    while report.reachable_faces >= report.target + 2 {
        let before = report.reachable_faces;
        let mut used = vec![false; work.pos.len()];
        for (_, edge, p) in work.candidates() {
            if edge.iter().any(|&v| used[v as usize]) {
                continue;
            }
            if work.collapse(edge, p, &mut report) {
                for v in edge {
                    used[v as usize] = true;
                }
                if report.reachable_faces < report.target + 2 {
                    break;
                }
            }
        }
        if report.reachable_faces == before {
            break;
        }
    }
    if report.conflict() {
        report.blocked.parity = (report.input_faces - report.target) % 2 == 1;
        report.removed_faces.clear();
        report.merged.clear();
        return Ok((None, report));
    }
    let out = work.finish(mesh, &mut report)?;
    Ok((Some(out), report))
}
