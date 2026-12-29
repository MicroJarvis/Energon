use super::*;
use crate::mesh_diagnostics::{
    Sets,
    intersection::{Face, Tree},
};

// Exact equality, no digest or revision shortcut. Inactive rows are absent
// from the live lists. Seams and attributes enter through N1 samples.
#[derive(PartialEq)]
pub(super) struct Reference {
    object: Option<ObjectHandle>,
    topology_ticket: u64,
    origin: Point,
    points: Vec<Point>,
    live: Vec<u32>,
    faces: Vec<(u32, [u32; 3])>,
    mode: Mode,
    radius: f64,
    controls: Vec<u32>,
    fixed: Vec<u32>,
    weights: Vec<f64>,
}

fn area([a, b, c]: [Point; 3]) -> Point {
    cross(sub(b, a), sub(c, a))
}
fn quality(p: [Point; 3]) -> bool {
    let [a, b, c] = p;
    let longest = [sub(b, a), sub(c, a), sub(c, b)]
        .map(norm)
        .into_iter()
        .fold(0., f64::max);
    norm(area(p)) > 1e-8 * longest * longest
}

impl Reference {
    pub(super) fn read(
        object: Option<ObjectHandle>,
        mesh: &Mesh,
        spec: Constraints<'_>,
    ) -> Result<Self> {
        let field = WeightField::mesh(mesh, spec)?;
        let n = mesh.columns().positions[0].len();
        let mut points = vec![[0.; 3]; n];
        let mut weights = vec![0.; n];
        let live: Vec<_> = mesh.vertices().iter()?.collect();
        for &r in &live {
            points[r as usize] = mesh
                .position(r)?
                .map(|v| if v == 0. { 0. } else { v as f64 });
            weights[r as usize] = field.sample(r)?.weight;
        }
        let mut faces = Vec::with_capacity(mesh.faces().count()?);
        for f in mesh.faces().iter()? {
            let ids = mesh.triangle(f)?;
            for r in ids {
                mesh.vertices().require_active(r)?;
            }
            faces.push((f, ids));
        }
        let mut controls = spec.controls.to_vec();
        controls.sort_unstable();
        if controls.windows(2).any(|p| p[0] == p[1]) {
            return Err(Error::BadTargets);
        }
        let mut fixed = spec.fixed.to_vec();
        fixed.sort_unstable();
        fixed.dedup();
        Ok(Self {
            object,
            // Independent Mesh::new calls have different tickets. Cloning
            // and position-only edits preserve this lineage.
            topology_ticket: mesh.stamp.revisions().1,
            origin: mesh.source_transform().origin_shift(),
            points,
            live,
            faces,
            mode: spec.mode,
            radius: spec.radius_m,
            controls,
            fixed,
            weights,
        })
    }

    pub(super) fn build(self) -> Result<System> {
        let n = self.points.len();
        let mut components = Sets::new(n);
        let positive = |r: u32| self.weights[r as usize] > 0.;
        for &(_, ids) in &self.faces {
            for [a, b] in edges(ids) {
                if positive(a) && positive(b) {
                    components.join(a, b);
                }
            }
        }
        // Euclidean support may reach an unrelated sheet. Never seed such
        // an island, nor propagate through a zero-weight vertex.
        let mut seeded = vec![false; n];
        for &r in &self.controls {
            seeded[components.root(r) as usize] = true;
        }
        let mut groups = BTreeMap::<u32, Vec<[u32; 3]>>::new();
        for &(f, ids) in &self.faces {
            // All positive vertices of a triangle were joined above.
            let Some(row) = ids.into_iter().find(|&r| positive(r)) else {
                continue;
            };
            let root = components.root(row);
            if seeded[root as usize] {
                if !quality(ids.map(|r| self.points[r as usize])) {
                    return Err(Error::InvalidFace(f));
                }
                groups.entry(root).or_default().push(ids);
            }
        }
        for &r in &self.controls {
            if !groups.contains_key(&components.root(r)) {
                return Err(Error::Underconstrained(r));
            }
        }
        let mut local = vec![0; n];
        let mut budget = factor::Budget::default();
        let patches = groups
            .into_values()
            .map(|faces| self.patch(faces, &mut local, &mut budget))
            .collect::<Result<_>>()?;
        Ok(System {
            reference: self,
            patches,
        })
    }

