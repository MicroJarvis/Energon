use super::*;
#[derive(Default)]
pub(super) struct Bin {
    bytes: Vec<u8>,
    views: Vec<(usize, usize, u32)>,
    accessors: Vec<String>,
}
impl Bin {
    fn align(&mut self) {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
    }
    pub(super) fn add(&mut self, data: &[u8], target: u32) -> usize {
        self.align();
        let off = self.bytes.len();
        self.bytes.extend_from_slice(data);
        let i = self.views.len();
        self.views.push((off, data.len(), target));
        i
    }
}
type VertexKey = (u32, Option<[u32; 2]>, Option<[u32; 3]>);

pub fn write_mesh_glb_bytes(mesh: &Mesh) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write_mesh_glb_writer(mesh, &mut out)?;
    Ok(out)
}
pub fn write_mesh_glb_writer(mesh: &Mesh, mut writer: impl Write) -> Result<()> {
    let c = mesh.columns();
    let has_uv = !c.uv_sets.is_empty();
    let has_n = c.corner_normals.is_some() || c.vertex_normals.is_some();
    let mut bin = Bin::default();
    let mut primitives = Vec::new();
    if c.uv_sets.len() > 1
        || c.vertex_rgb.is_some()
        || c.face_groups.is_some()
        || (c.vertex_normals.is_some() && c.corner_normals.is_some())
        || (c.face_materials.is_some() && mesh.materials().is_none())
    {
        return Err(GlbIoError::Unsupported("mesh attributes"));
    }
    let identity = crate::SourceTransform::identity();
    let tx = if mesh.nodes().is_some() {
        mesh.source_transform()
    } else {
        &identity
    };
    // A cap may append material A after a run of B. Share the accessor
    // across runs so reopening a GLB does not detach the newly sewn rim.
    let mut runs: Vec<(u32, Vec<u32>)> = Vec::new();
    let (attrs, count) = {
        let mut map: HashMap<VertexKey, u32> = HashMap::new();
        let mut pos = Vec::new();
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        let mut uv = Vec::new();
        let mut nor = Vec::new();
        for f in mesh.faces().iter()? {
            let mat = mesh.face_material(f)?.unwrap_or(NO_MATERIAL);
            if runs.last().is_none_or(|(prev, _)| *prev != mat) {
                runs.push((mat, vec![]))
            }
            let Some((_, idx)) = runs.last_mut() else {
                return Err(GlbIoError::Malformed("material group allocation"));
            };
            for i in tx.transform_triangle_winding([0, 1, 2]) {
                let corner = f * 3 + i;
                if mesh.seam_marked(corner)? {
                    return Err(GlbIoError::Unsupported("marked edge"));
                }
                let v = mesh.corner_vertex(corner)?;
                let u = if has_uv {
                    Some(crate::obj::value_key(mesh.corner_uv(0, corner)?))
                } else {
                    None
                };
                let n = if has_n {
                    match mesh.corner_normal(corner)? {
                        Some(x) => Some(crate::obj::value_key(x)),
                        None => mesh.vertex_normal(v)?.map(crate::obj::value_key),
                    }
                } else {
                    None
                };
                if has_n && n.is_none() {
                    return Err(GlbIoError::Unsupported("missing normal attribute"));
                }
                let key = (v, u, n);
                let id = if let Some(id) = map.get(&key) {
                    *id
                } else {
                    let id = map.len() as u32;
                    map.insert(key, id);
                    let p = if mesh.nodes().is_some() && mesh.source.positions.is_some() {
                        crate::ply::mesh_io::source_position(mesh, v)
                            .map_err(|e| GlbIoError::Detail(e.to_string()))?
                    } else {
                        let current = mesh.position(v)?.map(f64::from);
                        let world = std::array::from_fn(|i| {
                            current[i] + mesh.source_transform().origin_shift()[i]
                        });
                        tx.world_to_source_point(world)
                            .map_err(|_| GlbIoError::Malformed("position"))?
                            .map(|x| x as f32)
                    };
                    for j in 0..3 {
                        if !p[j].is_finite() {
                            return Err(GlbIoError::Malformed("non-finite position"));
                        }
                        min[j] = min[j].min(p[j]);
                        max[j] = max[j].max(p[j]);
                    }
                    for x in p {
                        pos.extend_from_slice(&x.to_le_bytes());
                    }
                    if let Some(x) = u {
                        for y in x.map(f32::from_bits) {
                            if !y.is_finite() {
                                return Err(GlbIoError::Malformed("non-finite UV"));
                            }
                            uv.extend_from_slice(&y.to_le_bytes());
                        }
                    }
                    if let Some(x) = n {
                        for y in tx
                            .world_to_source_normal(x.map(f32::from_bits).map(f64::from))
                            .map_err(|_| GlbIoError::Malformed("normal"))?
                            .map(|x| x as f32)
                        {
                            nor.extend_from_slice(&y.to_le_bytes());
                        }
                    }
                    id
                };
                idx.push(id);
            }
        }
        if runs.is_empty() {
            return Err(GlbIoError::Unsupported("empty mesh"));
        }
        let pv = bin.add(&pos, 34962);
        let pa = bin.accessors.len();
        bin.accessors.push(format!(
            "{{\"bufferView\":{},\"componentType\":5126,\"count\":{},\"type\":\"VEC3\",\"min\":{min:?},\"max\":{max:?}}}",
            pv,
            map.len()
        ));
        let mut attrs = format!("\"POSITION\":{}", pa);
        if has_uv {
            let v = bin.add(&uv, 34962);
            let a = bin.accessors.len();
            bin.accessors.push(format!(
                "{{\"bufferView\":{},\"componentType\":5126,\"count\":{},\"type\":\"VEC2\"}}",
                v,
                map.len()
            ));
            attrs.push_str(&format!(",\"TEXCOORD_0\":{}", a));
        }
        if has_n {
            let v = bin.add(&nor, 34962);
            let a = bin.accessors.len();
            bin.accessors.push(format!(
                "{{\"bufferView\":{},\"componentType\":5126,\"count\":{},\"type\":\"VEC3\"}}",
                v,
                map.len()
            ));
            attrs.push_str(&format!(",\"NORMAL\":{}", a));
        }
        (attrs, map.len())
    };
    for (mat, idx) in runs {
        let ib = if count <= u16::MAX as usize {
            let d = idx
                .iter()
                .flat_map(|x| (*x as u16).to_le_bytes())
                .collect::<Vec<_>>();
            let v = bin.add(&d, 34963);
            let a = bin.accessors.len();
            bin.accessors.push(format!(
                "{{\"bufferView\":{},\"componentType\":5123,\"count\":{},\"type\":\"SCALAR\"}}",
                v,
                idx.len()
            ));
            a
        } else {
            let d = idx.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>();
            let v = bin.add(&d, 34963);
            let a = bin.accessors.len();
            bin.accessors.push(format!(
                "{{\"bufferView\":{},\"componentType\":5125,\"count\":{},\"type\":\"SCALAR\"}}",
                v,
                idx.len()
            ));
            a
        };
        let mut p = format!("{{\"attributes\":{{{attrs}}},\"indices\":{ib}");
        if mat != NO_MATERIAL {
            p.push_str(&format!(",\"material\":{}", mat));
        }
        p.push('}');
        primitives.push(p);
    }
    let (nodes, scene_nodes) = nodes::encode(mesh)?;
    let tables = materials::encode(mesh, &mut bin)?;
    let views = bin
        .views
        .iter()
        .map(|(o, l, t)| {
            let target = if *t == 0 {
                String::new()
            } else {
                format!(r#","target":{t}"#)
            };
            format!(
                "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}{target}}}",
                o, l
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let json = format!(
        "{{\"asset\":{{\"version\":\"2.0\"}},\"buffers\":[{{\"byteLength\":{}}}],\"bufferViews\":[{}],\"accessors\":[{}],\"meshes\":[{{\"primitives\":[{}]}}],\"nodes\":[{}],\"scenes\":[{{\"nodes\":[{}]}}],\"scene\":0{tables} }}",
        bin.bytes.len(),
        views,
        bin.accessors.join(","),
        primitives.join(","),
        nodes,
        scene_nodes,
    );
    let mut j = json.into_bytes();
    while !j.len().is_multiple_of(4) {
        j.push(b' ');
    }
    let mut b = bin.bytes;
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
    let total = 12 + 8 + j.len() + 8 + b.len();
    let total = u32::try_from(total).map_err(|_| GlbIoError::Unsupported("GLB exceeds 4 GiB"))?;
    writer.write_all(&0x46546c67u32.to_le_bytes())?;
    writer.write_all(&2u32.to_le_bytes())?;
    writer.write_all(&total.to_le_bytes())?;
    writer.write_all(&(j.len() as u32).to_le_bytes())?;
    writer.write_all(&0x4e4f534au32.to_le_bytes())?;
    writer.write_all(&j)?;
    writer.write_all(&(b.len() as u32).to_le_bytes())?;
    writer.write_all(&0x004e4942u32.to_le_bytes())?;
    writer.write_all(&b)?;
    Ok(())
}
