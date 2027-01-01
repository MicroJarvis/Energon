//! Conservative, deterministic M1 mesh repair.

mod fill;
pub use fill::{Boundary, FillReport, FillScope, FillStatus, fill_holes};
mod orient;
pub use orient::{OrientationReport, OrientationScope, Region, Verdict, orient_mesh};

use super::{Mesh, MeshColumns, MeshSource, WeldBlock, frame};
use crate::{Fault, mesh_diagnostics, row_count};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RepairOptions {
    pub weld: bool,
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
    pub removed_vertices: Vec<u32>,
}

impl RepairReport {
    pub fn changed_count(&self) -> usize {
        if !self.changed {
            return 0;
        }
        self.removed_degenerate_faces.len()
            + self.removed_duplicate_faces.len()
            + self.welds.len()
            + self.split_vertices.len()
            + self.removed_vertices.len()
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
type CornerFans = HashMap<u32, (u32, usize)>;
type FanOutputs = BTreeMap<u32, Vec<u32>>;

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

fn diagnose(mesh: &Mesh) -> Result<mesh_diagnostics::MeshDiagnostics, Fault> {
    mesh_diagnostics::diagnose_topology(mesh).map_err(|error| match error {
        crate::ContractError::Storage(e) => Fault::Storage(e),
        _ => Fault::InvalidField,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitNonManifoldReport {
    pub changed: bool,
    pub split_edges: usize,
    pub split_vertices: Vec<u32>,
    pub added_vertices: usize,
}

impl SplitNonManifoldReport {
    pub fn changed_count(&self) -> usize {
        if !self.changed {
            0
        } else {
            self.added_vertices
        }
    }
}

/// Split non-manifold edges (> 2 incident faces) and non-manifold pinch/bowtie
/// vertices into distinct manifold vertex fans without deleting faces, welding
/// vertices, modifying coordinates, or requiring globally consistent winding.
pub fn split_nonmanifold(mesh: &Mesh) -> Result<(Option<Mesh>, SplitNonManifoldReport), Fault> {
    mesh.verify_pages()?;
    let initial_diag = diagnose(mesh)?;
    if initial_diag.non_manifold_edges == 0 && initial_diag.non_manifold_vertices.is_empty() {
        return Ok((None, SplitNonManifoldReport::default()));
    }

    let vertex_count = mesh.columns.positions[0].len();
    let mut faces: Vec<Face> = Vec::new();
    for id in mesh.faces().iter()? {
        faces.push(Face {
            id,
            tri: mesh.triangle(id)?,
        });
    }
    let mut appended: Vec<u32> = Vec::new();
    let mut split_vertex_set: BTreeSet<u32> = BTreeSet::new();
    let mut split_corners: Vec<u32> = Vec::new();
    let mut split_edges: usize = 0;

    let source_of = |v: u32, appended: &[u32]| -> u32 {
        let idx = v as usize;
        if idx < vertex_count {
            v
        } else {
            appended[idx - vertex_count]
        }
    };

    for _pass in 0..16 {
        let mut edge_list: Vec<([u32; 2], usize, u8)> = Vec::with_capacity(faces.len() * 3);
        for (fi, face) in faces.iter().enumerate() {
            for local in 0..3 {
                let a = face.tri[local];
                let b = face.tri[(local + 1) % 3];
                edge_list.push(([a.min(b), a.max(b)], fi, local as u8));
            }
        }
        edge_list.sort_unstable_by_key(|&(key, fi, local)| (key, faces[fi].id, local));

        let mut neighbors: Vec<[Option<usize>; 3]> = vec![[None; 3]; faces.len()];
        let mut overfull: Vec<Vec<(usize, u8)>> = Vec::new();

        for chunk in edge_list.chunk_by(|a, b| a.0 == b.0) {
            match chunk {
                [_] => {}
                [(_, fa, la), (_, fb, lb)] if fa != fb => {
                    neighbors[*fa][*la as usize] = Some(*fb);
                    neighbors[*fb][*lb as usize] = Some(*fa);
                }
                _ => {
                    overfull.push(chunk.iter().map(|&(_, fi, l)| (fi, l)).collect());
                }
            }
        }

        if !overfull.is_empty() {
            // Connected components over manifold (degree-2) edges for sector preference.
            let mut comp = vec![u32::MAX; faces.len()];
            let mut next_comp = 0_u32;
            let mut stack = Vec::new();
            for start in 0..faces.len() {
                if comp[start] != u32::MAX {
                    continue;
                }
                comp[start] = next_comp;
                stack.push(start);
                while let Some(cur) = stack.pop() {
                    for nb in neighbors[cur].into_iter().flatten() {
                        if comp[nb] == u32::MAX {
                            comp[nb] = next_comp;
                            stack.push(nb);
                        }
                    }
                }
                next_comp += 1;
            }

            for inc in overfull {
                // Choose the best pair of faces to keep on this edge.
                let mut best: Option<(bool, f64, usize, usize)> = None;
                for i in 0..inc.len() {
                    for j in (i + 1)..inc.len() {
                        let (fa, _) = inc[i];
                        let (fb, _) = inc[j];
                        if fa == fb {
                            continue;
                        }
                        let ta = faces[fa].tri.map(|v| source_of(v, &appended));
                        let tb = faces[fb].tri.map(|v| source_of(v, &appended));
                        let na = face_normal(mesh, ta)?;
                        let nb = face_normal(mesh, tb)?;
                        let den = norm(na) * norm(nb);
                        let score = if den == 0.0 {
                            0.0
                        } else {
                            (na[0] * nb[0] + na[1] * nb[1] + na[2] * nb[2]).abs() / den
                        };
                        let same_sector = comp[fa] == comp[fb];
                        let replace = match best {
                            None => true,
                            Some((best_same, best_score, _, _)) => {
                                (same_sector && !best_same)
                                    || (same_sector == best_same && score > best_score)
                            }
                        };
                        if replace {
                            best = Some((same_sector, score, i, j));
                        }
                    }
                }
                let (keep_a, keep_b) = match best {
                    Some((_, _, i, j)) => (i, j),
                    None => (0, 1.min(inc.len().saturating_sub(1))),
                };
                split_edges += 1;
                for (idx, &(fi, local)) in inc.iter().enumerate() {
                    if idx == keep_a || idx == keep_b {
                        continue;
                    }
                    let l0 = local as usize;
                    let l1 = (l0 + 1) % 3;
                    for slot in [l0, l1] {
                        let old_v = faces[fi].tri[slot];
                        let src_v = source_of(old_v, &appended);
                        let new_id = vertex_count
                            .checked_add(appended.len())
                            .ok_or(Fault::ResourceLimit)?;
                        let new_v = u32::try_from(new_id).map_err(|_| Fault::ResourceLimit)?;
                        appended.push(src_v);
                        split_vertex_set.insert(src_v);
                        faces[fi].tri[slot] = new_v;
                        split_corners.push(faces[fi].id * 3 + slot as u32);
                    }
                }
            }
            continue;
        }

        // All edges now have incidence <= 2. Split any vertex whose incident
        // faces form more than one edge-connected umbrella fan.
        let total_verts = vertex_count
            .checked_add(appended.len())
            .ok_or(Fault::ResourceLimit)?;
        let mut vert_faces: Vec<Vec<usize>> = vec![Vec::new(); total_verts];
        for (fi, face) in faces.iter().enumerate() {
            for &v in &face.tri {
                vert_faces[v as usize].push(fi);
            }
        }

        let mut any_vertex_split = false;
        for (v_idx, inc) in vert_faces.iter().enumerate() {
            if inc.len() <= 1 {
                continue;
            }
            let v = v_idx as u32;
            let mut visited = vec![false; inc.len()];
            let mut fans: Vec<Vec<usize>> = Vec::new();
            let mut stack = Vec::new();
            for start in 0..inc.len() {
                if visited[start] {
                    continue;
                }
                visited[start] = true;
                let mut fan = vec![inc[start]];
                stack.push(inc[start]);
                while let Some(cur) = stack.pop() {
                    let tri = faces[cur].tri;
                    for edge_slot in 0..3 {
                        let a = tri[edge_slot];
                        let b = tri[(edge_slot + 1) % 3];
                        if a != v && b != v {
                            continue;
                        }
                        if let Some(nb) = neighbors[cur][edge_slot]
                            && let Some(pos) = inc.iter().position(|&f| f == nb)
                            && !visited[pos]
                        {
                            visited[pos] = true;
                            fan.push(nb);
                            stack.push(nb);
                        }
                    }
                }
                fan.sort_unstable_by_key(|&fi| faces[fi].id);
                fans.push(fan);
            }
            if fans.len() <= 1 {
                continue;
            }
            any_vertex_split = true;
            fans.sort_unstable_by_key(|fan| faces[fan[0]].id);
            let src_v = source_of(v, &appended);
            split_vertex_set.insert(src_v);
            for fan in fans.into_iter().skip(1) {
                let new_id = vertex_count
                    .checked_add(appended.len())
                    .ok_or(Fault::ResourceLimit)?;
                let new_v = u32::try_from(new_id).map_err(|_| Fault::ResourceLimit)?;
                appended.push(src_v);
                for fi in fan {
                    for slot in 0..3 {
                        if faces[fi].tri[slot] == v {
                            faces[fi].tri[slot] = new_v;
                            split_corners.push(faces[fi].id * 3 + slot as u32);
                        }
                    }
                }
            }
        }

        if !any_vertex_split {
            break;
        }
    }

    if appended.is_empty() {
        return Ok((None, SplitNonManifoldReport::default()));
    }

    let mut used: HashSet<u32> = mesh.vertices().iter()?.collect();
    for i in 0..appended.len() {
        let id = u32::try_from(vertex_count + i).map_err(|_| Fault::ResourceLimit)?;
        used.insert(id);
    }
    let mut final_mesh = build_mesh(mesh, &faces, &appended, &used)?;
    for corner in split_corners {
        final_mesh.mark_repair_seam(corner)?;
    }
    let final_diag = diagnose(&final_mesh)?;
    if final_diag.non_manifold_edges != 0 || !final_diag.non_manifold_vertices.is_empty() {
        return Err(Fault::AssertFailed);
    }
    let split_vertices: Vec<u32> = split_vertex_set.into_iter().collect();
    final_mesh.record_edit(mesh, Vec::new(), split_vertices.iter().copied(), [], [])?;
    let report = SplitNonManifoldReport {
        changed: true,
        split_edges,
        split_vertices,
        added_vertices: appended.len(),
    };
    Ok((Some(final_mesh), report))
}

pub fn repair_mesh(
    mesh: &Mesh,
    options: RepairOptions,
) -> Result<(Option<Mesh>, RepairReport), Fault> {
    mesh.verify_pages()?;
    let vertex_count = mesh.columns.positions[0].len();
    let source_faces: Vec<u32> = mesh.faces().iter()?.collect();
    let source_vertices: Vec<u32> = mesh.vertices().iter()?.collect();
    let source_diag = diagnose(mesh)?;
    let degenerate_set: HashSet<u32> = source_diag.degenerate_faces.iter().copied().collect();
    let mut faces = Vec::new();
    let mut face_maps = Vec::with_capacity(source_faces.len());
    let mut removed_degenerate_faces = Vec::new();
    let mut removed_duplicate_faces = Vec::new();
    let mut seen = HashMap::<[u32; 3], u32>::new();
    for face in source_faces.iter().copied() {
        let tri = mesh.triangle(face)?;
        if degenerate_set.contains(&face) {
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
    let filtered_used: HashSet<u32> = faces.iter().flat_map(|face| face.tri).collect();
    let filtered = build_mesh(mesh, &faces, &[], &filtered_used)?;
    let baseline = diagnose(&filtered)?;
    if baseline.inconsistent_winding_edges != 0 {
        return Err(Fault::AssertFailed);
    }
    let mut vertex_union = UnionFind::new(vertex_count);
    let mut welds = Vec::new();
    let mut rejected_welds = Vec::new();
    if options.weld {
        let tolerance = match options.weld_tolerance {
            Some(value) => value,
            None => 1.0e-6 * diagonal(&filtered)?,
        };
        if !tolerance.is_finite() || tolerance < 0.0 {
            return Err(Fault::InvalidField);
        }
        let index = filtered.weld_index()?;
        let candidate_list = candidates(&filtered, tolerance)?;
        let candidate_links: HashSet<(u32, u32)> = candidate_list
            .iter()
            .map(|&(a, b, _)| (a.min(b), a.max(b)))
            .collect();
        for (a, b, _) in candidate_list {
            let ra = vertex_union.root_const(a);
            let rb = vertex_union.root_const(b);
            if ra == rb {
                continue;
            }
            let distance = distance_between(&filtered, ra, rb)?;
            if distance > tolerance {
                rejected_welds.push(WeldRejection {
                    first: ra,
                    second: rb,
                    reason: "representative_distance_threshold".into(),
                });
                continue;
            }
            if let Err(reason) = index.check_vertices(ra, rb) {
                if let WeldBlock::Storage(e) = reason {
                    return Err(e.into());
                }
                rejected_welds.push(WeldRejection {
                    first: ra,
                    second: rb,
                    reason: format!("{reason:?}"),
                });
                continue;
            }
            let mut trial = vertex_union.clone();
            trial.join(ra, rb);
            let mapped = map_faces(&faces, &trial);
            if !edge_attribute_gate(
                &index,
                &faces,
                &mapped,
                &vertex_union,
                &candidate_links,
                ra,
                rb,
            )? {
                rejected_welds.push(WeldRejection {
                    first: ra,
                    second: rb,
                    reason: "edge_attribute_barrier".into(),
                });
                continue;
            }
            if !orientation_is_preserved(&filtered, &faces, &trial)? {
                rejected_welds.push(WeldRejection {
                    first: ra,
                    second: rb,
                    reason: "winding_or_flip_defect".into(),
                });
                continue;
            }
            let used: HashSet<u32> = mapped.iter().flat_map(|f| f.tri).collect();
            let trial_mesh = build_mesh(&filtered, &mapped, &[], &used)?;
            let trial_diag = diagnose(&trial_mesh)?;
            let exact_candidate = distance == 0.0;
            let duplicate_equivalent =
                exact_candidate && duplicate_faces_equivalent(&filtered, &mapped)?;
            let creates_shared_edge = creates_shared_edge(&faces, &mapped);
            let closes_boundary_loop = matches!(
                (baseline.boundary_loops, trial_diag.boundary_loops),
                (
                    mesh_diagnostics::Metric::Measured(before),
                    mesh_diagnostics::Metric::Measured(after),
                ) if after < before
            );
            let point_fan_increase =
                trial_diag.non_manifold_vertices.len() > baseline.non_manifold_vertices.len();
            let invalid = !trial_diag.degenerate_faces.is_empty()
                || (trial_diag.inconsistent_winding_edges > baseline.inconsistent_winding_edges
                    && !exact_candidate)
                || trial_diag.non_manifold_edges > baseline.non_manifold_edges
                || (point_fan_increase && !exact_candidate)
                || trial_diag.boundary_edges < baseline.boundary_edges
                    && !exact_candidate
                    && !duplicate_equivalent
                    && (!creates_shared_edge || closes_boundary_loop);
            if invalid {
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
    let mapped_faces_all = map_faces(&faces, &vertex_union);
    let (mapped_faces, welded_duplicates) = dedup_faces(&mapped_faces_all);
    removed_duplicate_faces.extend(welded_duplicates.iter().copied());
    for &[retained, duplicate] in &welded_duplicates {
        if let Some(map) = face_maps.iter_mut().find(|map| map.source == duplicate) {
            map.disposition = FaceDisposition::RemovedDuplicate { retained };
        }
    }
    let redirect = face_redirect(&removed_duplicate_faces);
    for map in &mut face_maps {
        if let FaceDisposition::RemovedDuplicate { retained } = &mut map.disposition {
            *retained = resolve_face(&redirect, *retained);
        }
    }
    removed_duplicate_faces = removed_duplicate_faces
        .into_iter()
        .map(|[retained, duplicate]| [resolve_face(&redirect, retained), duplicate])
        .collect();
    removed_duplicate_faces.sort_unstable_by_key(|pair| (pair[1], pair[0]));
    removed_duplicate_faces.dedup();
    let (corner_fans, mut fan_outputs) = split_fans(&filtered, &mapped_faces)?;
    let mut output_vertices = HashSet::new();
    for face in &mapped_faces {
        output_vertices.extend(face.tri);
    }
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
            output_vertices.insert(id);
        }
    }
    let mut corner_overrides = HashMap::new();
    for (corner, (root, fan)) in &corner_fans {
        corner_overrides.insert(*corner, fan_outputs[root][*fan]);
    }
    let resolved_faces: Vec<Face> = mapped_faces
        .iter()
        .map(|face| Face {
            id: face.id,
            tri: [
                corner_overrides[&(face.id * 3)],
                corner_overrides[&(face.id * 3 + 1)],
                corner_overrides[&(face.id * 3 + 2)],
            ],
        })
        .collect();
    let mut final_mesh = build_mesh(mesh, &resolved_faces, &appended, &output_vertices)?;
    // A split creates an intentional seam. Persist that barrier in the mesh so
    // a later repair cannot immediately weld the two newly separated fans back
    // together and oscillate between split and weld states.
    for (&corner, &(root, fan)) in &corner_fans {
        if fan_outputs[&root][fan] != root {
            final_mesh.mark_repair_seam(corner)?;
        }
    }
    let final_diag = diagnose(&final_mesh)?;
    if !final_diag.degenerate_faces.is_empty()
        || final_diag.inconsistent_winding_edges != 0
        || final_diag.non_manifold_edges != 0
        || !final_diag.non_manifold_vertices.is_empty()
    {
        return Err(Fault::AssertFailed);
    }
    let originals: BTreeMap<u32, Face> = faces.iter().map(|face| (face.id, *face)).collect();
    let mut source_outputs = BTreeMap::<u32, BTreeSet<u32>>::new();
    for output in &resolved_faces {
        let original = originals.get(&output.id).ok_or(Fault::InvalidField)?;
        for local in 0..3 {
            source_outputs
                .entry(original.tri[local])
                .or_default()
                .insert(output.tri[local]);
        }
    }
    let mut removed_vertices = Vec::new();
    let mut vertex_maps = Vec::with_capacity(vertex_count);
    for source in 0..vertex_count as u32 {
        let root = vertex_union.root_const(source);
        let outputs: Vec<u32> = source_outputs
            .get(&source)
            .map(|values| values.iter().copied().collect())
            .unwrap_or_default();
        let disposition = if outputs.is_empty() {
            if source_vertices.contains(&source) {
                removed_vertices.push(source);
            }
            VertexDisposition::Removed
        } else if outputs.len() > 1 {
            VertexDisposition::Split { outputs }
        } else if root != source {
            VertexDisposition::Merged { output: outputs[0] }
        } else {
            VertexDisposition::Retained { output: outputs[0] }
        };
        vertex_maps.push(VertexMap {
            source,
            disposition,
        });
    }
    let split_vertices: Vec<u32> = fan_outputs
        .iter()
        .filter_map(|(&root, outputs)| (outputs.len() > 1).then_some(root))
        .collect();
    let changed = !removed_degenerate_faces.is_empty()
        || !removed_duplicate_faces.is_empty()
        || !welds.is_empty()
        || !split_vertices.is_empty()
        || !removed_vertices.is_empty();
    let mut output_faces: Vec<u32> = mapped_faces.iter().map(|f| f.id).collect();
    output_faces.sort_unstable();
    let mut output_vertices: Vec<u32> = output_vertices.into_iter().collect();
    output_vertices.sort_unstable();
    let report = RepairReport {
        changed,
        faces: face_maps,
        vertices: vertex_maps,
        removed_degenerate_faces,
        removed_duplicate_faces,
        welds,
        rejected_welds,
        split_vertices,
        output_faces,
        output_vertices,
        removed_vertices,
    };
    if changed {
        let invalid = report
            .welds
            .iter()
            .flat_map(|w| [w.first, w.second, w.output])
            .chain(report.split_vertices.iter().copied());
        final_mesh.record_edit(
            mesh,
            Vec::new(),
            invalid,
            report.removed_duplicate_faces.iter().flatten().copied(),
            report
                .welds
                .iter()
                .flat_map(|w| [w.first, w.second])
                .map(|v| (v, vertex_union.root_const(v))),
        )?;
    }
    Ok((changed.then_some(final_mesh), report))
}

fn map_faces(faces: &[Face], union: &UnionFind) -> Vec<Face> {
    faces
        .iter()
        .map(|face| Face {
            id: face.id,
            tri: face.tri.map(|v| union.root_const(v)),
        })
        .collect()
}

fn distance_between(mesh: &Mesh, a: u32, b: u32) -> Result<f64, Fault> {
    let p = mesh.position(a)?.map(f64::from);
    let q = mesh.position(b)?.map(f64::from);
    Ok(((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt())
}

fn face_normal(mesh: &Mesh, tri: [u32; 3]) -> Result<[f64; 3], Fault> {
    let p = [
        mesh.position(tri[0])?.map(f64::from),
        mesh.position(tri[1])?.map(f64::from),
        mesh.position(tri[2])?.map(f64::from),
    ];
    let a = [p[1][0] - p[0][0], p[1][1] - p[0][1], p[1][2] - p[0][2]];
    let b = [p[2][0] - p[0][0], p[2][1] - p[0][1], p[2][2] - p[0][2]];
    Ok([
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ])
}
fn norm(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}
fn orientation_is_preserved(mesh: &Mesh, faces: &[Face], union: &UnionFind) -> Result<bool, Fault> {
    for face in faces {
        let old = face_normal(mesh, face.tri)?;
        let next = face_normal(mesh, face.tri.map(|v| union.root_const(v)))?;
        if norm(old) > 0.0
            && norm(next) > 0.0
            && old[0] * next[0] + old[1] * next[1] + old[2] * next[2] <= 0.0
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn diagonal(mesh: &Mesh) -> Result<f64, Fault> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut any = false;
    for vertex in mesh.vertices().iter()? {
        let p = mesh.position(vertex)?.map(f64::from);
        if !p.iter().all(|v| v.is_finite()) {
            return Ok(0.0);
        }
        any = true;
        for axis in 0..3 {
            lo[axis] = lo[axis].min(p[axis]);
            hi[axis] = hi[axis].max(p[axis]);
        }
    }
    if !any {
        return Ok(0.0);
    }
    Ok(((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt())
}

fn candidates(mesh: &Mesh, tolerance: f64) -> Result<Vec<(u32, u32, f64)>, Fault> {
    let vertices: Vec<u32> = mesh.vertices().iter()?.collect();
    let mut pairs = Vec::new();
    if tolerance == 0.0 {
        let mut exact = BTreeMap::<[u32; 3], Vec<u32>>::new();
        for &id in &vertices {
            let position = mesh
                .position(id)?
                .map(|value| if value == 0.0 { 0.0 } else { value });
            exact
                .entry(position.map(f32::to_bits))
                .or_default()
                .push(id);
        }
        for ids in exact.values() {
            for i in 0..ids.len() {
                for j in i + 1..ids.len() {
                    pairs.push((ids[i], ids[j], 0.0));
                }
            }
        }
    } else {
        let mut buckets = BTreeMap::<[i64; 3], Vec<u32>>::new();
        for &id in &vertices {
            let p = mesh.position(id)?.map(f64::from);
            let c = p.map(|v| (v / tolerance).floor() as i64);
            buckets.entry(c).or_default().push(id);
        }
        for &id in &vertices {
            let p = mesh.position(id)?.map(f64::from);
            let c = p.map(|v| (v / tolerance).floor() as i64);
            for dx in -1_i64..=1 {
                for dy in -1_i64..=1 {
                    for dz in -1_i64..=1 {
                        let (Some(x), Some(y), Some(z)) = (
                            c[0].checked_add(dx),
                            c[1].checked_add(dy),
                            c[2].checked_add(dz),
                        ) else {
                            continue;
                        };
                        let Some(other) = buckets.get(&[x, y, z]) else {
                            continue;
                        };
                        for &candidate in other {
                            if candidate <= id {
                                continue;
                            }
                            let q = mesh.position(candidate)?.map(f64::from);
                            let d = ((p[0] - q[0]).powi(2)
                                + (p[1] - q[1]).powi(2)
                                + (p[2] - q[2]).powi(2))
                            .sqrt();
                            if d <= tolerance {
                                pairs.push((id, candidate, d));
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

// Keep the exhaustive scan's ordering (including which fault wins), but skip
// pairs of untouched faces. A single local weld must not scan the whole F² grid.
fn affected_pairs(
    n: usize,
    affected: impl Fn(usize) -> bool,
) -> impl Iterator<Item = (usize, usize)> {
    let rows: Vec<_> = (0..n).filter(|&i| affected(i)).collect();
    let count = rows.len();
    let mut cursor = 0;
    (0..n)
        .flat_map(move |left| {
            let touched = affected(left);
            cursor += usize::from(touched);
            let range = if touched { left + 1..n } else { cursor..count };
            range.map(move |i| (left, i, touched))
        })
        .map(move |(left, i, touched)| (left, if touched { i } else { rows[i] }))
}

#[test]
fn affected_pairs_match_exhaustive_scan() {
    for mask in 0..256 {
        let touched = |i: usize| mask & (1 << i) != 0;
        let mut pairs = affected_pairs(8, touched);
        for i in 0..8 {
            for j in i + 1..8 {
                if touched(i) || touched(j) {
                    assert_eq!(pairs.next(), Some((i, j)));
                }
            }
        }
        assert_eq!(pairs.next(), None);
    }
    assert_eq!(affected_pairs(300_000, |i| i == 150_000).count(), 299_999);
}

fn edge_attribute_gate(
    index: &super::WeldIndex<'_>,
    original: &[Face],
    _mapped: &[Face],
    union: &UnionFind,
    candidate_links: &HashSet<(u32, u32)>,
    a: u32,
    b: u32,
) -> Result<bool, Fault> {
    let matches = |left: u32, right: u32| {
        let left = union.root_const(left);
        let right = union.root_const(right);
        left == right
            || (left == a && right == b)
            || (left == b && right == a)
            || candidate_links.contains(&(left.min(right), left.max(right)))
    };
    let affected = |i: usize| {
        original[i].tri.iter().any(|&v| {
            let r = union.root_const(v);
            r == a || r == b
        })
    };
    for (left, right) in affected_pairs(original.len(), affected) {
        for i in 0..3 {
            for j in 0..3 {
                let old_left = [original[left].tri[i], original[left].tri[(i + 1) % 3]];
                let old_right = [original[right].tri[j], original[right].tri[(j + 1) % 3]];
                let changed = old_left.iter().chain(old_right.iter()).any(|&v| {
                    let r = union.root_const(v);
                    r == a || r == b
                });
                let potential = (matches(old_left[0], old_right[1])
                    && matches(old_left[1], old_right[0]))
                    || (matches(old_left[0], old_right[0]) && matches(old_left[1], old_right[1]));
                if changed
                    && potential
                    && let Err(reason) = index.check_edges(
                        original[left].id * 3 + i as u32,
                        original[right].id * 3 + j as u32,
                    )
                {
                    if let WeldBlock::Storage(e) = reason {
                        return Err(e.into());
                    }
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn duplicate_faces_equivalent(mesh: &Mesh, faces: &[Face]) -> Result<bool, Fault> {
    let (_, duplicates) = dedup_faces(faces);
    if duplicates.is_empty() {
        return Ok(false);
    }
    for [a, b] in duplicates {
        let left = faces
            .iter()
            .find(|f| f.id == a)
            .ok_or(Fault::InvalidField)?;
        let right = faces
            .iter()
            .find(|f| f.id == b)
            .ok_or(Fault::InvalidField)?;
        let mut used = [false; 3];
        for &lv in &left.tri {
            let lp = mesh.position(lv)?;
            let mut found = false;
            for (i, &rv) in right.tri.iter().enumerate() {
                if !used[i] && mesh.position(rv)? == lp {
                    used[i] = true;
                    found = true;
                    break;
                }
            }
            if !found {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn creates_shared_edge(original: &[Face], mapped: &[Face]) -> bool {
    let edge = |tri: [u32; 3], local: usize| [tri[local], tri[(local + 1) % 3]];
    // An edge shared only after mapping must have changed on at least one side.
    for (left, right) in affected_pairs(mapped.len(), |i| original[i].tri != mapped[i].tri) {
        for i in 0..3 {
            for j in 0..3 {
                let before_left = edge(original[left].tri, i);
                let before_right = edge(original[right].tri, j);
                let after_left = edge(mapped[left].tri, i);
                let after_right = edge(mapped[right].tri, j);
                if after_left == [after_right[1], after_right[0]]
                    && before_left.iter().copied().collect::<HashSet<_>>()
                        != before_right.iter().copied().collect::<HashSet<_>>()
                {
                    return true;
                }
            }
        }
    }
    false
}

fn dedup_faces(faces: &[Face]) -> (Vec<Face>, Vec<[u32; 2]>) {
    dedup_faces_with_union(
        faces,
        &UnionFind::new(
            faces
                .iter()
                .flat_map(|f| f.tri)
                .max()
                .map_or(0, |v| v as usize + 1),
        ),
    )
}
fn dedup_faces_with_union(faces: &[Face], union: &UnionFind) -> (Vec<Face>, Vec<[u32; 2]>) {
    let mut seen = BTreeMap::<[u32; 3], u32>::new();
    let mut kept = Vec::new();
    let mut rem = Vec::new();
    for face in faces {
        let tri = face.tri.map(|v| union.root_const(v));
        let mut key = tri;
        key.sort_unstable();
        if let Some(&r) = seen.get(&key) {
            rem.push([r, face.id]);
        } else {
            seen.insert(key, face.id);
            kept.push(Face { id: face.id, tri });
        }
    }
    (kept, rem)
}
fn face_redirect(pairs: &[[u32; 2]]) -> HashMap<u32, u32> {
    let mut m = HashMap::new();
    for &[r, d] in pairs {
        m.insert(d, r);
    }
    m
}
fn resolve_face(m: &HashMap<u32, u32>, mut f: u32) -> u32 {
    let mut seen = HashSet::new();
    while let Some(&n) = m.get(&f) {
        if !seen.insert(f) {
            break;
        }
        f = n;
    }
    f
}

fn split_fans(mesh: &Mesh, faces: &[Face]) -> Result<(CornerFans, FanOutputs), Fault> {
    let corners: Vec<(u32, u32)> = faces
        .iter()
        .flat_map(|f| (0..3).map(move |l| (f.id * 3 + l as u32, f.tri[l])))
        .collect();
    let mut cu = UnionFind::new(
        corners
            .iter()
            .map(|(c, _)| *c as usize + 1)
            .max()
            .unwrap_or(0),
    );
    let mut edges = BTreeMap::<[u32; 2], Vec<EdgeIncidence>>::new();
    let mut by_id = BTreeMap::<u32, Face>::new();
    for f in faces {
        by_id.insert(f.id, *f);
        for l in 0..3 {
            let from = f.tri[l];
            let to = f.tri[(l + 1) % 3];
            edges
                .entry([from.min(to), from.max(to)])
                .or_default()
                .push(EdgeIncidence {
                    face: f.id,
                    local: l,
                    from,
                    to,
                });
        }
    }

    // Ordinary manifold links define the shell sectors that must stay
    // together when one edge has three or more incidences. The current
    // non-manifold edge is omitted from this graph so its own pairing cannot
    // be decided by row order.
    let mut manifold_links = BTreeMap::<u32, BTreeSet<u32>>::new();
    for inc in edges.values() {
        if inc.len() != 2 || inc[0].from != inc[1].to || inc[0].to != inc[1].from {
            continue;
        }
        let a = inc[0].face;
        let b = inc[1].face;
        manifold_links.entry(a).or_default().insert(b);
        manifold_links.entry(b).or_default().insert(a);
        let ac0 = a * 3 + inc[0].local as u32;
        let ac1 = a * 3 + ((inc[0].local + 1) % 3) as u32;
        let bc0 = b * 3 + inc[1].local as u32;
        let bc1 = b * 3 + ((inc[1].local + 1) % 3) as u32;
        cu.join(ac0, bc1);
        cu.join(ac1, bc0);
    }

    let mut components = BTreeMap::<u32, u32>::new();
    let mut next_component = 0;
    for &face in by_id.keys() {
        if components.contains_key(&face) {
            continue;
        }
        let mut stack = vec![face];
        components.insert(face, next_component);
        while let Some(current) = stack.pop() {
            if let Some(neighbors) = manifold_links.get(&current) {
                for &neighbor in neighbors {
                    if components.insert(neighbor, next_component).is_none() {
                        stack.push(neighbor);
                    }
                }
            }
        }
        next_component += 1;
    }

    for inc in edges.values_mut() {
        if inc.len() <= 2 {
            continue;
        }
        inc.sort_unstable_by_key(|e| (e.face, e.local));
        let mut opts = Vec::new();
        for i in 0..inc.len() {
            for j in i + 1..inc.len() {
                if inc[i].from == inc[j].to && inc[i].to == inc[j].from {
                    let a = by_id.get(&inc[i].face).ok_or(Fault::InvalidField)?;
                    let b = by_id.get(&inc[j].face).ok_or(Fault::InvalidField)?;
                    let na = face_normal(mesh, a.tri)?;
                    let nb = face_normal(mesh, b.tri)?;
                    let den = norm(na) * norm(nb);
                    let score = if den == 0.0 {
                        0.0
                    } else {
                        (na[0] * nb[0] + na[1] * nb[1] + na[2] * nb[2]).abs() / den
                    };
                    let same_sector = components.get(&inc[i].face) == components.get(&inc[j].face);
                    opts.push((!same_sector, score, inc[i], inc[j]));
                }
            }
        }
        opts.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.face.cmp(&b.2.face))
                .then_with(|| a.2.local.cmp(&b.2.local))
                .then_with(|| a.3.face.cmp(&b.3.face))
                .then_with(|| a.3.local.cmp(&b.3.local))
        });
        let mut paired = HashSet::new();
        for (_, _, a, b) in opts {
            if paired.contains(&(a.face, a.local)) || paired.contains(&(b.face, b.local)) {
                continue;
            }
            paired.insert((a.face, a.local));
            paired.insert((b.face, b.local));
            let ac0 = a.face * 3 + a.local as u32;
            let ac1 = a.face * 3 + ((a.local + 1) % 3) as u32;
            let bc0 = b.face * 3 + b.local as u32;
            let bc1 = b.face * 3 + ((b.local + 1) % 3) as u32;
            cu.join(ac0, bc1);
            cu.join(ac1, bc0);
        }
    }
    let mut by = BTreeMap::<(u32, u32), usize>::new();
    let mut outputs = BTreeMap::<u32, Vec<u32>>::new();
    let mut cf = HashMap::new();
    for (c, v) in corners {
        let fan = cu.root_const(c);
        let idx = *by.entry((v, fan)).or_insert_with(|| {
            let o = outputs.entry(v).or_default();
            let i = o.len();
            o.push(u32::MAX);
            i
        });
        cf.insert(c, (v, idx));
    }
    Ok((cf, outputs))
}

fn build_mesh(
    mesh: &Mesh,
    faces: &[Face],
    appended: &[u32],
    used: &HashSet<u32>,
) -> Result<Mesh, Fault> {
    let mut columns: MeshColumns = mesh.columns.clone();
    let mut source: MeshSource = (*mesh.source).clone();
    for &p in appended {
        append_vertex(mesh, &mut columns, &mut source, p)?;
    }
    for f in faces {
        for l in 0..3 {
            columns
                .corner_vertices
                .set((f.id * 3 + l as u32) as usize, f.tri[l])?;
        }
    }
    let mut result = Mesh::new(columns).map_err(|error| match error {
        crate::LayoutError::Storage(e) => Fault::Storage(e),
        _ => Fault::InvalidField,
    })?;
    result.source = Arc::new(source);
    result.materials = mesh.materials.clone();
    result.glb_resources = mesh.glb_resources.clone();
    result.nodes = mesh.nodes.clone();
    result.normals_edited = mesh.normals_edited;
    result.marked = mesh.marked.clone();
    result.repair_marked = mesh.repair_marked.clone();
    let keep: HashSet<u32> = faces.iter().map(|f| f.id).collect();
    for f in 0..(mesh.columns.corner_vertices.len() / 3) as u32 {
        if !keep.contains(&f) {
            result.delete_face(f)?;
        }
    }
    for v in 0..result.columns.positions[0].len() as u32 {
        if !used.contains(&v) {
            result.delete_vertex(v)?;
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
    for (c, v) in columns.positions.iter_mut().zip(position) {
        c.extend_from_slice(&[v])?;
    }
    if let Some(normals) = &mut columns.vertex_normals {
        let value = mesh.vertex_normal(parent)?.ok_or(Fault::InvalidField)?;
        for (c, v) in normals.iter_mut().zip(value) {
            c.extend_from_slice(&[v])?;
        }
    }
    if let Some(rgb) = &mut columns.vertex_rgb {
        let value = mesh.vertex_rgb(parent)?.ok_or(Fault::InvalidField)?;
        rgb.extend_from_slice(&[u32::from_le_bytes([value[0], value[1], value[2], 0])])?;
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
            obj.append_position(xyz)?;
        }
        if let Some(pos) = &mut source.positions {
            let stored = xyz.map(|x| x as f32);
            if !stored.iter().all(|v| v.is_finite()) {
                return Err(Fault::InvalidField);
            }
            for (c, v) in pos.iter_mut().zip(stored) {
                c.extend_from_slice(&[v])?;
            }
        }
    }
    if let Some(normals) = &mut source.normals {
        let value = mesh.vertex_normal(parent)?.ok_or(Fault::InvalidField)?;
        let value = tx
            .world_to_source_normal(value.map(f64::from))
            .map_err(|_| Fault::InvalidField)?;
        for (c, v) in normals.iter_mut().zip(value.map(|v| v as f32)) {
            c.extend_from_slice(&[v])?;
        }
    }
    let _ = row_count(columns.positions[0].len()).map_err(|_| Fault::ResourceLimit)?;
    Ok(())
}
