//! Conservative, deterministic M1 mesh repair.
//!
//! The repair keeps physical face rows stable. Removed faces become tombstones,
//! merged vertices retain the lowest source row, and split vertices append a
//! copy of their source row. Corner columns are copied in place, so UVs,
//! normals, OBJ source references and material partitions remain attached to
//! the corner that supplied them.

use super::MeshSource;
use super::{Mesh, MeshColumns, frame};
use crate::{Fault, row_count};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RepairOptions {
    pub weld: bool,
    /// Defaults to `1e-6 * bounding_diagonal`. A zero diagonal permits only
    /// exact coincident positions.
    pub weld_tolerance: Option<f64>,
}

impl Default for RepairOptions {
    fn default() -> Self {
        Self {
            weld: true,
            weld_tolerance: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FaceDisposition {
    Retained { output: u32 },
    RemovedDegenerate,
    RemovedDuplicate { retained: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaceMap {
    pub source: u32,
    pub disposition: FaceDisposition,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VertexDisposition {
    Retained { output: u32 },
    Merged { output: u32 },
    Split { outputs: Vec<u32> },
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VertexMap {
    pub source: u32,
    pub disposition: VertexDisposition,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WeldRecord {
    pub first: u32,
    pub second: u32,
    pub output: u32,
    pub distance: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeldRejection {
    pub first: u32,
    pub second: u32,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RepairReport {
    pub changed: bool,
    pub faces: Vec<FaceMap>,
    pub vertices: Vec<VertexMap>,
    pub removed_degenerate_faces: Vec<u32>,
    pub removed_duplicate_faces: Vec<[u32; 2]>,
    pub welds: Vec<WeldRecord>,
    pub rejected_welds: Vec<WeldRejection>,
    pub split_vertices: Vec<u32>,
    pub output_faces: Vec<u32>,
    pub output_vertices: Vec<u32>,
}

impl RepairReport {
    pub fn changed_count(&self) -> usize {
        self.removed_degenerate_faces.len()
            + self.removed_duplicate_faces.len()
            + self.welds.len()
            + self.split_vertices.len()
            + self
                .vertices
                .iter()
                .filter(|v| matches!(v.disposition, VertexDisposition::Removed))
                .count()
    }
}

#[derive(Clone, Copy)]
struct Face {
    id: u32,
    tri: [u32; 3],
}

#[derive(Clone, Copy)]
struct EdgeIncidence {
    face: u32,
    local: usize,
    from: u32,
    to: u32,
}

#[derive(Clone)]
struct TopologyStats {
    degenerate: bool,
    non_manifold_edges: usize,
    winding_edges: usize,
}

type CornerFans = HashMap<u32, (u32, usize)>;
type FanOutputs = HashMap<u32, Vec<u32>>;

#[derive(Clone)]
struct UnionFind {
    parent: Vec<u32>,
}

impl UnionFind {
    fn new(len: usize) -> Self {
        Self {
            parent: (0..len as u32).collect(),
        }
    }

    fn root(&mut self, mut value: u32) -> u32 {
        while self.parent[value as usize] != value {
            let next = self.parent[value as usize];
            self.parent[value as usize] = self.parent[next as usize];
            value = next;
        }
        value
    }

    fn root_const(&self, mut value: u32) -> u32 {
        while self.parent[value as usize] != value {
            value = self.parent[value as usize];
        }
        value
    }

    fn join(&mut self, a: u32, b: u32) -> u32 {
        let a = self.root(a);
        let b = self.root(b);
        if a == b {
            return a;
        }
        let (low, high) = (a.min(b), a.max(b));
        self.parent[high as usize] = low;
        low
    }
}

pub fn repair_mesh(
    mesh: &Mesh,
    options: RepairOptions,
) -> Result<(Option<Mesh>, RepairReport), Fault> {
    let vertex_count = mesh.columns.positions[0].len();
    let mut faces = Vec::new();
    let mut face_maps = Vec::with_capacity(mesh.faces().iter().count());
    let mut removed_degenerate_faces = Vec::new();
    let mut removed_duplicate_faces = Vec::new();
    let mut seen = HashMap::<[u32; 3], u32>::new();
    for face in mesh.faces().iter() {
        let tri = mesh.triangle(face)?;
        let points = [
            mesh.position(tri[0])?.map(f64::from),
            mesh.position(tri[1])?.map(f64::from),
            mesh.position(tri[2])?.map(f64::from),
        ];
        if degenerate(tri, points) {
            removed_degenerate_faces.push(face);
            face_maps.push(FaceMap {
                source: face,
                disposition: FaceDisposition::RemovedDegenerate,
            });
            continue;
        }
        let mut key = tri;
        key.sort_unstable();
        if let Some(&retained) = seen.get(&key) {
            removed_duplicate_faces.push([retained, face]);
            face_maps.push(FaceMap {
                source: face,
                disposition: FaceDisposition::RemovedDuplicate { retained },
            });
            continue;
        }
        seen.insert(key, face);
        faces.push(Face { id: face, tri });
        face_maps.push(FaceMap {
            source: face,
            disposition: FaceDisposition::Retained { output: face },
        });
    }

    let filtered_used = faces
        .iter()
        .flat_map(|face| face.tri)
        .collect::<HashSet<_>>();
    let filtered = build_mesh(mesh, &faces, &HashMap::new(), &[], &filtered_used)?;
    let mut vertex_union = UnionFind::new(vertex_count);
    let mut welds = Vec::new();
    let mut rejected_welds = Vec::new();
    let initial_topology = topology_stats(&faces, &vertex_union);
    if initial_topology.winding_edges != 0 {
        return Err(Fault::AssertFailed);
    }
    if options.weld {
        let tolerance = options
            .weld_tolerance
            .unwrap_or_else(|| 1.0e-6 * diagonal(&filtered).unwrap_or(0.0));
        if !tolerance.is_finite() || tolerance < 0.0 {
            return Err(Fault::InvalidField);
        }
        let index = filtered.weld_index()?;
        let candidates = candidates(&filtered, tolerance)?;
        let baseline = topology_stats(&faces, &vertex_union);
        for (a, b, distance) in candidates {
            let ra = vertex_union.root_const(a);
            let rb = vertex_union.root_const(b);
            if ra == rb {
                continue;
            }
            if let Err(reason) = index.check_vertices(ra, rb) {
                rejected_welds.push(WeldRejection {
                    first: ra,
                    second: rb,
                    reason: format!("{reason:?}"),
                });
                continue;
            }
            if !edge_attribute_gate(&filtered, &index, &faces, &vertex_union, ra, rb)? {
                rejected_welds.push(WeldRejection {
                    first: ra,
                    second: rb,
                    reason: "edge_attribute_barrier".into(),
                });
                continue;
            }
            let mut trial = vertex_union.clone();
            trial.join(ra, rb);
            let stats = topology_stats(&faces, &trial);
            if stats.degenerate || stats.non_manifold_edges > baseline.non_manifold_edges {
                rejected_welds.push(WeldRejection {
                    first: ra,
                    second: rb,
                    reason: "topology_or_winding_defect".into(),
                });
                continue;
            }
            let output = trial.root_const(ra);
            vertex_union = trial;
            welds.push(WeldRecord {
                first: ra,
                second: rb,
                output,
                distance,
            });
        }
    }

    let mapped_faces_all: Vec<Face> = faces
        .iter()
        .map(|face| Face {
            id: face.id,
            tri: face.tri.map(|v| vertex_union.root_const(v)),
        })
        .collect();
    let (mapped_faces, welded_duplicates) = dedup_faces(&mapped_faces_all);
    for [retained, duplicate] in welded_duplicates {
        removed_duplicate_faces.push([retained, duplicate]);
        if let Some(map) = face_maps.iter_mut().find(|map| map.source == duplicate) {
            map.disposition = FaceDisposition::RemovedDuplicate { retained };
        }
    }
    let (corner_fans, mut fan_outputs) = split_fans(&mapped_faces)?;
    let mut used = HashSet::new();
    for tri in &mapped_faces {
        used.extend(tri.tri);
    }
    let mut output_vertices = used.iter().copied().collect::<Vec<_>>();
    output_vertices.sort_unstable();
    let mut appended = Vec::new();
    for (root, outputs) in &mut fan_outputs {
        outputs[0] = *root;
        for output in outputs.iter_mut().skip(1) {
            let id = vertex_count
                .checked_add(appended.len())
                .ok_or(Fault::ResourceLimit)?;
            let id = u32::try_from(id).map_err(|_| Fault::ResourceLimit)?;
            *output = id;
            appended.push(*root);
            output_vertices.push(id);
        }
    }
    let mut corner_overrides = HashMap::new();
    for (corner, (root, fan)) in &corner_fans {
        corner_overrides.insert(*corner, fan_outputs[root][*fan]);
    }
    let resolved_faces = mapped_faces
        .iter()
        .map(|face| Face {
            id: face.id,
            tri: [
                corner_overrides[&(face.id * 3)],
                corner_overrides[&(face.id * 3 + 1)],
                corner_overrides[&(face.id * 3 + 2)],
            ],
        })
        .collect::<Vec<_>>();
    let final_stats = topology_stats(
        &resolved_faces,
        &UnionFind::new(vertex_count + appended.len()),
    );
    if final_stats.degenerate
        || final_stats.winding_edges != 0
        || final_stats.non_manifold_edges != 0
    {
        return Err(Fault::AssertFailed);
    }
    let mut output_used = used.clone();
    output_used.extend(corner_overrides.values().copied());
    let result = build_mesh(
        mesh,
        &mapped_faces,
        &corner_overrides,
        &appended,
        &output_used,
    )?;

    let mut vertex_maps = Vec::with_capacity(vertex_count);
    for source in 0..vertex_count as u32 {
        let root = vertex_union.root_const(source);
        let outputs = fan_outputs.get(&root).cloned().unwrap_or_default();
        let disposition = if outputs.is_empty() {
            VertexDisposition::Removed
        } else if root != source {
            VertexDisposition::Merged { output: outputs[0] }
        } else if outputs.len() > 1 {
            VertexDisposition::Split { outputs }
        } else {
            VertexDisposition::Retained { output: outputs[0] }
        };
        vertex_maps.push(VertexMap {
            source,
            disposition,
        });
    }
    let changed = !removed_degenerate_faces.is_empty()
        || !removed_duplicate_faces.is_empty()
        || !welds.is_empty()
        || fan_outputs.values().any(|outputs| outputs.len() > 1)
        || mesh.vertices().iter().any(|v| !output_used.contains(&v));
    let mut report = RepairReport {
        changed,
        faces: face_maps,
        vertices: vertex_maps,
        removed_degenerate_faces,
        removed_duplicate_faces,
        welds,
        rejected_welds,
        split_vertices: fan_outputs
            .iter()
            .filter_map(|(&root, outputs)| (outputs.len() > 1).then_some(root))
            .collect(),
        output_faces: mapped_faces.iter().map(|f| f.id).collect(),
        output_vertices,
    };
    report.split_vertices.sort_unstable();
    report.split_vertices.dedup();
    Ok((changed.then_some(result), report))
}

fn degenerate(tri: [u32; 3], p: [[f64; 3]; 3]) -> bool {
    if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
        return true;
    }
    let a = [p[1][0] - p[0][0], p[1][1] - p[0][1], p[1][2] - p[0][2]];
    let b = [p[2][0] - p[0][0], p[2][1] - p[0][1], p[2][2] - p[0][2]];
    let cross = [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ];
    cross == [0.; 3]
}

fn diagonal(mesh: &Mesh) -> Option<f64> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut any = false;
    for vertex in mesh.vertices().iter() {
        let p = mesh.position(vertex).ok()?.map(f64::from);
        if !p.iter().all(|v| v.is_finite()) {
            return None;
        }
        any = true;
        for axis in 0..3 {
            lo[axis] = lo[axis].min(p[axis]);
            hi[axis] = hi[axis].max(p[axis]);
        }
    }
    any.then(|| {
        ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt()
    })
}

fn candidates(mesh: &Mesh, tolerance: f64) -> Result<Vec<(u32, u32, f64)>, Fault> {
    let vertices = mesh.vertices().iter().collect::<Vec<_>>();
    let mut pairs = Vec::new();
    if tolerance == 0.0 {
        let mut exact = HashMap::<[u32; 3], Vec<u32>>::new();
        for &id in &vertices {
            let p = mesh.position(id)?.map(f32::to_bits);
            exact.entry(p).or_default().push(id);
        }
        for ids in exact.values() {
            for i in 0..ids.len() {
                for j in i + 1..ids.len() {
                    pairs.push((ids[i], ids[j], 0.));
                }
            }
        }
    } else {
        let mut buckets = HashMap::<[i64; 3], Vec<u32>>::new();
        for &id in &vertices {
            let p = mesh.position(id)?.map(f64::from);
            let cell = p.map(|v| (v / tolerance).floor() as i64);
            buckets.entry(cell).or_default().push(id);
        }
        for &id in &vertices {
            let p = mesh.position(id)?.map(f64::from);
            let cell = p.map(|v| (v / tolerance).floor() as i64);
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        let key = [cell[0] + dx, cell[1] + dy, cell[2] + dz];
                        let Some(other) = buckets.get(&key) else {
                            continue;
                        };
                        for &candidate in other {
                            if candidate <= id {
                                continue;
                            }
                            let q = mesh.position(candidate)?.map(f64::from);
                            let distance = ((p[0] - q[0]).powi(2)
                                + (p[1] - q[1]).powi(2)
                                + (p[2] - q[2]).powi(2))
                            .sqrt();
                            if distance <= tolerance {
                                pairs.push((id, candidate, distance));
                            }
                        }
                    }
                }
            }
        }
    }
    pairs.sort_unstable_by(|a, b| {
        a.2.total_cmp(&b.2)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    pairs.dedup_by_key(|(a, b, _)| (*a, *b));
    Ok(pairs)
}

fn edge_attribute_gate(
    mesh: &Mesh,
    index: &super::WeldIndex<'_>,
    faces: &[Face],
    union: &UnionFind,
    a: u32,
    b: u32,
) -> Result<bool, Fault> {
    let mapped = |v| {
        let root = union.root_const(v);
        if root == a || root == b {
            a.min(b)
        } else {
            root
        }
    };
    for left in faces {
        for right in faces {
            if left.id >= right.id {
                continue;
            }
            for i in 0..3 {
                let la = [mapped(left.tri[i]), mapped(left.tri[(i + 1) % 3])];
                for j in 0..3 {
                    let rb = [mapped(right.tri[(j + 1) % 3]), mapped(right.tri[j])];
                    if la == rb && mesh.weld_index().is_ok() {
                        let lc = left.id * 3 + i as u32;
                        let rc = right.id * 3 + j as u32;
                        if index.check_edges(lc, rc).is_err() {
                            return Ok(false);
                        }
                    }
                }
            }
        }
    }
    Ok(true)
}

fn topology_stats(faces: &[Face], union: &UnionFind) -> TopologyStats {
    let (faces, _) = dedup_faces_with_union(faces, union);
    let mut edges = HashMap::<[u32; 2], Vec<(u32, u32)>>::new();
    let mut degenerate = false;
    for face in faces {
        let tri = face.tri.map(|v| union.root_const(v));
        if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
            degenerate = true;
        }
        for i in 0..3 {
            let from = tri[i];
            let to = tri[(i + 1) % 3];
            let key = [from.min(to), from.max(to)];
            edges.entry(key).or_default().push((from, to));
        }
    }
    let mut non_manifold_edges = 0;
    let mut winding_edges = 0;
    for incidences in edges.values() {
        if incidences.len() > 2 {
            non_manifold_edges += 1;
        } else if incidences.len() == 2 && incidences[0].0 == incidences[1].0 {
            winding_edges += 1;
        }
    }
    TopologyStats {
        degenerate,
        non_manifold_edges,
        winding_edges,
    }
}

fn dedup_faces(faces: &[Face]) -> (Vec<Face>, Vec<[u32; 2]>) {
    let identity = UnionFind::new(
        faces
            .iter()
            .flat_map(|face| face.tri)
            .max()
            .map_or(0, |v| v as usize + 1),
    );
    dedup_faces_with_union(faces, &identity)
}

fn dedup_faces_with_union(faces: &[Face], union: &UnionFind) -> (Vec<Face>, Vec<[u32; 2]>) {
    let mut seen = HashMap::<[u32; 3], u32>::new();
    let mut kept = Vec::new();
    let mut removed = Vec::new();
    for face in faces {
        let tri = face.tri.map(|v| union.root_const(v));
        let mut key = tri;
        key.sort_unstable();
        if let Some(&retained) = seen.get(&key) {
            removed.push([retained, face.id]);
        } else {
            seen.insert(key, face.id);
            kept.push(Face { id: face.id, tri });
        }
    }
    (kept, removed)
}

fn split_fans(faces: &[Face]) -> Result<(CornerFans, FanOutputs), Fault> {
    let corners = faces
        .iter()
        .flat_map(|face| (0..3).map(move |local| (face.id * 3 + local as u32, face.tri[local])))
        .collect::<Vec<_>>();
    let mut corner_union = UnionFind::new(
        corners
            .iter()
            .map(|(corner, _)| *corner as usize + 1)
            .max()
            .unwrap_or(0),
    );
    let mut edges = HashMap::<[u32; 2], Vec<EdgeIncidence>>::new();
    for face in faces {
        for local in 0..3 {
            let from = face.tri[local];
            let to = face.tri[(local + 1) % 3];
            edges
                .entry([from.min(to), from.max(to)])
                .or_default()
                .push(EdgeIncidence {
                    face: face.id,
                    local,
                    from,
                    to,
                });
        }
    }
    for incidences in edges.values_mut() {
        incidences.sort_unstable_by_key(|edge| (edge.face, edge.local));
        let mut pair = None;
        'outer: for i in 0..incidences.len() {
            for j in i + 1..incidences.len() {
                if incidences[i].from == incidences[j].to && incidences[i].to == incidences[j].from
                {
                    pair = Some((incidences[i], incidences[j]));
                    break 'outer;
                }
            }
        }
        if let Some((a, b)) = pair {
            let ac0 = a.face * 3 + a.local as u32;
            let ac1 = a.face * 3 + ((a.local + 1) % 3) as u32;
            let bc0 = b.face * 3 + b.local as u32;
            let bc1 = b.face * 3 + ((b.local + 1) % 3) as u32;
            corner_union.join(ac0, bc1);
            corner_union.join(ac1, bc0);
        }
    }
    let mut by_key = HashMap::<(u32, u32), usize>::new();
    let mut fan_outputs = HashMap::<u32, Vec<u32>>::new();
    let mut corner_fans = HashMap::new();
    for (corner, vertex) in corners {
        let fan = corner_union.root_const(corner);
        let key = (vertex, fan);
        let index = *by_key.entry(key).or_insert_with(|| {
            let outputs = fan_outputs.entry(vertex).or_default();
            let index = outputs.len();
            outputs.push(u32::MAX);
            index
        });
        corner_fans.insert(corner, (vertex, index));
    }
    Ok((corner_fans, fan_outputs))
}

fn build_mesh(
    mesh: &Mesh,
    faces: &[Face],
    corner_overrides: &HashMap<u32, u32>,
    appended: &[u32],
    used: &HashSet<u32>,
) -> Result<Mesh, Fault> {
    let mut columns: MeshColumns = mesh.columns.clone();
    let mut source: MeshSource = (*mesh.source).clone();
    for &parent in appended {
        append_vertex(mesh, &mut columns, &mut source, parent)?;
    }
    for face in faces {
        for local in 0..3 {
            let corner = face.id * 3 + local as u32;
            if let Some(&value) = corner_overrides.get(&corner) {
                columns.corner_vertices.set(corner as usize, value)?;
            }
        }
    }
    let mut result = Mesh::new(columns).map_err(|_| Fault::InvalidField)?;
    result.source = Arc::new(source);
    result.materials = mesh.materials.clone();
    result.nodes = mesh.nodes.clone();
    result.normals_edited = mesh.normals_edited;
    result.marked = mesh.marked.clone();
    let keep = faces.iter().map(|f| f.id).collect::<HashSet<_>>();
    for face in mesh.faces().iter() {
        if !keep.contains(&face) {
            result.delete_face(face)?;
        }
    }
    let total = result.columns.positions[0].len() as u32;
    for vertex in 0..total {
        if vertex < mesh.columns.positions[0].len() as u32
            && mesh.vertices().is_active(vertex)?
            && !used.contains(&vertex)
        {
            result.delete_vertex(vertex)?;
        }
    }
    Ok(result)
}

fn append_vertex(
    mesh: &Mesh,
    columns: &mut MeshColumns,
    source: &mut MeshSource,
    parent: u32,
) -> Result<(), Fault> {
    let position = mesh.position(parent)?;
    for (column, value) in columns.positions.iter_mut().zip(position) {
        column.extend_from_slice(&[value]);
    }
    if let Some(normals) = &mut columns.vertex_normals {
        let value = mesh.vertex_normal(parent)?.ok_or(Fault::InvalidField)?;
        for (column, value) in normals.iter_mut().zip(value) {
            column.extend_from_slice(&[value]);
        }
    }
    if let Some(rgb) = &mut columns.vertex_rgb {
        let value = mesh.vertex_rgb(parent)?.ok_or(Fault::InvalidField)?;
        let packed = u32::from_le_bytes([value[0], value[1], value[2], 0]);
        rgb.extend_from_slice(&[packed]);
    }
    let tx = &source.transform;
    if source.obj.is_some() || source.positions.is_some() {
        let xyz = frame::affine_difference(
            tx.linear_inv(),
            position.map(f64::from),
            source.anchor_local,
            source.anchor_source,
            [0.; 3],
        );
        if !xyz.iter().all(|v| v.is_finite()) {
            return Err(Fault::InvalidField);
        }
        if let Some(obj) = &mut source.obj {
            obj.append_position(xyz);
        }
        if let Some(positions) = &mut source.positions {
            let stored = xyz.map(|x| x as f32);
            if !stored.iter().all(|v| v.is_finite()) {
                return Err(Fault::InvalidField);
            }
            for (column, value) in positions.iter_mut().zip(stored) {
                column.extend_from_slice(&[value]);
            }
        }
    }
    if let Some(normals) = &mut source.normals {
        let value = mesh.vertex_normal(parent)?.ok_or(Fault::InvalidField)?;
        let value = tx
            .world_to_source_normal(value.map(f64::from))
            .map_err(|_| Fault::InvalidField)?;
        for (column, value) in normals.iter_mut().zip(value.map(|v| v as f32)) {
            column.extend_from_slice(&[value]);
        }
    }
    let _ = row_count(columns.positions[0].len()).map_err(|_| Fault::ResourceLimit)?;
    Ok(())
}
