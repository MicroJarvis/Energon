use super::*;

impl Surface {
    /// The link at an open vertex must be exactly one path. Start at the
    /// incoming boundary edge, then cross each outgoing interior half-edge.
    /// A second closed fan would otherwise escape the degree-two test.
    pub fn check_fans(&self, mesh: &Mesh, l: &Loop) -> Result<Option<&'static str>, StorageError> {
        let mut material = false;
        let mut seam = false;
        let mut normal = false;
        for &source in &l.sources {
            // The OBJ subset cannot clear an active object or restore
            // unspecified smoothing. Do not append a non-exportable scope.
            if let Some(start) = mesh.obj_names(source / 3)?
                && ((self.obj_scopes[0] && start.object.is_none())
                    || (self.obj_scopes[1] && start.smoothing.is_none()))
            {
                return Ok(Some("obj_scope_conflict"));
            }
            let v = self.vertex(source);
            let fan = &self.fans[&v];
            let mut visited = 0;
            let mut cursor = Some(source);
            while let Some(c) = cursor {
                visited += 1;
                if visited > fan.len() {
                    return Ok(Some("non_manifold"));
                }
                cursor = self.twin[c as usize].map(next);
            }
            if visited != fan.len() {
                return Ok(Some("non_manifold"));
            }
            let indices = mesh.obj_corner_indices(source)?;
            for &c in fan {
                let bits = mesh.seam_bits(c / 3)?;
                seam |= bits & ((1 << (c % 3)) | (1 << ((c + 2) % 3))) != 0;
                let other = mesh.obj_corner_indices(c)?;
                material |= mesh.face_material(c / 3)? != mesh.face_material(source / 3)?;
                seam |= indices.0 != other.0;
                normal |=
                    indices.1 != other.1 || mesh.corner_normal(c)? != mesh.corner_normal(source)?;
                for set in 0..mesh.columns.uv_sets.len() {
                    seam |= mesh.corner_uv(set, c)? != mesh.corner_uv(set, source)?;
                }
            }
        }
        Ok(if material {
            Some("material_conflict")
        } else if seam {
            Some("uv_seam")
        } else if normal {
            Some("normal_conflict")
        } else {
            None
        })
    }
}

/// Continuous components are computed independently for each UV set.
/// Different islands may occupy the same atlas coordinates. Only compare
/// overlaps within the chart whose boundary is being extended.
pub(super) struct Chart {
    uv: Vec<Point>,
    islands: Vec<u32>,
    spaces: BTreeMap<u32, Space>,
}

impl Chart {
    pub fn new(mesh: &Mesh, s: &Surface, set: &[Column<f32>; 2]) -> Result<Self, Fault> {
        let uv: Vec<_> = read(&set[0])?
            .into_iter()
            .zip(read(&set[1])?)
            .map(|(u, v)| [canonical(u), canonical(v), 0.])
            .collect();
        let mut groups = UnionFind::new(uv.len() / 3);
        let mut refs = vec![None; uv.len()];
        let mut material = vec![None; uv.len() / 3];
        for &f in &s.rows {
            material[f as usize] = mesh.face_material(f)?;
            for c in 3 * f..3 * f + 3 {
                refs[c as usize] = mesh.obj_corner_indices(c)?.0;
                if !uv[c as usize].into_iter().all(f32::is_finite) {
                    return Err(Fault::InvalidField);
                }
            }
        }
        let same = |a: u32, b: u32| {
            uv[a as usize] == uv[b as usize] && refs[a as usize] == refs[b as usize]
        };
        for (i, twin) in s.twin.iter().enumerate() {
            if let Some(j) = *twin
                && (i as u32) < j
                && material[i / 3] == material[j as usize / 3]
                && same(i as u32, next(j))
                && same(next(i as u32), j)
            {
                groups.join(i as u32 / 3, j / 3);
            }
        }
        let islands = (0..(uv.len() / 3) as u32).map(|f| groups.root(f)).collect();
        Ok(Self {
            uv,
            islands,
            spaces: BTreeMap::new(),
        })
    }

    fn points(&self, src: Tri) -> [Point; 3] {
        src.map(|c| self.uv[c as usize])
    }

    pub fn validate(&mut self, s: &Surface, l: &Loop, patch: &[Tri]) -> Option<Vec<Face>> {
        let &first = l.sources.first()?;
        let island = self.islands[first as usize / 3];
        let corners = |f: u32| [3 * f, 3 * f + 1, 3 * f + 2];
        let sign = side(self.points(corners(first / 3)));
        if sign == 0 {
            return None;
        }
        for &c in &l.sources {
            for &src in &s.fans[&s.vertex(c)] {
                if self.islands[src as usize / 3] != island
                    || side(self.points(corners(src / 3))) != sign
                {
                    return None;
                }
            }
        }
        if !self.spaces.contains_key(&island) {
            let mut faces = Vec::new();
            for &f in &s.rows {
                if self.islands[f as usize] == island {
                    faces.push(Face::new(f, s.triangle(f), self.points(corners(f)))?);
                }
            }
            self.spaces.insert(
                island,
                Space {
                    input: Index::new(faces),
                    added: Vec::new(),
                },
            );
        }
        let space = self.spaces.get(&island)?;
        let mut added = Vec::new();
        for &src in patch {
            let uv = self.points(src);
            if side(uv) != sign {
                return None;
            }
            let face = Face::new(0, src.map(|c| s.vertex(c)), uv)?;
            if space.blocked(&face) || added.iter().any(|p| face.hits(p)) {
                return None;
            }
            added.push(face);
        }
        Some(added)
    }

    pub fn accept(&mut self, source: u32, faces: Vec<Face>) -> Result<(), Fault> {
        let island = self.islands[source as usize / 3];
        self.spaces
            .get_mut(&island)
            .ok_or(Fault::InvalidPlan)?
            .added
            .extend(faces);
        Ok(())
    }
}
