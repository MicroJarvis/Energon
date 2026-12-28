use super::{Edge, Fault, Locks, Mesh, Tri, Work};
use crate::selection::{Domain, FrozenSelection};

#[derive(Clone, Copy)]
struct Half {
    key: Edge,
    corner: u32,
    reverse: bool,
}
impl Half {
    fn at(self, v: u32) -> usize {
        let c = self.corner as usize;
        if self.key[usize::from(self.reverse)] == v {
            c
        } else {
            c / 3 * 3 + (c + 1) % 3
        }
    }
}

pub(super) fn slot(tri: Tri, v: u32) -> usize {
    if tri[0] == v {
        0
    } else if tri[1] == v {
        1
    } else {
        2
    }
}
fn opposite(tri: Tri, v: u32) -> Edge {
    let i = slot(tri, v);
    [tri[(i + 1) % 3], tri[(i + 2) % 3]]
}

// A manifold link is one directed cycle (interior), or one path
// (boundary). Reject duplicate arcs, branching, and disjoint fans.
fn connected(arcs: &mut [Edge], boundary: bool) -> bool {
    if arcs.is_empty() {
        return false;
    }
    arcs.sort_unstable();
    if arcs.windows(2).any(|w| w[0][0] == w[1][0]) {
        return false;
    }
    let mut incoming: Vec<_> = arcs.iter().map(|e| e[1]).collect();
    incoming.sort_unstable();
    if incoming.windows(2).any(|w| w[0] == w[1]) {
        return false;
    }
    let mut starts = arcs
        .iter()
        .map(|e| e[0])
        .filter(|v| incoming.binary_search(v).is_err());
    let start = match (boundary, starts.next()) {
        (true, Some(v)) if starts.next().is_none() => v,
        (false, None) => arcs[0][0],
        _ => return false,
    };
    let mut cur = start;
    for i in 0..arcs.len() {
        let Ok(j) = arcs.binary_search_by_key(&cur, |e| e[0]) else {
            return false;
        };
        cur = arcs[j][1];
        if cur == start {
            return !boundary && i + 1 == arcs.len();
        }
    }
    boundary
}

impl Work {
    fn link(&self, v: u32) -> Vec<Edge> {
        self.star[v as usize]
            .iter()
            .map(|&f| opposite(self.tri[f as usize], v))
            .collect()
    }

    // Lk(a) ∩ Lk(b) must equal Lk(ab) as simplicial complexes.
    // Testing only common vertices misses the tetrahedron's opposite edge.
    pub(super) fn legal(&self, [a, b]: Edge) -> Option<[u32; 2]> {
        let [mut x, mut y] = [a, b].map(|v| self.link(v));
        if !connected(&mut x, false) || !connected(&mut y, false) {
            return None;
        }
        let mut shared = self.star[a as usize]
            .iter()
            .copied()
            .filter(|&f| self.tri[f as usize].contains(&b));
        let faces = [shared.next()?, shared.next()?];
        if shared.next().is_some() {
            return None;
        }
        let tips = faces
            .map(|f| opposite(self.tri[f as usize], a))
            .map(|[i, j]| if i == b { j } else { i });
        if tips[0] == tips[1] {
            return None;
        }
        for [v, w] in x {
            if !tips.contains(&v) && y.binary_search_by_key(&v, |e| e[0]).is_ok() {
                return None;
            }
            if y.binary_search(&[v, w]).is_ok() || y.binary_search(&[w, v]).is_ok() {
                return None;
            }
        }
        Some(faces)
    }

