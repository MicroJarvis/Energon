use super::{PRESETS, Request, SceneRoot, TILE, viewport};
use crate::{Camera, Failure, MeshMode, Projection};
use energon_core::Handle;
use energon_domain::{
    Mat4, Object,
    selection::{Domain, SelectionError, SelectionIndex},
};
use std::{
    fmt::Write,
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

// Store session IDs are process-local. Scope persisted camera references
// to the helper lifetime as well, even when a new store starts at c1@1.
fn instance() -> u128 {
    static INSTANCE: OnceLock<u128> = OnceLock::new();
    *INSTANCE.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        (nanos << 32) | u128::from(std::process::id())
    })
}

const BAD: Failure = Failure::InvalidCamera("invalid canonical four-view manifest");

pub fn x02_cameras() -> [Camera; 4] {
    // +Z, +X, -Z, -X eyes looking at the origin.
    [(1., 0.), (0., 1.), (-1., 0.), (0., -1.)].map(|(z, x)| Camera {
        width: TILE as u32,
        height: TILE as u32,
        near_m: 1.,
        far_m: 17.,
        projection: Projection::Orthographic { height_m: 6. },
        world_to_view: Mat4::from_cols([
            [z, 0., x, 0.],
            [0., 1., 0., 0.],
            [-x, 0., z, 0.],
            [0., 0., -8., 1.],
        ]),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reference {
    pub instance: u128,
    pub session: u64,
    /// Numeric suffix of the cN protocol ID.
    pub camera: u64,
    pub view_rev: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    instance: u128,
    session: u64,
    stream: u64,
    pub(super) scene_rev: u64,
    pub(super) view_rev: u64,
    pub(super) mesh: String,
    pub(super) mesh_rev: u64,
    pub(super) gaussian: String,
    gaussian_rev: u64,
    origins: [[f64; 3]; 2],
    degree: u8,
    pub(super) selected: Vec<[u32; 2]>,
    pub(super) mode: MeshMode,
    pub(super) backend: wgpu::Backend,
    pub(super) cameras: [Camera; 4],
}

impl Manifest {
    pub fn cameras(&self) -> [Camera; 4] {
        self.cameras
    }

    pub fn reference(&self, slot: usize) -> Option<Reference> {
        (slot < 4).then(|| Reference {
            instance: self.instance,
            session: self.session,
            camera: self.stream * 4 + slot as u64 + 1,
            view_rev: self.view_rev,
        })
    }

    pub(super) fn pin(
        root: &SceneRoot,
        request: Request<'_>,
        stream: u64,
        view_rev: u64,
        backend: wgpu::Backend,
    ) -> Result<Self, Failure> {
        let table = root.state().objects();
        let g = request.selection.binding();
        let id = |h| {
            table
                .short_id(h)
                .map(str::to_owned)
                .map_err(|_| Failure::StaleRev)
        };
        let Ok(Object::Mesh(mesh)) = table.get(request.mesh) else {
            return Err(Failure::StaleRev);
        };
        let Ok(Object::Gaussians(gs)) = table.get(g.object) else {
            return Err(Failure::StaleRev);
        };
        let mut out = Self {
            instance: instance(),
            session: root.session_id(),
            stream,
            scene_rev: request.scene_rev,
            view_rev,
            mesh: id(request.mesh)?,
            mesh_rev: request.mesh_rev,
            gaussian: id(g.object)?,
            gaussian_rev: g.rev,
            origins: [
                mesh.source_transform().origin_shift(),
                gs.origin_shift()
                    .ok_or_else(|| Failure::InvalidGaussian("unresolved frame".into()))?,
            ],
            degree: gs.sh_degree(),
            selected: Vec::new(),
            mode: MeshMode::Flat,
            backend,
            cameras: request.cameras,
        };
        out.check(root)?;
        let members = SelectionIndex::at(root, g.object, Domain::Gaussian)
            .and_then(|i| i.validate(request.selection))
            .map_err(Failure::Selection)?;
        if members.is_empty() {
            return Err(Failure::Selection(SelectionError::EmptySelection));
        }
        // Encode only consecutive runs, preserving explicit C3 order.
        for row in members.iter() {
            if let Some([_, end]) = out.selected.last_mut()
                && *end == row
            {
                *end += 1;
            } else {
                out.selected.push([row, row + 1]);
            }
        }
        out.validate()?;
        Ok(out)
    }

    pub(super) fn check(&self, root: &SceneRoot) -> Result<[Handle; 2], Failure> {
        let state = root.state();
        if self.instance != instance()
            || root.session_id() != self.session
            || state.rev() != self.scene_rev
        {
            return Err(Failure::StaleRev);
        }
        let pin = |name: &str, rev| {
            let h = state
                .objects()
                .resolve(name)
                .map_err(|_| Failure::StaleRev)?;
            if state.metadata(h).map(|m| m.rev) != Some(rev) {
                return Err(Failure::StaleRev);
            }
            Ok(h)
        };
        let m = pin(&self.mesh, self.mesh_rev)?;
        let g = pin(&self.gaussian, self.gaussian_rev)?;
        let Ok(Object::Mesh(mesh)) = state.objects().get(m) else {
            return Err(Failure::StaleRev);
        };
        let Ok(Object::Gaussians(gs)) = state.objects().get(g) else {
            return Err(Failure::StaleRev);
        };
        if mesh.source_transform().origin_shift() != self.origins[0]
            || gs.origin_shift() != Some(self.origins[1])
            || gs.sh_degree() != self.degree
        {
            return Err(Failure::StaleRev);
        }
        Ok([m, g])
    }

    fn validate(&self) -> Result<(), Failure> {
        for c in self.cameras {
            c.view_to_clip()?;
            if c.width != TILE as u32
                || c.height != TILE as u32
                || !pose(c)?.iter().flatten().all(|v| v.is_finite())
            {
                return Err(BAD);
            }
        }
        let mut ranges = self.selected.clone();
        ranges.sort_unstable();
        if self.view_rev == 0
            || self.stream >= u64::MAX / 4
            || !self.origins.iter().flatten().all(|v| v.is_finite())
            || self.selected.is_empty()
            || self.selected.iter().any(|[a, b]| a >= b)
            || ranges.windows(2).any(|p| p[0][1] > p[1][0])
        {
            return Err(BAD);
        }
        Ok(())
    }

    /// Canonical UTF-8 JSON. f64 Debug emits round-trippable decimal numbers.
    pub fn to_json(&self) -> String {
        let mut s = String::from("{\n");
        writeln!(
            s,
            r#""format":"energon-four-view-1","engine":"{}","wgpu":"30.0.2","backend":"{:?}","#,
            env!("CARGO_PKG_VERSION"),
            self.backend
        )
        .unwrap();
        writeln!(
            s,
            r#""instance":"{:032x}","session":{},"stream":{},"scene_rev":{},"view_rev":{},"#,
            self.instance, self.session, self.stream, self.scene_rev, self.view_rev
        )
        .unwrap();
        writeln!(
            s,
            r#""mesh":"{}","mesh_rev":{},"gaussian":"{}","gaussian_rev":{},"sh_degree":{},"#,
            self.mesh, self.mesh_rev, self.gaussian, self.gaussian_rev, self.degree
        )
        .unwrap();
        writeln!(
            s,
            r#""mesh_origin_m":{:?},"gaussian_origin_m":{:?},"selected_ranges":{:?},"#,
            self.origins[0], self.origins[1], self.selected
        )
        .unwrap();
        s.push_str(concat!(
            r#""space":"world_m_RH_+Y_camera_-Z","matrix":"column_major_column_vectors","ndc_depth":[0,1],"clip":"[near,far)","#,"\n",
            r#""png":[768,768],"pixel_origin":"top_left","pixel_center":[0.5,0.5],"viewport_order":"xywh","#,"\n",
        ));
        let (mode, light) = if self.mode == MeshMode::Shaded {
            ("shaded", "world_vertex_normal")
        } else {
            ("flat", "world_face_normal")
        };
        writeln!(s,r#""modes":["{mode}","selection"],"light":"{light}","background_linear":[0.125,0.125,0.125],"exposure_ev":0,"aa":"none","seed":0,"output":"sRGB","#).unwrap();
        s.push_str(concat!(
            r#""selected_linear":[1,0,0],"unselected_linear":[0.25,0.25,0.25],"depth":"front_to_back_mesh_wins_ties","pick":"first_visible_selected_alpha_ge_0.5","views":["#,"\n"
        ));
        for (i, c) in self.cameras.iter().enumerate() {
            let reference = self.reference(i).unwrap();
            let [eye, target, up] = pose(*c).unwrap();
            let (kind, param, scale) = match c.projection {
                Projection::Orthographic { height_m } => ("orthographic", "height_m", height_m),
                Projection::Perspective { fov_y_radians } => {
                    ("perspective", "fov_y_radians", fov_y_radians)
                }
            };
            writeln!(s, r#"{{"id":"c{}","slot":"{}","view_rev":{},"viewport":{:?},"eye":{eye:?},"target":{target:?},"up":{up:?},"projection":"{kind}","{param}":{scale:?},"near_m":{:?},"far_m":{:?},"world_to_view":{:?},"view_to_clip":{:?}}}{}"#,
                reference.camera,PRESETS[i],reference.view_rev,viewport(i),c.near_m,c.far_m,c.world_to_view.cols,c.view_to_clip().unwrap().cols,if i==3 {""} else {","}).unwrap();
        }
        s.push_str("]}\n");
        s
    }

    /// Accept only this version's canonical encoding. Decode independent
    /// inputs, then verify every derived field and delimiter by re-encoding.
    pub fn from_json(s: &str) -> Result<Self, Failure> {
        let asset = |key, prefix| -> Result<String, Failure> {
            let name = scalar(s, key)?.trim_matches('"');
            name.strip_prefix(prefix)
                .and_then(|n| n.parse::<u64>().ok())
                .filter(|&id| id > 0)
                .ok_or(BAD)?;
            Ok(name.to_owned())
        };
        let backend = match scalar(s, "backend")? {
            "\"Metal\"" => wgpu::Backend::Metal,
            "\"Vulkan\"" => wgpu::Backend::Vulkan,
            _ => return Err(BAD),
        };
        let mut cameras = Vec::new();
        for line in s.lines().filter(|l| l.starts_with("{\"id\":")) {
            if cameras.len() == 4 {
                return Err(BAD);
            }
            let projection = match scalar(line, "projection")? {
                "\"orthographic\"" => Projection::Orthographic {
                    height_m: number(line, "height_m")?,
                },
                "\"perspective\"" => Projection::Perspective {
                    fov_y_radians: number(line, "fov_y_radians")?,
                },
                _ => return Err(BAD),
            };
            cameras.push(Camera {
                width: TILE as u32,
                height: TILE as u32,
                projection,
                near_m: number(line, "near_m")?,
                far_m: number(line, "far_m")?,
                world_to_view: Mat4::from_cols(
                    rows(line, "world_to_view")?.try_into().map_err(|_| BAD)?,
                ),
            });
        }
        let out = Self {
            instance: u128::from_str_radix(scalar(s, "instance")?.trim_matches('"'), 16)
                .map_err(|_| BAD)?,
            session: number(s, "session")?,
            stream: number(s, "stream")?,
            scene_rev: number(s, "scene_rev")?,
            view_rev: number(s, "view_rev")?,
            mesh: asset("mesh", 'm')?,
            mesh_rev: number(s, "mesh_rev")?,
            gaussian: asset("gaussian", 'g')?,
            gaussian_rev: number(s, "gaussian_rev")?,
            origins: [
                array(field(s, "mesh_origin_m")?)?,
                array(field(s, "gaussian_origin_m")?)?,
            ],
            degree: number(s, "sh_degree")?,
            selected: rows(s, "selected_ranges")?,
            mode: if field(s, "modes")?.starts_with(r#"["shaded","selection"]"#) {
                MeshMode::Shaded
            } else {
                MeshMode::Flat
            },
            backend,
            cameras: cameras.try_into().map_err(|_| BAD)?,
        };
        out.validate()?;
        if out.to_json() != s {
            return Err(BAD);
        }
        Ok(out)
    }
}

fn pose(c: Camera) -> Result<[[f64; 3]; 3], Failure> {
    let world = c.world_to_view.try_inverse_affine().map_err(|_| BAD)?;
    Ok([
        world.translation(),
        world.mul_point3([0., 0., -8.]),
        world.mul_vec3([0., 1., 0.]),
    ])
}

fn field<'a>(s: &'a str, key: &str) -> Result<&'a str, Failure> {
    s.split_once(&format!("\"{key}\":")).map(|p| p.1).ok_or(BAD)
}
fn scalar<'a>(s: &'a str, key: &str) -> Result<&'a str, Failure> {
    field(s, key)?.split_once(',').map(|p| p.0).ok_or(BAD)
}
fn number<T: std::str::FromStr>(s: &str, key: &str) -> Result<T, Failure> {
    scalar(s, key)?.parse().map_err(|_| BAD)
}
fn array<T: std::str::FromStr, const N: usize>(s: &str) -> Result<[T; N], Failure> {
    let (list, _) = s.strip_prefix('[').ok_or(BAD)?.split_once(']').ok_or(BAD)?;
    list.split(", ")
        .take(N + 1)
        .map(|v| v.parse().map_err(|_| BAD))
        .collect::<Result<Vec<_>, _>>()?
        .try_into()
        .map_err(|_| BAD)
}
fn rows<T: std::str::FromStr, const N: usize>(s: &str, key: &str) -> Result<Vec<[T; N]>, Failure> {
    let (list, _) = field(s, key)?
        .strip_prefix('[')
        .ok_or(BAD)?
        .split_once("]]")
        .ok_or(BAD)?;
    list.split("], ")
        .map(|row| array(&format!("{row}]")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Manifest {
        let mut cameras = x02_cameras();
        cameras[1].projection = Projection::Perspective {
            fov_y_radians: 1.2345678901234567,
        };
        cameras[2].world_to_view.cols[3][1] = -1.7e-18;
        Manifest {
            instance: 42,
            session: 1,
            stream: 1,
            scene_rev: u64::MAX,
            view_rev: 3,
            mesh: "m7".into(),
            mesh_rev: 5,
            gaussian: "g2".into(),
            gaussian_rev: 7,
            origins: [[0., -0.5, 3.], [1e15, 4., 0.]],
            degree: 3,
            selected: vec![[3, 7], [9, 11]],
            mode: MeshMode::Flat,
            backend: wgpu::Backend::Metal,
            cameras,
        }
    }

    #[test]
    fn shaded_mode_round_trips_and_binds_light() {
        let mut m = sample();
        m.mode = MeshMode::Shaded;
        let text = m.to_json();
        assert_eq!(Manifest::from_json(&text).unwrap(), m);
        assert!(Manifest::from_json(&text.replace("shaded", "flat")).is_err());
    }

    #[test]
    fn preserves_nontrivial_camera_and_integer_precision() {
        let m = sample();
        let json = m.to_json();
        assert!(json.contains("\"engine\":\"1.0.1\""), "{json}");
        let read = Manifest::from_json(&json).unwrap();
        assert_eq!(read, m);
        assert_eq!(
            read.reference(3),
            Some(Reference {
                instance: 42,
                session: 1,
                camera: 8,
                view_rev: 3
            })
        );
        assert_eq!(read.reference(4), None);
        for (a, b) in read.cameras().iter().zip(m.cameras()) {
            assert_eq!(a.view_to_clip().unwrap(), b.view_to_clip().unwrap());
        }
    }

    #[test]
    fn rejects_inconsistent_matrices_grids_versions_and_ranges() {
        let s = sample().to_json();
        for (old, new) in [
            ("0.3333333333333333", "0.4"),
            ("384, 384", "384, 383"),
            ("\"view_rev\":3", "\"view_rev\":4"),
            ("\"near_m\":1.0", "\"near_m\":0.0"),
            ("[9, 11]", "[6, 11]"),
            ("\"flat\"", "\"wire\""),
            ("\"session\":1", "\"session\":1,\"session\":2"),
        ] {
            let changed = s.replacen(old, new, 1);
            assert_ne!(s, changed);
            assert!(Manifest::from_json(&changed).is_err(), "{new}");
        }
        assert!(Manifest::from_json(&s[..s.len() - 2]).is_err());
    }
}
