use super::*;
fn matrix(o: &Object) -> Result<Mat4> {
    if let Some(m) = opt(o, "matrix") {
        if opt(o, "translation").is_some()
            || opt(o, "rotation").is_some()
            || opt(o, "scale").is_some()
        {
            return Err(GlbIoError::Detail("node matrix with TRS".into()));
        }
        let v = vecf(m, 16, "matrix")?;
        return Ok(Mat4::from_cols(std::array::from_fn(|c| {
            std::array::from_fn(|r| v[c * 4 + r])
        })));
    }
    let t = opt(o, "translation")
        .map(|v| vecf(v, 3, "translation"))
        .transpose()?
        .unwrap_or(vec![0.; 3]);
    let s = opt(o, "scale")
        .map(|v| vecf(v, 3, "scale"))
        .transpose()?
        .unwrap_or(vec![1.; 3]);
    let q = opt(o, "rotation")
        .map(|v| vecf(v, 4, "rotation"))
        .transpose()?
        .unwrap_or(vec![0., 0., 0., 1.]);
    if (q.iter().map(|x| x * x).sum::<f64>() - 1.).abs() > 1e-5 {
        return Err(GlbIoError::Detail("non-unit node quaternion".into()));
    }
    let n = (q.iter().map(|x| x * x).sum::<f64>()).sqrt();
    let [x, y, z, w] = [q[0] / n, q[1] / n, q[2] / n, q[3] / n];
    let r = Mat3::from_rows([
        [
            1. - 2. * (y * y + z * z),
            2. * (x * y - z * w),
            2. * (x * z + y * w),
        ],
        [
            2. * (x * y + z * w),
            1. - 2. * (x * x + z * z),
            2. * (y * z - x * w),
        ],
        [
            2. * (x * z - y * w),
            2. * (y * z + x * w),
            1. - 2. * (x * x + y * y),
        ],
    ]);
    Ok(Mat4::from_linear_translation(
        Mat3::from_cols([
            r.col(0).map(|x| x * s[0]),
            r.col(1).map(|x| x * s[1]),
            r.col(2).map(|x| x * s[2]),
        ]),
        [t[0], t[1], t[2]],
    ))
}

pub(super) fn decode(root: &Object) -> Result<MeshNodes> {
    if let Some(nodes) = opt(root, "nodes") {
        let ns = arr(nodes, "nodes")?;
        let mut parents = vec![None; ns.len()];
        let mut mesh_node = None;
        let mut out = Vec::with_capacity(ns.len());
        for (i, n) in ns.iter().enumerate() {
            let no = obj(n, "node")?;
            if no.contains_key("skin") || no.contains_key("camera") {
                return Err(GlbIoError::Unsupported("node skin or camera"));
            }
            if opt(no, "weights").is_some() {
                return Err(GlbIoError::Unsupported("node morph weights"));
            }
            if let Some(m) = opt(no, "mesh") {
                if index(m, "mesh")? != 0 {
                    return Err(GlbIoError::Malformed("node mesh reference"));
                }
                if mesh_node.replace(i as u32).is_some() {
                    return Err(GlbIoError::Unsupported("multiple mesh instances"));
                }
            }
            out.push(MeshNode {
                name: opt(no, "name")
                    .map(|x| strv(x, "name"))
                    .transpose()?
                    .map(str::to_owned),
                parent: None,
                local: matrix(no)?,
            });
            if let Some(ch) = opt(no, "children") {
                for c in arr(ch, "children")? {
                    let j = index(c, "child")?;
                    if j >= ns.len() || parents[j].replace(i as u32).is_some() {
                        return Err(GlbIoError::Detail("node children".into()));
                    }
                }
            }
        }
        let mesh_node = mesh_node.ok_or(GlbIoError::Detail("no mesh node".into()))?;
        for (i, p) in parents.into_iter().enumerate() {
            out[i].parent = p;
        }
        let nodes = MeshNodes {
            nodes: out,
            mesh_node,
        };

        for node in &nodes.nodes {
            validate_local(node.local)?;
        }
        if let Some(scenes) = root.get("scenes") {
            let [scene] = arr(scenes, "scenes")? else {
                return Err(GlbIoError::Unsupported("multiple scenes"));
            };
            let roots = list(obj(scene, "scene")?, "nodes")?;
            let mut expected = nodes
                .nodes
                .iter()
                .enumerate()
                .filter_map(|(i, n)| n.parent.is_none().then_some(i))
                .collect::<std::collections::BTreeSet<_>>();
            for r in roots {
                if !expected.remove(&index(r, "scene root")?) {
                    return Err(GlbIoError::Malformed("scene root"));
                }
            }
            if !expected.is_empty() {
                return Err(GlbIoError::Unsupported("unselected root"));
            }
        } else if root.contains_key("scene") {
            return Err(GlbIoError::Malformed("missing scene"));
        }
        if optional(root, "scene")?.unwrap_or(0) != 0 {
            return Err(GlbIoError::Malformed("scene index"));
        }
        Ok(nodes)
    } else if root.contains_key("scenes") || root.contains_key("scene") {
        Err(GlbIoError::Malformed("missing nodes"))
    } else {
        Ok(default_nodes())
    }
}
pub(crate) fn default_nodes() -> MeshNodes {
    MeshNodes {
        nodes: vec![MeshNode {
            parent: None,
            name: None,
            local: Mat4::IDENTITY,
        }],
        mesh_node: 0,
    }
}
fn validate_local(m: Mat4) -> Result<()> {
    let axes = m.linear().cols.map(crate::coord::normalize3);
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        let (Ok(a), Ok(b)) = (&axes[i], &axes[j]) else {
            return Err(GlbIoError::Malformed("zero scale"));
        };
        if crate::coord::dot3(*a, *b).abs() > 1e-6 {
            return Err(GlbIoError::Malformed("node shear"));
        }
    }
    Ok(())
}
pub(super) fn encode(mesh: &Mesh) -> Result<(String, String)> {
    if let Some(ns) = mesh.nodes() {
        for n in &ns.nodes {
            validate_local(n.local)?
        }
    }
    let nodes = if let Some(ns) = mesh.nodes() {
        let mut x = String::new();
        let mut children = vec![Vec::new(); ns.nodes.len()];
        for (i, node) in ns.nodes.iter().enumerate() {
            if let Some(parent) = node.parent {
                children[parent as usize].push(i);
            }
        }
        for (i, n) in ns.nodes.iter().enumerate() {
            let mut s = format!("{}{{", if i > 0 { "," } else { "" });
            if let Some(name) = &n.name {
                s.push_str(&format!("\"name\":{},", js(name)));
            }
            let vals = n
                .local
                .cols
                .iter()
                .flatten()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(",");
            s.push_str(&format!("\"matrix\":[{}]", vals));
            if i as u32 == ns.mesh_node {
                s.push_str(",\"mesh\":0");
            }
            if !children[i].is_empty() {
                s.push_str(&format!(
                    ",\"children\":[{}]",
                    children[i]
                        .iter()
                        .map(|child| child.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                ));
            }
            s.push('}');
            x.push_str(&s);
        }
        x
    } else {
        "{\"mesh\":0}".into()
    };
    let scene_nodes = if let Some(ns) = mesh.nodes() {
        (0..ns.nodes.len())
            .filter(|i| ns.nodes[*i].parent.is_none())
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",")
    } else {
        "0".into()
    };
    Ok((nodes, scene_nodes))
}