    pub(super) fn lock(
        &mut self,
        mesh: &Mesh,
        live: &[u32],
        selection: Option<&FrozenSelection>,
    ) -> Result<Locks, Fault> {
        let mut stats = Locks {
            uv: vec![0; mesh.columns.uv_sets.len()],
            ..Default::default()
        };
        let mut edges = Vec::with_capacity(live.len() * 3);
        let mut boundary = vec![false; self.pos.len()];
        let mut invalid = vec![false; self.pos.len()];
        let mut selected = vec![selection.is_none(); self.tri.len()];
        if let Some(s) = selection {
            if s.members().is_empty() {
                return Err(Fault::EmptySelection);
            }
            if !s.matches_mesh(mesh) {
                return Err(Fault::StaleRev);
            }
            match s.binding().domain {
                Domain::Face => {
                    for f in s.members().iter() {
                        mesh.faces.require_active(f)?;
                        selected[f as usize] = true;
                    }
                }
                Domain::Vertex => {
                    let mut mask = vec![false; self.pos.len()];
                    for v in s.members().iter() {
                        mesh.vertices.require_active(v)?;
                        mask[v as usize] = true;
                    }
                    for &f in live {
                        selected[f as usize] =
                            self.tri[f as usize].iter().all(|&v| mask[v as usize]);
                    }
                }
                _ => return Err(Fault::InvalidField),
            }
        }
        let windings = self.attrs.uv_windings(live, self.tri.len());
        let mut marks = vec![0; self.tri.len()];
        for &f in live {
            marks[f as usize] = mesh.seam_bits(f)?;
            let t = self.tri[f as usize];
            for i in 0..3 {
                let (a, b) = (t[i], t[(i + 1) % 3]);
                let corner = f * 3 + i as u32;
                if !self.attrs.valid(a as usize, corner as usize) {
                    return Err(Fault::InvalidField);
                }
                edges.push(Half {
                    key: [a.min(b), a.max(b)],
                    corner,
                    reverse: a > b,
                });
            }
        }
        let labels = |c: &Option<energon_core::Column<u32>>| {
            c.as_ref()
                .map(|c| c.values().collect::<Result<Vec<_>, _>>())
                .transpose()
        };
        let materials = labels(&mesh.columns.face_materials)?;
        let groups = labels(&mesh.columns.face_groups)?;
        edges.sort_unstable_by_key(|e| e.key);
        for ring in edges.chunk_by(|a, b| a.key == b.key) {
            let key = ring[0].key;
            let mut hard = false;
            if ring.iter().any(|h| !selected[(h.corner / 3) as usize]) {
                stats.selection += 1;
                hard = true;
            }
            if ring
                .iter()
                .any(|h| marks[(h.corner / 3) as usize] & (1 << (h.corner % 3)) != 0)
            {
                stats.marked += 1;
                hard = true;
            }
            if ring.len() == 1 {
                for v in key {
                    boundary[v as usize] = true;
                }
                stats.boundary += 1;
                hard = true;
            } else {
                if ring.len() != 2 || ring[0].reverse == ring[1].reverse {
                    for v in key {
                        invalid[v as usize] = true;
                    }
                    stats.topology += 1;
                    hard = true;
                }
                let mixed = |labels: &Option<Vec<u32>>| {
                    labels.as_ref().is_some_and(|ids| {
                        ring[1..].iter().any(|e| {
                            ids[(e.corner / 3) as usize] != ids[(ring[0].corner / 3) as usize]
                        })
                    })
                };
                if mixed(&materials) {
                    stats.material += 1;
                    hard = true;
                }
                if mixed(&groups) {
                    stats.group += 1;
                    hard = true;
                }
                let differs = |compare: &dyn Fn(usize, usize) -> bool| {
                    ring[1..]
                        .iter()
                        .any(|h| key.iter().any(|&v| compare(ring[0].at(v), h.at(v))))
                };
                if differs(&|a, b| self.attrs.normal_seam(a, b)) {
                    stats.normal += 1;
                    hard = true;
                }
            }
            // Pin all three edges of zero-area UV faces and boundaries
            // between oppositely oriented charts, independently per set.
            for (i, n) in stats.uv.iter_mut().enumerate() {
                let winding = |h: &Half| windings[i][(h.corner / 3) as usize];
                let sign = winding(&ring[0]);
                if sign == 0
                    || ring[1..].iter().any(|h| {
                        winding(h) != sign
                            || key
                                .iter()
                                .any(|&v| self.attrs.uv_seam(i, ring[0].at(v), h.at(v)))
                    })
                {
                    *n += 1;
                    hard = true;
                }
            }
            if hard {
                stats.total += 1;
                for v in key {
                    self.locked[v as usize] = true;
                }
            }
        }
        for (v, star) in self.star.iter().enumerate() {
            if star.is_empty() {
                continue;
            }
            if invalid[v] || !connected(&mut self.link(v as u32), boundary[v]) {
                stats.invalid_vertices += 1;
                for &f in star {
                    for i in self.tri[f as usize] {
                        self.locked[i as usize] = true;
                    }
                }
            }
        }
        stats.vertices = self.locked.iter().filter(|&&b| b).count();
        Ok(stats)
    }
}
