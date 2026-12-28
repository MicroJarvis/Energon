use super::{Domain, FrozenSelection, Object, Result, SelectionError::*, SelectionIndex};
use energon_core::{
    ActiveRows,
    selection::{Members, RowSet},
};

/// Explicit source-to-destination pairs from the topology operation.
/// Reordering requires complete bijections of the live rows. Mesh proofs
/// cover both vertices and faces, even for a single-domain selection.
pub enum Mapping<'a> {
    Mesh {
        vertices: &'a [(u32, u32)],
        faces: &'a [(u32, u32)],
    },
    Gaussian(&'a [(u32, u32)]),
}

#[derive(Debug)]
pub struct Rebound {
    pub selection: FrozenSelection,
    pub retained: usize,
    pub lost: usize,
    pub added: usize,
}

impl SelectionIndex<'_> {
    /// Stable IDs only. Never infer identity from a position or a new query.
    pub fn rebind(&self, s: &FrozenSelection) -> Result<Rebound> {
        self.check_scope(s)?;
        if self.binding.topology_rev != s.binding.topology_rev {
            if let Object::Mesh(mesh) = self.object {
                let mut log = super::Lineage::default();
                log.record(mesh);
                return self.rebind_through(s, &log, &log);
            }
            if self.binding.splat_family != s.binding.splat_family {
                return Err(AmbiguousMapping);
            }
            for id in s.members.iter() {
                if !self.rows.is_active(id)? {
                    return Err(AmbiguousMapping);
                }
            }
        }
        if s.screen.is_some() && s.binding != self.binding {
            return Err(StaleSelection);
        }
        self.check_mesh_members(s)?;
        Ok(self.rebound(s, s.members.clone()))
    }

    pub fn rebind_mapped(
        &self,
        source: &SelectionIndex<'_>,
        s: &FrozenSelection,
        mapping: Mapping<'_>,
    ) -> Result<Rebound> {
        source.validate(s)?;
        self.check_scope(s)?;
        if s.screen.is_some() {
            return Err(StaleView);
        }
        let stable = self.binding.topology_rev == source.binding.topology_rev;
        let image = match (source.object, self.object, mapping) {
            (Object::Gaussians(_), Object::Gaussians(_), Mapping::Gaussian(pairs)) => bijection(
                source.rows,
                source.limit,
                self.rows,
                self.limit,
                pairs,
                stable,
            )?,
            (Object::Mesh(a), Object::Mesh(b), Mapping::Mesh { vertices, faces }) => {
                let v = bijection(
                    a.vertices(),
                    a.columns().positions[0].len() as u32,
                    b.vertices(),
                    b.columns().positions[0].len() as u32,
                    vertices,
                    stable,
                )?;
                let f = bijection(
                    a.faces(),
                    (a.columns().corner_vertices.len() / 3) as u32,
                    b.faces(),
                    (b.columns().corner_vertices.len() / 3) as u32,
                    faces,
                    stable,
                )?;
                // Preserving all directed incidences also proves adjacency.
                // Cyclic corner rotations preserve winding. Reflections do not.
                for old in a.faces().iter()? {
                    let tri = a.triangle(old)?.map(|i| v[i as usize]);
                    let target = b.triangle(f[old as usize])?;
                    let [x, y, z] = tri;
                    if x == y || y == z || x == z || ![tri, [y, z, x], [z, x, y]].contains(&target)
                    {
                        return Err(AmbiguousMapping);
                    }
                }
                if self.binding.domain == Domain::Face {
                    f
                } else {
                    v
                }
            }
            _ => return Err(AmbiguousMapping),
        };
        let rows = s
            .members
            .iter()
            .map(|row| self.id(image[row as usize]))
            .collect::<Result<Vec<_>>>()?;
        let members = Members::ordered(self.limit, rows).map_err(|_| AmbiguousMapping)?;
        if members.len() != s.members.len() {
            return Err(AmbiguousMapping);
        }
        Ok(self.rebound(s, members))
    }

    pub(super) fn rebound(&self, s: &FrozenSelection, members: Members) -> Rebound {
        Rebound {
            retained: members.len(),
            lost: 0,
            added: 0,
            selection: self.freeze(members, s.predicate.clone()),
        }
    }
}

fn bijection(
    from: &ActiveRows,
    n: u32,
    to: &ActiveRows,
    m: u32,
    pairs: &[(u32, u32)],
    stable: bool,
) -> Result<Vec<u32>> {
    if pairs.len() != from.count()? || pairs.len() != to.count()? {
        return Err(AmbiguousMapping);
    }
    let mut image = vec![u32::MAX; n as usize];
    let mut seen = RowSet::new(m);
    for &(old, new) in pairs {
        if (stable && old != new)
            || old >= n
            || new >= m
            || !from.is_active(old)?
            || !to.is_active(new)?
            || image[old as usize] != u32::MAX
            || !seen.insert(new).map_err(|_| AmbiguousMapping)?
        {
            return Err(AmbiguousMapping);
        }
        image[old as usize] = new;
    }
    Ok(image)
}
