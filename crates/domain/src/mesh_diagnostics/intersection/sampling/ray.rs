//! First positive material exit. Keep the exact ray (S + t D) / 3
//! through the centroid, D the unnormalised inward normal. A rounded
//! intersection point is never used for containment or event ordering.
mod exact;
use self::exact::{Exact, Vector, cross, diff, dot};
use super::{Bounds, EDGES, Face, Hit, Ordering, Shell, Surface, V, clean, from_fn, length, unit};

struct Parameter {
    n: Exact,
    d: Exact,
}
impl Parameter {
    fn new(n: Exact, d: Exact) -> Self {
        if d.sign().is_lt() {
            Self {
                n: Exact::new(0.).sub(&n),
                d: Exact::new(0.).sub(&d),
            }
        } else {
            Self { n, d }
        }
    }
    fn compare(&self, other: &Self) -> Ordering {
        self.n.mul(&other.d).sub(&other.n.mul(&self.d)).sign()
    }
}

#[derive(PartialEq)]
enum Feature {
    Interior,
    Edge([u32; 2]),
    Vertex(u32),
    Coplanar,
}

pub(super) struct Contact<'a> {
    face: &'a Face,
    t: Parameter,
    feature: Feature,
    exit: bool,
    covered: bool,
    shell: Shell,
}

pub(super) enum Outcome<'a> {
    Miss,
    Ambiguous,
    Exit(Hit<'a>, V, V),
}

struct Ray {
    s: Vector,
    d: Vector,
    slabs: [([f64; 2], [f64; 2]); 3],
}

impl Ray {
    fn new(face: &Face) -> Self {
        let [a, b, c] = face.xyz().map(|p| p.map(Exact::new));
        let s: Vector = from_fn(|i| a[i].clone().add(&b[i]).add(&c[i]));
        let d = cross(&diff(&c, &a), &diff(&b, &a));
        let slabs = from_fn(|i| (s[i].interval(), d[i].interval()));
        Self { s, d, slabs }
    }

    // Outward intervals, t >= 0. Never prune using a previously observed
    // distance: the remainder of its fan can lie in a different subtree.
    fn overlaps(&self, bounds: Bounds) -> bool {
        let (mut enter, mut leave) = (0_f64, f64::INFINITY);
        for i in 0..3 {
            let ([s0, s1], [d0, d1]) = self.slabs[i];
            let lo = 3. * f64::from(bounds.lo[i]);
            let hi = 3. * f64::from(bounds.hi[i]);
            if lo > s1 {
                if d1 <= 0. {
                    return false;
                }
                enter = enter.max(((lo - s1).next_down() / d1).next_down());
            }
            if hi < s0 {
                if d0 >= 0. {
                    return false;
                }
                enter = enter.max(((hi - s0).next_up() / d0).next_down());
            }
            if d0 > 0. {
                leave = leave.min(((hi - s0).next_up() / d0).next_up());
            } else if d1 < 0. {
                leave = leave.min(((lo - s1).next_down() / d1).next_up());
            }
            if enter > leave {
                return false;
            }
        }
        true
    }