    fn patch(
        &self,
        patch: Vec<[u32; 3]>,
        local: &mut [usize],
        budget: &mut factor::Budget,
    ) -> Result<Patch> {
        let mut rows = patch.as_flattened().to_vec();
        rows.sort_unstable();
        rows.dedup();
        let hard = |r: u32| matches!(self.weights[r as usize], 0. | 1.);
        // Geometric order fixes reduction and elimination order under row
        // and triangle permutations, including rotations of corner lists.
        rows.sort_unstable_by(|&a, &b| {
            hard(a).cmp(&hard(b)).then_with(|| {
                self.points[a as usize]
                    .iter()
                    .zip(self.points[b as usize])
                    .map(|(x, y)| x.total_cmp(&y))
                    .find(|o| !o.is_eq())
                    .unwrap_or(a.cmp(&b))
            })
        });
        let free = rows.partition_point(|&r| !hard(r));
        for (i, &r) in rows.iter().enumerate() {
            local[r as usize] = i;
        }
        let rest: Vec<_> = rows.iter().map(|&r| self.points[r as usize]).collect();
        let mut weights = BTreeMap::new();
        for face in patch {
            let mut ids = face.map(|r| local[r as usize]);
            ids.sort_unstable();
            for _ in 0..3 {
                let [a, b, c] = ids;
                let (u, v) = (sub(rest[a], rest[c]), sub(rest[b], rest[c]));
                let cot = dot(u, v) / norm(cross(u, v));
                let entry = weights.entry((a.min(b), a.max(b))).or_insert(0.);
                *entry += 0.5 * cot;
                ids.rotate_left(1);
            }
        }
        let mut adjacency = vec![Vec::new(); rows.len()];
        for ((i, j), cot) in weights {
            let [wi, wj] = [i, j].map(|k| self.weights[rows[k] as usize]);
            let w = cot.max(1e-3) * (1. + 0.5 * (wi + wj));
            adjacency[i].push((j, w));
            adjacency[j].push((i, w));
        }
        let factor = Factor::build(&adjacency, free, budget)?;
        Ok(Patch {
            rows,
            rest,
            adjacency,
            free,
            factor,
        })
    }
}

fn edges([a, b, c]: [u32; 3]) -> [[u32; 2]; 3] {
    [[a, b], [b, c], [c, a]]
}

impl Patch {
    pub(super) fn displacements(
        &self,
        reference: &Reference,
        targets: &BTreeMap<u32, Point>,
    ) -> Result<Vec<Point>> {
        let mut u = vec![[0.; 3]; self.rows.len()];
        for (i, &row) in self.rows.iter().enumerate().skip(self.free) {
            if reference.weights[row as usize] == 1. {
                // Coincident Euclidean samples have the same hard target.
                let mut matching = targets
                    .iter()
                    .filter(|&(&r, _)| reference.points[r as usize] == self.rest[i]);
                u[i] = match reference.mode {
                    Mode::Geodesic => *targets.get(&row).ok_or(Error::BadTargets)?,
                    Mode::Euclidean => {
                        let (_, &first) = matching.next().ok_or(Error::BadTargets)?;
                        if matching.any(|(_, d)| *d != first) {
                            return Err(weight_field::Error::Conflict(row).into());
                        }
                        first
                    }
                };
            }
        }
        self.initialize(reference, &mut u)?;
        Ok(u)
    }

