//! Track source edges before the per-face merge and check vertex links
//! after assembly. Neither check depends on OBJ attribute indices.
use super::{Fault, Mesh, Sample};
use crate::selection::geometry::integer::Int;
use std::collections::{HashMap, hash_map::Entry};

struct Endpoint {
    // Parameter along the source edge from the smaller to the larger ID.
    numerator: Int,
    denominator: Int,
    position: [f32; 3],
}

impl Endpoint {
    fn compare(&self, other: &Self) -> std::cmp::Ordering {
        (&self.numerator * &other.denominator).cmp(&(&other.numerator * &self.denominator))
    }
}

#[derive(Default)]
pub(super) struct Intervals(HashMap<[u32; 2], [Endpoint; 2]>);

impl Intervals {
    // A convex triangle clipped to a box retains at most one interval of
    // each source edge. A second surviving face makes it an internal seam.
    pub fn record(&mut self, ids: [u32; 3], polygon: &[Sample]) -> Result<(), Fault> {
        for (a, b) in polygon.iter().zip(polygon.iter().cycle().skip(1)) {
            if a.original().is_some() && b.original().is_some() {
                continue; // An entirely retained edge cannot shrink.
            }
            // On an original edge both endpoints have the same zero
            // barycentric coordinate. Other segments are box cuts.
            let Some(k) = (0..3).find(|&k| !a.contributes(k) && !b.contributes(k)) else {
                continue;
            };
            let mut edge = [(k + 1) % 3, (k + 2) % 3];
            edge.sort_unstable_by_key(|&i| ids[i]);
            let mut interval = [a, b].map(|s| Endpoint {
                numerator: s.weights[edge[1]].clone(),
                denominator: s.sum.clone(),
                position: s.position,
            });
            match interval[0].compare(&interval[1]) {
                std::cmp::Ordering::Equal => continue,
                std::cmp::Ordering::Greater => interval.swap(0, 1),
                std::cmp::Ordering::Less => (),
            }
            match self.0.entry(edge.map(|i| ids[i])) {
                Entry::Vacant(slot) => {
                    slot.insert(interval);
                }
                Entry::Occupied(slot) => {
                    if interval[0].position == interval[1].position
                        || slot
                            .get()
                            .iter()
                            .zip(&interval)
                            .any(|(x, y)| !x.compare(y).is_eq() || x.position != y.position)
                    {
                        return Err(Fault::InvalidField);
                    }
                }
            }
        }
        Ok(())
    }
}

// The link of a manifold vertex is one path (boundary) or one cycle
// (interior). Include unmodified neighbors, even if a removed face was
// the only one in the fan that crossed the box.
pub(super) fn check_links(mesh: &Mesh, affected: &[bool]) -> Result<(), Fault> {
    let mut links = HashMap::<u32, Vec<[u32; 2]>>::new();
    for face in mesh.faces().iter()? {
        let [a, b, c] = mesh.triangle(face)?;
        if a == b || b == c || c == a {
            continue; // Same repeated-index convention as mesh.health.
        }
        for [v, x, y] in [[a, b, c], [b, c, a], [c, a, b]] {
            // All appended vertices are affected.
            if affected.get(v as usize).copied().unwrap_or(true) {
                links.entry(v).or_default().push([x, y]);
            }
        }
    }
    for edges in links.values() {
        let mut neighbors = HashMap::<u32, Vec<u32>>::new();
        for &[a, b] in edges {
            neighbors.entry(a).or_default().push(b);
            neighbors.entry(b).or_default().push(a);
        }
        let mut stack = vec![edges[0][0]];
        while let Some(id) = stack.pop() {
            if let Some(adjacent) = neighbors.remove(&id) {
                if adjacent.len() > 2 {
                    return Err(Fault::InvalidField);
                }
                stack.extend(adjacent);
            }
        }
        if !neighbors.is_empty() {
            return Err(Fault::InvalidField);
        }
    }
    Ok(())
}
