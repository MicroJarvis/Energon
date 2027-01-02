use super::*;

impl Patch {
    pub(super) fn round(&mut self) -> Result<(), Fault> {
        // Freeze only the ordering. Every proposal looks up both oriented
        // sides again. New edges enter the next stage or the next round.
        let mut long: Vec<_> = self
            .edges()
            .into_iter()
            .filter_map(|e| {
                let d = if self.metric.is_some() {
                    self.metric_ratio(e)
                } else {
                    self.length(e)
                };
                let long = if self.metric.is_some() {
                    self.edge_is_long(e)
                } else {
                    d > self.high()
                };
                long.then_some((d, e))
            })
            .collect();
        if self.metric.is_some() {
            long.sort_unstable_by_key(|(_, edge)| {
                CandidateKey::new(0, OperationKind::Split, [edge[0] as u32, edge[1] as u32])
            });
        } else {
            long.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        }
        for (_, e) in long {
            self.split(e)?;
        }
        let mut short: Vec<_> = self
            .edges()
            .into_iter()
            .filter_map(|e| {
                let d = if self.metric.is_some() {
                    self.metric_ratio(e)
                } else {
                    self.length(e)
                };
                let short = if self.metric.is_some() {
                    self.edge_is_short(e)
                } else {
                    d < self.low()
                };
                short.then_some((d, e))
            })
            .collect();
        if self.metric.is_some() {
            short.sort_unstable_by_key(|(_, edge)| {
                CandidateKey::new(0, OperationKind::Collapse, [edge[0] as u32, edge[1] as u32])
            });
        } else {
            short.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        }
        for (_, [a, b]) in short {
            let (u, v) = if self.vertices[a].fan.len() < self.vertices[b].fan.len() {
                (b, a)
            } else {
                (a, b)
            };
            if !self.midpoint(u, v)? && !self.collapse(u, v) {
                self.collapse(v, u);
            }
        }
        for e in self.edges() {
            self.flip(e);
        }
        for v in 0..self.vertices.len() {
            self.smooth(v)?;
        }
        Ok(())
    }

    fn split(&mut self, e @ [a, b]: Edge) -> Result<(), Fault> {
        let Some(sides) = self.pair(e) else {
            return Ok(());
        };
        if self.metric.is_some() {
            if !self.edge_is_long(e) {
                return Ok(());
            }
        } else if self.length(e) <= self.high() {
            return Ok(());
        }
        if self.vertices.len() >= MAX_VERTICES
            || self.faces.len() + 2 > MAX_FACES
            || sides
                .iter()
                .any(|(_, f)| self.vertices[f.ids[2]].fan.len() >= MAX_FAN)
        {
            return Err(Fault::ResourceLimit);
        }
        let p = rounded(scale(add(self.point(a), self.point(b)), 0.5));
        let fixed = self.marked(e);
        let planar = sides.iter().all(|(_, f)| self.planar(*f, p));
        if fixed
            && (!planar
                || !intersection::collinear(
                    stored(self.point(a)),
                    stored(self.point(b)),
                    stored(p),
                ))
        {
            return Ok(());
        }
        let [(_, left), (_, right)] = sides;
        let w = [0.5, 0.5, 0.];
        let mut mid = [self.sample(left, w)?, self.sample(right, w)?];
        let mut vertex = self.sample_vertex(left, w, p)?;
        vertex.fixed = fixed;
        let v = self.vertices.len();
        self.vertices.push(vertex);
        let base = self.corners.len();
        self.corners.extend_from_slice(&mid);
        let children = std::array::from_fn::<_, 2, _>(|i| {
            let (_, f) = sides[i];
            let [a, b, c] = f.ids;
            let [x, y, z] = f.corners;
            [
                Face {
                    ids: [a, v, c],
                    corners: [x, base + i, z],
                    ..f
                },
                Face {
                    ids: [v, b, c],
                    corners: [base + i, y, z],
                    ..f
                },
            ]
        });
        let curved_safe = planar
            || sides.iter().all(|(_, f)| {
                unit(area(self.points(*f))).is_some_and(|n| {
                    self.clear_path(scale(add(self.point(a), self.point(b)), 0.5), p, n)
                }) && self.swept([a, b, f.ids[2], v], &sides.map(|(row, _)| row))
            });
        if !curved_safe
            || (0..2).any(|i| {
                children[i]
                    .iter()
                    .any(|&child| !self.valid(sides[i].1, child))
            })
        {
            self.vertices.pop();
            self.corners.truncate(base);
            return Ok(());
        }
        self.split_refs(left, right, &mut mid)?;
        for (i, (row, f)) in sides.into_iter().enumerate() {
            self.corners[base + i].refs = mid[i].refs;
            let [x, y, _] = f.ids;
            if let Some(flags) = self.marks.remove(&[x, y]) {
                self.marks.insert([x, v], flags);
                self.marks.insert([v, y], flags);
            }
            self.invalid_faces.insert(f.parent as u32);
            self.replace(row, children[i][0]);
            self.replace(self.faces.len(), children[i][1]);
        }
        if !planar {
            self.protect_creases(children.into_iter().flatten());
        }
        self.report.splits += 1;
        Ok(())
    }

