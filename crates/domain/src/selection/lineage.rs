//! One immutable edge per topology replacement. No asset pages or prior roots
//! are retained. Only the operator can certify a transition between tickets.
use super::{
    Domain, FrozenSelection, Mesh, Object, Rebound, Result, SelectionError::*, SelectionIndex,
    components,
};
use energon_core::StorageError;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

const LOST: u32 = u32::MAX;

pub(crate) struct Transition {
    source: u64,
    target: u64,
    vertices: Vec<u32>,
    faces: Vec<u32>,
    components: HashMap<u32, u32>,
    // Attribute ancestry is weaker than unique selection ancestry. Two
    // split children still belong to their parent's original chart.
    parents: Vec<u32>,
}

fn connect(map: &mut HashMap<u32, u32>, a: u32, b: u32) {
    let prev = map.entry(a).or_insert(b);
    if *prev != b {
        *prev = LOST;
    }
}

impl Mesh {
    /// Existing vertices keep physical slots. Newly sampled vertices never
    /// inherit a selection. Faces can move (OBJ declaration order or clip).
    pub(crate) fn record_edit(
        &mut self,
        before: &Mesh,
        parents: Vec<u32>,
        merged: impl IntoIterator<Item = u32>,
        invalid_faces: impl IntoIterator<Item = u32>,
        welds: impl IntoIterator<Item = (u32, u32)>,
    ) -> std::result::Result<(), StorageError> {
        let src = components(before)?;
        let dst = components(self)?;
        let mut forward = HashMap::new();
        let mut reverse = HashMap::new();
        let mut link = |v: u32, w: u32| {
            let (a, b) = (src[v as usize], dst[w as usize]);
            connect(&mut forward, a, b);
            connect(&mut reverse, b, a);
        };
        let mut vertices = vec![LOST; src.len()];
        for v in before.vertices().iter()? {
            if self.vertices().is_active(v)? {
                vertices[v as usize] = v;
                link(v, v);
            }
        }
        // A weld can remove every face of a component as a duplicate.
        // Account for its input even if it has no surviving face anchor.
        for (v, w) in welds {
            link(v, w);
        }
        for v in merged {
            if let Some(slot) = vertices.get_mut(v as usize) {
                *slot = LOST;
            }
        }
        let mut faces = vec![LOST; before.columns().corner_vertices.len() / 3];
        let mut repeated = HashSet::new();
        for new in self.faces().iter()? {
            let old = if parents.is_empty() {
                // Append-only caps inherit corners, but have no input face.
                if new as usize >= faces.len() {
                    continue;
                }
                new
            } else {
                parents[new as usize]
            };
            link(before.triangle(old)?[0], self.triangle(new)?[0]);
            let slot = &mut faces[old as usize];
            if *slot != LOST {
                repeated.insert(old);
            }
            *slot = new;
        }
        for f in repeated.into_iter().chain(invalid_faces) {
            faces[f as usize] = LOST;
        }
        forward.retain(|a, b| reverse.get(b) == Some(a));
        self.transition = Some(Arc::new(Transition {
            source: before.stamp.revisions().1,
            target: self.stamp.revisions().1,
            vertices,
            faces,
            components: forward,
            parents,
        }));
        Ok(())
    }

    pub(crate) fn face_parent(&self, before: &Mesh, row: u32) -> Option<u32> {
        let from = before.stamp.revisions().1;
        let to = self.stamp.revisions().1;
        if from == to {
            return Some(row);
        }
        let t = self.transition.as_ref()?;
        if (from, to) != (t.source, t.target) {
            return None;
        }
        if t.parents.is_empty() {
            t.faces.get(row as usize).map(|_| row)
        } else {
            t.parents.get(row as usize).copied()
        }
    }
}

/// Session-owned proofs. Stage a separate log for a batch, then append only
/// on publication. Undo/redo restore content tickets, never reuse row guesses.
#[derive(Default)]
pub struct Lineage(HashMap<u64, Arc<Transition>>);
impl Lineage {
    pub fn record(&mut self, mesh: &Mesh) {
        if let Some(t) = &mesh.transition {
            self.0.insert(t.target, t.clone());
        }
    }
    pub fn publish(&mut self, draft: Self) {
        self.0.extend(draft.0);
    }
}
impl SelectionIndex<'_> {
    pub fn rebind_through(
        &self,
        s: &FrozenSelection,
        published: &Lineage,
        draft: &Lineage,
    ) -> Result<Rebound> {
        self.check_scope(s)?;
        let mut target = self.binding.topology_rev;
        if s.binding.topology_rev == target || matches!(self.object, Object::Gaussians(_)) {
            return self.rebind(s);
        }
        if s.screen.is_some() {
            return Err(StaleSelection);
        }
        let edge = |key| {
            draft
                .0
                .get(&key)
                .or_else(|| published.0.get(&key))
                .ok_or(AmbiguousMapping)
        };
        let mut ids = s.members.iter().collect::<Vec<_>>();
        // Tickets increase at every replacement. Walk both histories to
        // their common ancestor, including undo followed by a new branch.
        let mut source = s.binding.topology_rev;
        let mut path = Vec::new();
        while target != source {
            if target > source {
                let t = edge(target)?;
                path.push(t);
                target = t.source;
            } else {
                let t = edge(source)?;
                let reverse: HashMap<_, _> = if s.binding.domain == Domain::Component {
                    t.components.iter().map(|(&a, &b)| (b, a)).collect()
                } else {
                    HashMap::new()
                };
                for id in &mut ids {
                    *id = match s.binding.domain {
                        Domain::Vertex => {
                            t.vertices.get(*id as usize).copied().filter(|&v| v == *id)
                        }
                        Domain::Face => {
                            let old = if t.parents.is_empty() {
                                *id
                            } else {
                                *t.parents.get(*id as usize).ok_or(AmbiguousMapping)?
                            };
                            (t.faces.get(old as usize) == Some(id)).then_some(old)
                        }
                        Domain::Component => reverse.get(id).copied(),
                        Domain::Gaussian => None,
                    }
                    .ok_or(AmbiguousMapping)?;
                }
                source = t.source;
            }
        }
        for edge in path.into_iter().rev() {
            for id in &mut ids {
                *id = match s.binding.domain {
                    Domain::Vertex => edge.vertices.get(*id as usize),
                    Domain::Face => edge.faces.get(*id as usize),
                    Domain::Component => edge.components.get(id),
                    Domain::Gaussian => None,
                }
                .copied()
                .filter(|&v| v != LOST)
                .ok_or(AmbiguousMapping)?;
            }
        }
        let mapped = self.explicit(ids)?;
        if mapped.members.len() != s.members.len() {
            return Err(AmbiguousMapping);
        }
        Ok(self.rebound(s, mapped.members))
    }
}
