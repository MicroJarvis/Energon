use super::*;

type Key = [u32; 3];

pub(super) struct Surface {
    pub rows: Vec<u32>,
    pub corners: Vec<u32>,
    pub points: Vec<Point>,
    pub twin: Vec<Option<u32>>,
    pub fans: BTreeMap<u32, Vec<u32>>,
    pub obj_scopes: [bool; 2],
    boundary: Vec<u32>,
    blocked: BTreeSet<u32>,
    winding: BTreeSet<u32>,
}

pub(super) struct Loop {
    pub record: Boundary,
    pub selected: bool,
    pub issue: Option<&'static str>,
    // Source corner at each vertex, in patch winding.
    pub sources: Vec<u32>,
    key: Vec<[Key; 2]>,
}

impl Surface {
    pub fn vertex(&self, c: u32) -> u32 {
        self.corners[c as usize]
    }
    pub fn triangle(&self, f: u32) -> Tri {
        [0, 1, 2].map(|i| self.vertex(3 * f + i))
    }
    pub fn position(&self, c: u32) -> Point {
        self.points[self.vertex(c) as usize]
    }

    pub fn read(mesh: &Mesh) -> Result<Self, Fault> {
        let rows: Vec<_> = mesh.faces.iter()?.collect();
        let corners = read(&mesh.columns.corner_vertices)?;
        let mut points = vec![[0.; 3]; mesh.columns.positions[0].len()];
        for v in mesh.vertices.iter()? {
            let p = mesh.position(v)?;
            if !p.into_iter().all(f32::is_finite) {
                return Err(Fault::InvalidField);
            }
            points[v as usize] = p.map(canonical);
        }
        let mut obj_scopes = [false; 2];
        let mut edges = Vec::with_capacity(rows.len() * 3);
        for &f in &rows {
            if let Some(names) = mesh.obj_names(f)? {
                obj_scopes[0] |= names.object.is_some();
                obj_scopes[1] |= names.smoothing.is_some();
            }
            for c in 3 * f..3 * f + 3 {
                let a = corners[c as usize];
                let b = corners[next(c) as usize];
                edges.push(([a.min(b), a.max(b)], c));
            }
        }
        edges.sort_unstable();
        let mut boundary = Vec::new();
        let mut twin = vec![None; corners.len()];
        let mut fans = BTreeMap::<_, Vec<_>>::new();
        let mut blocked = BTreeSet::new();
        let mut winding = BTreeSet::new();
        for group in edges.chunk_by(|a, b| a.0 == b.0) {
            let [a, b] = group[0].0;
            match group {
                [(_, c)] if a != b => {
                    boundary.push(*c);
                    fans.entry(a).or_default();
                    fans.entry(b).or_default();
                }
                [(_, x), (_, y)] if x / 3 != y / 3 && a != b => {
                    if corners[*x as usize] == corners[*y as usize] {
                        winding.extend([a, b]);
                    } else {
                        twin[*x as usize] = Some(*y);
                        twin[*y as usize] = Some(*x);
                    }
                }
                _ => blocked.extend([a, b]),
            }
        }
        for &f in &rows {
            for c in 3 * f..3 * f + 3 {
                if let Some(fan) = fans.get_mut(&corners[c as usize]) {
                    fan.push(c);
                }
            }
        }
        Ok(Self {
            obj_scopes,
            rows,
            corners,
            points,
            twin,
            fans,
            boundary,
            blocked,
            winding,
        })
    }

    pub fn boundaries(&self, scope: &FillScope) -> Vec<Loop> {
        let mut adjacent = BTreeMap::<_, Vec<_>>::new();
        for &c in &self.boundary {
            for v in [self.vertex(c), self.vertex(next(c))] {
                adjacent.entry(v).or_default().push(c);
            }
        }
        let mut loops = Vec::new();
        while let Some((&seed, _)) = adjacent.first_key_value() {
            let mut stack = vec![seed];
            let mut vertices = Vec::new();
            let mut edges = Vec::new();
            let mut branched = false;
            while let Some(v) = stack.pop() {
                let Some(incident) = adjacent.remove(&v) else {
                    continue;
                };
                vertices.push(v);
                branched |= incident.len() != 2;
                for c in incident {
                    let (a, b) = (self.vertex(c), self.vertex(next(c)));
                    if a == v {
                        edges.push(c);
                        stack.push(b);
                    } else {
                        stack.push(a);
                    }
                }
            }
            let bits = |v: u32| self.points[v as usize].map(f32::to_bits);
            let mut key: Vec<_> = edges
                .iter()
                .map(|&c| {
                    let mut pair = [bits(self.vertex(c)), bits(self.vertex(next(c)))];
                    pair.sort_unstable();
                    pair
                })
                .collect();
            key.sort_unstable();
            // FNV-1a over a canonical undirected edge stream. Never use this
            // digest to resolve ties. Ambiguous IDs cannot authorize a cap.
            let mut digest = 0xcbf29ce484222325u64;
            for byte in key.iter().flatten().flatten().flat_map(|x| x.to_le_bytes()) {
                digest = (digest ^ u64::from(byte)).wrapping_mul(0x100000001b3);
            }
            let id = format!("h{digest:016x}");
            let selected = match scope {
                FillScope::List => false,
                FillScope::Vertices(set) => vertices.iter().all(|v| set.contains(v)),
                FillScope::Faces(set) => edges.iter().all(|c| set.contains(&(c / 3))),
                FillScope::Id(target) => id == *target,
            };
            let mut lo = [f32::INFINITY; 3];
            let mut hi = [f32::NEG_INFINITY; 3];
            for &v in &vertices {
                for (i, x) in self.points[v as usize].into_iter().enumerate() {
                    lo[i] = lo[i].min(x);
                    hi[i] = hi[i].max(x);
                }
            }
            vertices.sort_unstable_by_key(|&v| bits(v));
            let mut sources = Vec::new();
            let issue = if branched
                || vertices.len() < 3
                || vertices.iter().any(|v| self.blocked.contains(v))
            {
                Some("non_manifold")
            } else if vertices.windows(2).any(|p| bits(p[0]) == bits(p[1])) {
                Some("non_simple")
            } else if vertices.iter().any(|v| self.winding.contains(v)) {
                Some("winding_conflict")
            } else if edges.len() > LIMIT {
                Some("too_long")
            } else {
                let mut outgoing: BTreeMap<_, _> =
                    edges.iter().map(|&c| (self.vertex(next(c)), c)).collect();
                // At least three distinct geometric keys in this branch.
                let mut v = vertices[0];
                while let Some(c) = outgoing.remove(&v) {
                    sources.push(next(c));
                    v = self.vertex(c);
                }
                (sources.len() != edges.len()).then_some("winding_conflict")
            };
            let bounds = [lo, hi].map(|p| p.map(f32::to_bits));
            loops.push(Loop {
                record: Boundary {
                    id,
                    edges: edges.len(),
                    bounds,
                    status: FillStatus::Preserved,
                },
                selected,
                issue,
                sources,
                key,
            });
        }
        loops.sort_by(|a, b| a.key.cmp(&b.key).then(a.selected.cmp(&b.selected)));
        loops
    }
}