    // Full link condition. The common link must consist of precisely the
    // opposite tips and no edge (the latter excludes the tetrahedron).
    fn link(&self, a: usize, b: usize, tips: Edge) -> bool {
        let fan = &self.vertices[a].fan;
        let adjacent = |v| self.side(b, v).is_some() || self.side(v, b).is_some();
        for &i in fan {
            let Some(f) = self.faces[i].at(a) else {
                return false;
            };
            let [_, x, y] = f.ids;
            if x != b && !tips.contains(&x) && adjacent(x) {
                return false;
            }
            if x != b
                && y != b
                && self.vertices[b].fan.iter().any(|&j| {
                    let ids = self.faces[j].ids;
                    ids.contains(&x) && ids.contains(&y)
                })
            {
                return false;
            }
        }
        true
    }

    fn collapse(&mut self, a: usize, b: usize) -> bool {
        if self.vertices[a].fixed
            || self.vertices[a].fan.is_empty()
            || (self.metric.is_some() && !self.edge_is_short([a, b]))
            || (self.metric.is_none() && self.length([a, b]) >= self.low())
            || self.vertices[a].fan.len() + self.vertices[b].fan.len() > MAX_FAN
        {
            return false;
        }
        let Some([(_, left), (_, right)]) = self.pair([a, b]) else {
            return false;
        };
        let tips = [left.ids[2], right.ids[2]];
        if !self.link(a, b, tips) {
            return false;
        }
        let p = self.point(b);
        let Some(n) = unit(area(self.points(left))) else {
            return false;
        };
        let mut planar = true;
        let mut edits = Vec::new();
        for &i in &self.vertices[a].fan {
            let Some(f) = self.faces[i].at(a) else {
                return false;
            };
            planar &= self.planar(left, self.point(f.ids[1]));
            if !f.selected {
                return false;
            }
            if f.ids.contains(&b) {
                edits.push((i, Face { live: false, ..f }));
            } else {
                let [_, x, y] = f.ids;
                if [x, y].iter().any(|&id| {
                    !tips.contains(&id)
                        && if self.metric.is_some() {
                            self.edge_is_long([b, id])
                        } else {
                            self.length([b, id]) > self.high()
                        }
                }) {
                    return false;
                }
                let new = Face {
                    ids: [b, x, y],
                    corners: [left.corners[1], f.corners[1], f.corners[2]],
                    ..f
                };
                if !self.valid(f, new) {
                    return false;
                }
                edits.push((i, new));
            }
        }
        if !self.clear(a, p, n) || (!planar && !self.curved_collapse(a, b, n, &edits)) {
            return false;
        }
        for &(i, f) in &edits {
            self.replace(i, f);
        }
        if !planar {
            self.protect_creases(edits.into_iter().map(|(_, f)| f));
        }
        self.merged.extend([a as u32, b as u32]);
        self.vertices[a].live = false;
        self.report.collapses += 1;
        true
    }

