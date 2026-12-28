//! Winding repair is independent of R1 cleanup. Never compact rows, weld
//! across seams or require a consistently wound input to enter this pass.
mod containment;
mod evidence;

use super::{BTreeSet, Fault, Mesh, UnionFind};
use energon_core::{Column, Scalar, StorageError};
use std::sync::Arc;

pub enum OrientationScope {
    Whole,
    Faces(BTreeSet<u32>),
    /// A face is writable only if all three vertices are selected.
    Vertices(BTreeSet<u32>),
}

impl OrientationScope {
    fn includes(&self, id: u32, tri: [u32; 3]) -> bool {
        match self {
            Self::Whole => true,
            Self::Faces(rows) => rows.contains(&id),
            Self::Vertices(rows) => tri.iter().all(|v| rows.contains(v)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Closed { depth: usize },
    Open,
    NonOrientable,
    InsufficientEvidence,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    /// Physical face IDs inside the edit scope, in ascending order.
    pub faces: Vec<u32>,
    pub verdict: Verdict,
}

/// All face and vertex IDs map to themselves. The corner source permutation
/// is [0, 2, 1] exactly on flipped_faces and identity everywhere else.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct OrientationReport {
    pub flipped_faces: Vec<u32>,
    pub regions: Vec<Region>,
}

struct Triangle {
    id: u32,
    vertices: [u32; 3],
    // Reversal from the input to the canonical (sorted) vertex triple.
    reversed: bool,
    selected: bool,
}

#[derive(Default)]
struct Links {
    neighbors: [Option<(usize, bool)>; 3],
    blocked: bool,
}

fn adjacency(faces: &[Triangle]) -> (Vec<Links>, UnionFind) {
    let mut edges = Vec::with_capacity(faces.len() * 3);
    for (i, face) in faces.iter().enumerate() {
        let [a, b, c] = face.vertices;
        edges.extend([((a, b), i, 0), ((b, c), i, 1), ((a, c), i, 2)]);
    }
    edges.sort_unstable();
    let mut graph: Vec<_> = (0..faces.len()).map(|_| Links::default()).collect();
    // Only used for bounding possible enclosures across blocked edges.
    // Orientation still travels exclusively through manifold links.
    let mut groups = UnionFind::new(faces.len());
    for edge in edges.chunk_by(|a, b| a.0 == b.0) {
        for &(_, i, _) in &edge[1..] {
            groups.join(edge[0].1 as u32, i as u32);
        }
        match edge {
            [_] => (),
            [(_, i, x), (_, j, y)] if i != j => {
                // Only edge 2 goes high to low in a sorted triple.
                // Equal directions require opposite parity.
                let toggle = (*x == 2) == (*y == 2);
                graph[*i].neighbors[*x] = Some((*j, toggle));
                graph[*j].neighbors[*y] = Some((*i, toggle));
            }
            _ => {
                // No pairing guess at an overfull edge, even when the
                // participating faces belong to distinct shell sectors.
                for &(_, i, _) in edge {
                    graph[i].blocked = true;
                }
            }
        }
    }
    (graph, groups)
}

struct Component {
    indices: Vec<usize>,
    conflict: bool,
    blocked: bool,
    open: bool,
}

fn propagate(seed: usize, graph: &[Links], parity: &mut [Option<bool>]) -> Component {
    let mut part = Component {
        indices: Vec::new(),
        conflict: false,
        blocked: false,
        open: false,
    };
    parity[seed] = Some(false);
    let mut stack = vec![(seed, false)];
    while let Some((i, flip)) = stack.pop() {
        part.indices.push(i);
        part.open |= graph[i].neighbors.contains(&None);
        part.blocked |= graph[i].blocked;
        for &(j, toggle) in graph[i].neighbors.iter().flatten() {
            let next = flip ^ toggle;
            if let Some(assigned) = parity[j] {
                part.conflict |= assigned != next;
            } else {
                parity[j] = Some(next);
                stack.push((j, next));
            }
        }
    }
    part.indices.sort_unstable();
    part
}

/// Read the entire shell as evidence, including potential enclosing shells.
/// Selection only restricts publication. In particular it cannot cut a
/// Möbius strip into an apparently orientable patch.
pub fn orient_mesh(
    mesh: &Mesh,
    scope: OrientationScope,
) -> Result<(Option<Mesh>, OrientationReport), Fault> {
    mesh.verify_pages()?;
    let mut faces = Vec::new();
    for id in mesh.faces().iter()? {
        let mut vertices = mesh.triangle(id)?;
        let [a, b, c] = vertices;
        let reversed = (a > b) ^ (b > c) ^ (a > c);
        vertices.sort_unstable();
        faces.push(Triangle {
            id,
            vertices,
            reversed,
            selected: scope.includes(id, vertices),
        });
    }
    if !matches!(scope, OrientationScope::Whole) && !faces.iter().any(|f| f.selected) {
        return Err(Fault::EmptySelection);
    }
    // This ID order is only for topology. Evidence uses coordinate order.
    faces.sort_unstable_by_key(|f| f.vertices);
    let (graph, mut groups) = adjacency(&faces);
    let mut parity = vec![None; faces.len()];
    let mut parts = Vec::new();
    let mut shells: Vec<evidence::Shell> = Vec::new();
    let mut blocked = super::HashMap::<u32, usize>::new();
    for seed in 0..faces.len() {
        if parity[seed].is_some() {
            continue;
        }
        let part = propagate(seed, &graph, &mut parity);
        // Even a rejected shell can enclose a cavity. Preserve its bounds
        // and closure independently of the availability of a direction.
        let mut triangles = Vec::with_capacity(part.indices.len());
        for &i in &part.indices {
            let mut tri = faces[i].vertices;
            if parity[i] == Some(true) {
                tri.swap(1, 2);
            }
            let [a, b, c] = tri;
            triangles.push(
                [mesh.position(a)?, mesh.position(b)?, mesh.position(c)?]
                    .map(|p| p.map(|x| if x == 0. { 0. } else { f64::from(x) })),
            );
        }
        let shell = evidence::Shell::new(triangles, &part);
        if part.blocked {
            let root = groups.root(seed as u32);
            if let Some(&first) = blocked.get(&root) {
                shells[first].include_bounds(&shell);
            } else {
                blocked.insert(root, shells.len());
            }
        }
        parts.push((part, shell.order_key()));
        shells.push(shell);
    }
    drop(graph);
    let decisions = evidence::directions(&shells);
    let mut report = OrientationReport::default();
    let mut regions = Vec::new();
    for ((part, key), decision) in parts.into_iter().zip(decisions) {
        let selected = part.indices.iter().copied().filter(|&i| faces[i].selected);
        let mut ids: Vec<_> = selected.clone().map(|i| faces[i].id).collect();
        if ids.is_empty() {
            continue;
        }
        ids.sort_unstable();
        let verdict = if let Some((reverse, verdict)) = decision {
            for i in selected {
                if faces[i].reversed ^ (parity[i] == Some(true)) ^ reverse {
                    report.flipped_faces.push(faces[i].id);
                }
            }
            verdict
        } else if part.conflict {
            Verdict::NonOrientable
        } else {
            Verdict::InsufficientEvidence
        };
        regions.push((
            key,
            Region {
                faces: ids,
                verdict,
            },
        ));
    }
    regions.sort_unstable_by(|(a, x), (b, y)| {
        evidence::compare(a, b).then_with(|| x.faces.cmp(&y.faces))
    });
    report.regions = regions.into_iter().map(|(_, region)| region).collect();
    report.flipped_faces.sort_unstable();
    if report.flipped_faces.is_empty() {
        return Ok((None, report));
    }
    let mut next = mesh.clone();
    for &id in &report.flipped_faces {
        flip(&mut next, id as usize)?;
    }
    next.stamp.topology_changed();
    next.record_edit(mesh, Vec::new(), [], [], [])?;
    Ok((Some(next), report))
}

fn swap<T: Scalar>(column: &mut Column<T>, first: usize) -> Result<(), StorageError> {
    let pair = [column.get(first + 1)?, column.get(first)?];
    column.write(first, &pair)
}

fn flip(mesh: &mut Mesh, face: usize) -> Result<(), StorageError> {
    let first = 3 * face + 1;
    let cols = &mut mesh.columns;
    swap(&mut cols.corner_vertices, first)?;
    // Authored shading vectors are corner data, not derived face normals.
    // Keep their exact values and their original OBJ declaration IDs.
    for col in cols
        .uv_sets
        .iter_mut()
        .flatten()
        .chain(cols.corner_normals.iter_mut().flatten())
    {
        swap(col, first)?;
    }
    if let Some(obj) = &mut Arc::make_mut(&mut mesh.source).obj {
        for ids in obj.corner_columns_mut() {
            swap(ids, first)?;
        }
    }
    // Outgoing edges [01,12,20] become [02,21,10].
    for marks in [&mut mesh.marked, &mut mesh.repair_marked]
        .into_iter()
        .flatten()
    {
        let mask = marks.get(face)?;
        marks.set(face, (mask & !5) | ((mask & 1) << 2) | ((mask & 4) >> 2))?;
    }
    Ok(())
}