    // Three non-collinear hard points remove the rigid null modes. Seed
    // exact rigid drags with their polar fit; otherwise blend using N1.
    fn initialize(&self, reference: &Reference, u: &mut [Point]) -> Result<()> {
        let bad = Error::Underconstrained(self.rows[0]);
        let pins = self.free..self.rows.len();
        if pins.len() < 3 {
            return Err(bad);
        }
        let first = self.free;
        let origin = self.rest[first];
        let mut covariance = [[0.; 3]; 3];
        let mut translation = [0.; 3];
        let mut count = 0;
        let mut size = 0f64;
        for i in pins.clone() {
            let p = sub(self.rest[i], origin);
            size = size.max(norm(p));
            accumulate(&mut covariance, add(p, sub(u[i], u[first])), p, 1.);
            if reference.weights[self.rows[i] as usize] == 1. {
                translation = add(translation, u[i]);
                count += 1;
            }
        }
        if count == 0 {
            return Err(bad);
        }
        let rotation = polar(covariance).map_err(|_| bad)?;
        let offset = u[first];
        let rigid = |i: usize| {
            let p = sub(self.rest[i], origin);
            add(offset, sub(apply(rotation, p), p))
        };
        let exact = pins
            .into_iter()
            .all(|i| norm(sub(rigid(i), u[i])) <= 1e-12 * size);
        for (i, value) in u.iter_mut().enumerate().take(self.free) {
            *value = if exact {
                rigid(i)
            } else {
                scale(
                    translation,
                    reference.weights[self.rows[i] as usize] / count as f64,
                )
            };
        }
        Ok(())
    }

    pub(super) fn append_edits(
        &self,
        reference: &Reference,
        u: &[Point],
        edits: &mut Vec<(u32, [f32; 3])>,
    ) -> Result<()> {
        for (i, &r) in self.rows.iter().enumerate() {
            if reference.weights[r as usize] == 0. {
                continue;
            }
            let target = add(self.rest[i], u[i]);
            let stored = target.map(|x| x as f32);
            let rounded = stored.map(f64::from);
            if !stored.into_iter().all(f32::is_finite)
                || (reference.weights[r as usize] == 1.
                    && norm(sub(sub(rounded, self.rest[i]), u[i])) > 0.0002)
            {
                return Err(Error::Precision(r));
            }
            if rounded != self.rest[i] {
                edits.push((r, stored));
            }
        }
        Ok(())
    }
}

impl Reference {
    // Check all patches together: independent motion can still collide.
    pub(super) fn validate(&self, edits: &[(u32, [f32; 3])]) -> Result<()> {
        if edits.is_empty() {
            return Ok(());
        }
        let mut points = self.points.clone();
        for &(r, p) in edits {
            points[r as usize] = p.map(f64::from);
        }
        let mut moving = Vec::new();
        let mut obstacles = Vec::new();
        for &(f, ids) in &self.faces {
            let old = ids.map(|r| self.points[r as usize]);
            let new = ids.map(|r| points[r as usize]);
            let stored = new.map(|p| p.map(|x| x as f32));
            let face = Face::new(f, ids, stored);
            if old == new {
                obstacles.push(face.unwrap_or_else(|| Face::obstacle(f, ids, stored)));
            } else {
                if !quality(new) || dot(area(old), area(new)) <= 0. {
                    return Err(Error::Fold(f));
                }
                moving.push((f, face.ok_or(Error::Fold(f))?));
            }
        }
        let tree = Tree::new(obstacles);
        let mut changed = Vec::with_capacity(moving.len());
        for (f, face) in moving {
            if tree.hits(&face) {
                return Err(Error::Intersection(f));
            }
            changed.push(face);
        }
        let mut collision = None;
        Tree::new(changed).visit_pairs(|a, _| {
            collision = Some(a);
            false
        });
        if let Some(f) = collision {
            return Err(Error::Intersection(f));
        }
        Ok(())
    }
}