    // Symmetric alternative for a dense strip where either endpoint
    // would force a long edge. Both stars must be free, on the same
    // support and clear throughout the motion.
    fn midpoint(&mut self, a: usize, b: usize) -> Result<bool, Fault> {
        if self.vertices[a].fixed
            || self.vertices[b].fixed
            || (self.metric.is_some() && !self.edge_is_short([a, b]))
            || (self.metric.is_none() && self.length([a, b]) >= self.low())
            || self.vertices[a].fan.len() + self.vertices[b].fan.len() > MAX_FAN
        {
            return Ok(false);
        }
        let Some([(_, left), (_, right)]) = self.pair([a, b]) else {
            return Ok(false);
        };
        if !self.link(a, b, [left.ids[2], right.ids[2]]) {
            return Ok(false);
        }
        let Some(n) = unit(add(area(self.points(left)), area(self.points(right)))) else {
            return Ok(false);
        };
        let mut edits = Vec::new();
        let mut planar = true;
        for (from, to) in [(a, b), (b, a)] {
            for &i in &self.vertices[from].fan {
                let Some(f) = self.faces[i].at(from) else {
                    return Ok(false);
                };
                if !f.selected {
                    return Ok(false);
                }
                planar &= self.planar(left, self.point(f.ids[1]));
                let live = !f.ids.contains(&to);
                if live || from == a {
                    edits.push((i, Face { live, ..f }));
                }
            }
        }
        let mid = scale(add(self.point(a), self.point(b)), 0.5);
        let (corner, attrs) = if planar && self.planar(left, rounded(mid)) {
            let w = [0.5, 0.5, 0.];
            (
                self.sample(left, w)?,
                self.sample_vertex(left, w, rounded(mid))?,
            )
        } else {
            planar = false;
            let Some(projected) = self.project(left.parent, mid, n)? else {
                return Ok(false);
            };
            projected
        };
        let q = attrs.point;
        if edits.iter().any(|(_, f)| {
            f.live
                && f.ids[1..]
                    .iter()
                    .any(|&v| norm(sub(self.point(v), q)) > self.high())
        }) || !self.clear(a, q, n)
            || !self.clear(b, q, n)
            || !self.relocate(b, edits, n, planar, corner, attrs)
        {
            return Ok(false);
        }
        self.merged.extend([a as u32, b as u32]);
        self.vertices[a].live = false;
        self.report.collapses += 1;
        Ok(true)
    }

    // Edits are rotated so the moving endpoint comes first. The two
    // disappearing faces of a contraction occur exactly once, flagged dead.
    // Validate against unmodified old positions and attributes using a
    // temporary vertex. Neither the live fans nor BVH see the proposal.
    fn relocate(
        &mut self,
        keep: usize,
        mut edits: Vec<(usize, Face)>,
        n: Point,
        planar: bool,
        corner: Corner,
        attrs: Vertex,
    ) -> bool {
        let tip = self.vertices.len();
        let row = self.corners.len();
        let q = attrs.point;
        let normal = attrs.normal;
        let rgb = attrs.rgb;
        self.vertices.push(attrs);
        self.corners.push(corner);
        let safe = (planar || self.swept_disk(&edits, keep, tip, n))
            && edits.iter().all(|&(_, old)| {
                if !old.live {
                    return true;
                }
                let mut new = old;
                new.ids[0] = tip;
                new.corners[0] = row;
                dot(area(self.points(new)), n) > 0. && self.valid(old, new)
            });
        self.vertices.pop();
        let Some(value) = self.corners.pop() else {
            return false;
        };
        if !safe {
            return false;
        }
        let v = &mut self.vertices[keep];
        v.point = q;
        v.normal = normal;
        v.rgb = rgb;
        for (i, f) in &mut edits {
            // Each live corner belongs to one endpoint. Reuse its slot
            // across rounds, including corners shared by split children.
            if f.live {
                self.corners[f.corners[0]].clone_from(&value);
            }
            if f.live && f.ids[0] == keep {
                self.refit(*i, *f);
            } else {
                if f.live {
                    f.ids[0] = keep;
                }
                self.replace(*i, *f);
            }
        }
        if !planar {
            self.protect_creases(edits.into_iter().map(|(_, f)| f));
        }
        true
    }