    fn contact<'a>(&self, face: &'a Face, shell: Shell) -> Option<Contact<'a>> {
        // Relative positions 3A-S, 3B-S, 3C-S. Project each oriented
        // edge along D. Its exact zero identifies the shared feature.
        let p = face
            .xyz()
            .map(|a| from_fn(|i| Exact::new(3. * a[i]).sub(&self.s[i])));
        let n = cross(&diff(&p[1], &p[0]), &diff(&p[2], &p[0]));
        let denominator = dot(&n, &self.d);
        let numerator = dot(&n, &p[0]);
        let side = denominator.sign();
        if side.is_eq() {
            if !numerator.sign().is_eq() {
                return None;
            }
            return Some(Contact {
                face,
                shell,
                t: self.coplanar(&p, &n)?,
                feature: Feature::Coplanar,
                exit: false,
                covered: false,
            });
        }
        if !numerator.sign().is_eq() && numerator.sign() != side {
            return None;
        }
        let mut feature = Feature::Interior;
        let mut covered = true;
        for (i, j) in EDGES {
            let edge = dot(&self.d, &cross(&p[i], &p[j])).sign();
            if !edge.is_eq() {
                if edge != side {
                    return None;
                }
                continue;
            }
            let (a, b) = (face.ids[i], face.ids[j]);
            feature = match feature {
                Feature::Interior => Feature::Edge([a.min(b), a.max(b)]),
                Feature::Edge(ids) => Feature::Vertex(if ids.contains(&a) { a } else { b }),
                _ => return None, // all three cannot vanish when D·n != 0
            };
            // Symbolically displace the ray by (e,e²,e³), e -> 0+.
            // The first nonzero derivative of the edge function gives
            // half-open ownership, without physically moving the sample.
            let gradient = cross(&self.d, &diff(&p[j], &p[i]));
            covered &= gradient.iter().map(Exact::sign).find(|s| !s.is_eq()) == Some(side);
        }
        Some(Contact {
            face,
            shell,
            t: Parameter::new(numerator, denominator),
            feature,
            exit: side.is_gt(),
            covered,
        })
    }

    // Clip the coplanar half-line to three projected half-planes. Only
    // actual overlap at or before the exit makes the ray indeterminate.
    fn coplanar(&self, p: &[Vector; 3], normal: &Vector) -> Option<Parameter> {
        let k = normal.iter().position(|x| !x.sign().is_eq())?;
        let mut near = Parameter::new(Exact::new(0.), Exact::new(1.));
        let mut far: Option<Parameter> = None;
        for (i, j) in EDGES {
            let edge = diff(&p[j], &p[i]);
            let a = &cross(&edge, &p[i])[k];
            let b = &cross(&edge, &self.d)[k];
            // (t*b-a) must have the projected triangle's orientation or be zero.
            if b.sign().is_eq() {
                if a.sign() == normal[k].sign() {
                    return None;
                }
                continue;
            }
            let limit = Parameter::new(a.clone(), b.clone());
            if b.sign() == normal[k].sign() {
                if limit.compare(&near).is_gt() {
                    near = limit;
                }
            } else if far.as_ref().is_none_or(|end| limit.compare(end).is_lt()) {
                far = Some(limit);
            }
        }
        if far.is_some_and(|end| near.compare(&end).is_gt()) {
            None
        } else {
            Some(near)
        }
    }

    fn resolve<'a>(&self, contacts: &mut [Contact<'a>]) -> Outcome<'a> {
        contacts.sort_unstable_by(|a, b| a.t.compare(&b.t));
        for group in contacts.chunk_by(|a, b| a.t.compare(&b.t).is_eq()) {
            let first = &group[0];
            let complete = match first.feature {
                Feature::Interior => group.len() == 1,
                Feature::Edge(_) => group.len() == 2,
                Feature::Vertex(_) => group.len() >= 3,
                Feature::Coplanar => false,
            };
            if !complete
                || first.t.n.sign().is_eq()
                || group
                    .iter()
                    .any(|c| c.shell != Shell::Closed || c.feature != first.feature)
            {
                return Outcome::Ambiguous;
            }
            // Every incident face is present in a closed fan. The signed
            // crossing number is invariant under infinitesimal displacement
            // with both endpoints off the surface, even for nonconvex fans.
            let winding: i64 = group
                .iter()
                .filter(|c| c.covered)
                .map(|c| if c.exit { 1 } else { -1 })
                .sum();
            if winding == 0 {
                continue; // touch; still in material
            }
            if winding != 1 {
                return Outcome::Ambiguous;
            }
            let Some(c) = group
                .iter()
                .filter(|c| c.exit)
                .min_by(|a, b| a.face.order(b.face))
            else {
                return Outcome::Ambiguous;
            };
            let Parameter { n, d } = &c.t;
            let direction = from_fn(|i| self.d[i].estimate());
            let denominator = 3. * d.estimate();
            let hit = Hit {
                face: c.face,
                distance: n.estimate() * length(direction) / denominator,
                point: from_fn(|i| {
                    self.s[i].mul(d).add(&self.d[i].mul(n)).estimate() / denominator
                }),
            };
            return Outcome::Exit(
                hit,
                clean(unit(direction)),
                from_fn(|i| self.s[i].estimate() / 3.),
            );
        }
        Outcome::Miss
    }
}

pub(super) fn first_exit<'a>(
    surface: &'a Surface,
    kinds: &[Shell],
    source: &Face,
    contacts: &mut Vec<Contact<'a>>,
) -> Outcome<'a> {
    let ray = Ray::new(source);
    contacts.clear();
    let mut cursor = 0;
    while cursor < surface.nodes.len() {
        let node = &surface.nodes[cursor];
        cursor += 1;
        if !ray.overlaps(node.bounds) {
            cursor = node.skip;
        } else if cursor == node.skip {
            for (face, &kind) in surface.faces[node.start..node.end]
                .iter()
                .zip(&kinds[node.start..node.end])
            {
                if face.row != source.row
                    && ray.overlaps(face.bounds)
                    && let Some(contact) = ray.contact(face, kind)
                {
                    contacts.push(contact);
                }
            }
        }
    }
    ray.resolve(contacts)
}

#[cfg(test)]
mod tests;