    fn flip(&mut self, e @ [a, b]: Edge) {
        let Some([(i, l), (j, r)]) = self.pair(e) else {
            return;
        };
        let [c, d] = [l.ids[2], r.ids[2]];
        if self.marked(e)
            || self.side(c, d).is_some()
            || self.side(d, c).is_some()
            || !self.in_range(self.length([c, d]))
        {
            return;
        }
        // Only free interior vertices contribute to the squared valence
        // error. Reject ties to exclude flip cycles.
        let mut delta = 0;
        for (id, change) in [(a, -1), (b, -1), (c, 1), (d, 1)] {
            let v = &self.vertices[id];
            if v.fan.len() >= MAX_FAN {
                return;
            }
            if !v.fixed {
                delta += 2 * change * (v.fan.len() as i32 - 6) + 1;
            }
        }
        if delta >= 0 {
            return;
        }
        let [x, y, z] = l.corners;
        let w = r.corners[2];
        let left = Face {
            ids: [c, a, d],
            corners: [z, x, w],
            ..l
        };
        let right = Face {
            ids: [d, b, c],
            corners: [w, y, z],
            ..r
        };
        let planar = self.planar(l, self.point(d));
        if self.valid(l, left)
            && self.valid(r, right)
            && self.valid(l, right)
            && self.valid(r, left)
            && (planar || self.swept([a, b, c, d], &[i, j]))
        {
            self.invalid_faces
                .extend([l.parent as u32, r.parent as u32]);
            self.replace(i, left);
            self.replace(j, right);
            if !planar {
                self.protect_creases([left, right]);
            }
            self.report.flips += 1;
        }
    }

    fn smooth(&mut self, v: usize) -> Result<(), Fault> {
        let vert = &self.vertices[v];
        if vert.fixed || vert.fan.is_empty() {
            return Ok(());
        }
        let mut fan: Vec<_> = vert
            .fan
            .iter()
            .filter_map(|&i| self.faces[i].at(v).map(|f| (i, f)))
            .collect();
        fan.sort_unstable_by_key(|(_, f)| f.ids);
        let Some(&(_, first)) = fan.first() else {
            return Ok(());
        };
        let p = vert.point;
        let mut normal = [0.; 3];
        let mut sum = [0.; 3];
        let mut weight = 0.;
        let mut planar = true;
        for &(_, f) in &fan {
            let pts @ [_, x, y] = self.points(f);
            planar &= self.planar(first, x);
            if !f.selected {
                return Ok(());
            }
            let n = area(pts);
            let w = norm(n);
            normal = add(normal, n);
            sum = add(sum, scale(add(sub(x, p), sub(y, p)), w));
            weight += 2. * w;
        }
        let Some(n) = unit(normal) else { return Ok(()) };
        let offset = scale(sum, 1. / weight);
        let tangent = sub(offset, scale(n, dot(n, offset)));
        let step = self
            .metric
            .as_ref()
            .map(|_| (0.6 * self.local_target(v) / self.target).clamp(0.1, 2.0))
            .unwrap_or(0.6);
        let proposal = add(p, scale(tangent, step));
        if norm(sub(proposal, p)) < self.target * 1e-4 {
            return Ok(());
        }
        let (corner, attrs) = if planar && self.planar(first, rounded(proposal)) {
            let q = rounded(proposal);
            let Some((sample, w)) = fan
                .iter()
                .find_map(|&(_, f)| barycentric(self.points(f), q).map(|w| (f, w)))
            else {
                return Ok(());
            };
            (self.sample(sample, w)?, self.sample_vertex(sample, w, q)?)
        } else {
            planar = false;
            let Some(projected) = self.project(first.parent, proposal, n)? else {
                return Ok(());
            };
            projected
        };
        let q = attrs.point;
        let bad = |pos: Point| {
            fan.iter()
                .filter(|(_, f)| !self.in_range(norm(sub(pos, self.point(f.ids[1])))))
                .count()
        };
        // Reprojection must not trade a short edge for an overlong one.
        if !planar
            && fan.iter().any(|(_, f)| {
                let x = self.point(f.ids[1]);
                norm(sub(q, x)) > self.high() && norm(sub(p, x)) <= self.high()
            })
        {
            return Ok(());
        }
        if norm(sub(q, p)) >= self.target * 1e-4
            && bad(q) <= bad(p)
            && self.clear(v, q, n)
            && self.relocate(v, fan, n, planar, corner, attrs)
        {
            self.report.moves += 1;
        }
        Ok(())
    }
}
