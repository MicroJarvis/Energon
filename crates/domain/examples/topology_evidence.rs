//! Release benchmark runner. See docs/m1-q3.md for fixtures and sampling limits.
use energon_domain::{
    Mesh, SourceTransform, mesh_clip,
    mesh_diagnostics::{
        Metric, diagnose,
        sampling::{
            distance,
            texels::{Texture, compare},
        },
    },
    mesh_remesh, mesh_simplify, read_mesh_glb_bytes, read_mesh_obj_bytes,
};
use std::{
    collections::HashMap,
    fs,
    io::{BufWriter, Write},
    path::Path,
    time::Instant,
};

type Result<T> = std::result::Result<T, String>;
fn get<T>(r: std::result::Result<T, impl std::fmt::Debug>) -> Result<T> {
    r.map_err(|e| format!("{e:?}"))
}
fn check(ok: bool, what: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(what.to_owned()) }
}
fn length(a: [f32; 3], b: [f32; 3]) -> f64 {
    (0..3)
        .map(|i| (a[i] as f64 - b[i] as f64).powi(2))
        .sum::<f64>()
        .sqrt()
}
fn diagonal(m: &Mesh) -> Result<f64> {
    let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for v in get(m.vertices().iter())? {
        let p = get(m.position(v))?;
        for i in 0..3 {
            lo[i] = lo[i].min(p[i]);
            hi[i] = hi[i].max(p[i]);
        }
    }
    println!("original_aabb_m={lo:?}..{hi:?} D={:?}", length(lo, hi));
    Ok(length(lo, hi))
}
fn measure(a: &Mesh, b: &Mesh, d: f64, texture: Texture) -> Result<()> {
    let dist = get(distance(a, b))?;
    let uv = get(compare(a, b, texture))?;
    println!("sampled centroid_to_surface_v1 {texture:?}");
    let mut pass = true;
    for (name, c, u) in [
        ("AB", dist.a_to_b, uv.a_to_b),
        ("BA", dist.b_to_a, uv.b_to_a),
        ("pool", dist.symmetric, uv.symmetric),
    ] {
        println!("{name} {c:?} {u:?}");
        let s = c.statistics.ok_or("no distance samples")?;
        let pct = [s.maximum.distance_m, s.rms_m, s.p95_m].map(|x| 100. * x / d);
        println!("{name} max_rms_p95_pct={pct:?}");
        pass &= c.samples == c.live && s.p95_m <= 0.0015 * d && u.p95_within(1.);
    }
    check(pass, "incomplete or over threshold")
}
fn m02(path: &Path) -> Result<()> {
    let mut a = get(read_mesh_glb_bytes(&get(fs::read(path))?))?;
    let d = diagonal(&a)?;
    let texture = Texture {
        set: 0,
        width: 4096,
        height: 2048,
    };
    let images = a.texture_bytes().ok_or("missing textures")?;
    check(
        images.len() == 2
            && images
                .iter()
                .all(|im| im.get(16..24) == Some(&[0, 0, 16, 0, 0, 0, 8, 0])),
        "PNG size",
    )?;
    // glTF has no edge mark channel. Mark the three known column boundaries
    // on the decoded asset as well as checking the actual face-varying seams.
    let live = get(a.faces().iter())?.collect::<Vec<_>>();
    for f in live {
        let tri = get(a.triangle(f))?;
        for i in 0..3 {
            let x = tri[i] % 1001;
            if [250, 500, 750].contains(&x) && tri[(i + 1) % 3] % 1001 == x {
                get(a.mark_seam(f * 3 + i as u32))?;
            }
        }
    }
    let start = Instant::now();
    let (b, r) = get(mesh_simplify::simplify(&a, 250000, None))?;
    println!("simplify_ns={}", start.elapsed().as_nanos());
    println!(
        "M02 input={} output={} collapsed={} locks={:?} blocked={:?}",
        r.input_faces,
        r.reachable_faces,
        r.changed(),
        r.locks,
        r.blocked
    );
    let b = b.ok_or("Q1 conflict")?;
    check(
        r.input_faces == 1000000
            && get(b.faces().count())? == 250000
            && r.locks.material == 500
            && r.locks.uv == [1500]
            && r.locks.marked == 1500
            && b.texture_bytes() == a.texture_bytes(),
        "M02 partitions",
    )?;
    let mut counts = [0; 4];
    for f in get(b.faces().iter())? {
        let strip = f as usize / 250000;
        counts[strip] += 1;
        let [p, q, r] = uvs(&b, f)?;
        check(
            (q[0] - p[0]) * (r[1] - p[1]) > (q[1] - p[1]) * (r[0] - p[0])
                && get(b.face_material(f))? == Some(strip as u32 / 2),
            "material or UV flip",
        )?;
        for v in get(b.triangle(f))? {
            let x = get(b.position(v))?[0] * 512.;
            check(
                (strip as f32 * 250.0..=(strip + 1) as f32 * 250.0).contains(&x),
                "chart crossing",
            )?;
        }
    }
    println!("strip_faces={counts:?} uv_flips=0");
    if let Some(path) = std::env::var_os("ENERGON_L5_CORNERS") {
        let health = get(diagnose(&b))?;
        println!("M02 health={health:?}");
        check(
            health.self_intersections == Metric::Measured(0)
                && health.non_manifold_edges == 0
                && health.non_manifold_vertices.is_empty()
                && health.inconsistent_winding_edges == 0,
            "M02 topology",
        )?;
        // Capture pre-serialization positions, UV, normals and material for both writers.
        let mut out = BufWriter::new(get(fs::File::create(path))?);
        for f in get(b.faces().iter())? {
            for k in 3 * f..3 * f + 3 {
                let v = get(b.corner_vertex(k))?;
                let n = get(b.corner_normal(k))?
                    .or(get(b.vertex_normal(v))?)
                    .ok_or("missing normal")?;
                for x in get(b.position(v))?
                    .into_iter()
                    .chain(get(b.corner_uv(0, k))?)
                    .chain(n)
                {
                    get(out.write_all(&x.to_le_bytes()))?;
                }
                get(out.write_all(&get(b.face_material(f))?.ok_or("material")?.to_le_bytes()))?;
            }
        }
        get(out.flush())?;
    }
    measure(&a, &b, d, texture)?;
    // Corrupt the real output without changing its provenance or D.
    let mut displaced = b.clone();
    for v in get(b.vertices().iter())? {
        let [x, y, z] = get(b.position(v))?;
        get(displaced.set_position(v, [x, y, z + 0.01]))?;
    }
    let displaced = get(distance(&a, &displaced))?.symmetric;
    println!(
        "M02 control +10mm expected > {} m actual {displaced:?}",
        0.0015 * d
    );
    check(
        displaced.samples == displaced.live
            && displaced.statistics.is_some_and(|s| s.p95_m > 0.0015 * d),
        "distance control",
    )?;
    let mut shifted = b.clone();
    for f in get(b.faces().iter())? {
        for k in 3 * f..3 * f + 3 {
            let [u, v] = get(b.corner_uv(0, k))?;
            get(shifted.set_corner_uv(0, k, [u, v + 2. / 2048.]))?;
        }
    }
    let shifted = get(compare(&a, &shifted, texture))?.symmetric;
    println!("M02 control V +2 texels expected > 1 actual {shifted:?}");
    check(
        shifted.samples == shifted.live && shifted.statistics.is_some_and(|s| s.p95 > 1.),
        "UV control",
    )?;
    let (_, conflict) = get(mesh_simplify::simplify(&b, 1, None))?;
    check(conflict.conflict(), "impossible target accepted")?;
    println!(
        "target=1 reachable={} conflict=true",
        conflict.reachable_faces
    );
    Ok(())
}
fn uvs(m: &Mesh, f: u32) -> Result<[[f32; 2]; 3]> {
    Ok([
        get(m.corner_uv(0, 3 * f))?,
        get(m.corner_uv(0, 3 * f + 1))?,
        get(m.corner_uv(0, 3 * f + 2))?,
    ])
}
fn selected(m: &Mesh, f: u32) -> Result<bool> {
    for v in get(m.triangle(f))? {
        if get(m.position(v))?[0].abs() > 0.5 {
            return Ok(false);
        }
    }
    Ok(true)
}
fn group(m: &Mesh, f: u32) -> Result<u32> {
    get(m
        .columns()
        .face_groups
        .as_ref()
        .ok_or("no group")?
        .get(f as usize))
}
fn outside(m: &Mesh) -> Result<HashMap<[u32; 3], u32>> {
    let mut out = HashMap::new();
    for f in get(m.faces().iter())? {
        if !selected(m, f)? {
            out.insert(get(m.triangle(f))?, f);
        }
    }
    Ok(out)
}
fn m03(path: &Path, n: u32) -> Result<()> {
    let src = get(read_mesh_obj_bytes(
        &get(fs::read(path))?,
        &SourceTransform::identity(),
    ))?;
    let d = diagonal(&src)?;
    let h = 0.005 * d;
    let half = 0.5 + n as f64 / 8.;
    check(
        (d - (68. + 4. * half * half).sqrt()).abs() < 1e-12,
        "original D",
    )?;
    let start = Instant::now();
    let a = get(mesh_clip::clip_box(&src, [-1., -2., -2.], [1., 2., 2.]))?
        .0
        .ok_or("clip")?;
    println!("clip_ns={}", start.elapsed().as_nanos());
    let mut local = Vec::new();
    for f in get(a.faces().iter())? {
        if selected(&a, f)? {
            local.push(f);
        }
    }
    let (b, r) = get(mesh_remesh::remesh(&a, &local, h))?;
    println!("clip_remesh_ns={}", start.elapsed().as_nanos());
    println!("M03-{n} h={h} local={} {r:?}", local.len());
    let b = b.ok_or("no remesh")?;
    let external = outside(&a)?;
    let after = outside(&b)?;
    check(
        external.len() == 6000 && after.len() == 6000 && local.len() == 196000,
        "scope",
    )?;
    for (ids, f) in external {
        let g = *after.get(&ids).ok_or("changed exterior")?;
        check(
            uvs(&a, f)?.map(|u| u.map(f32::to_bits)) == uvs(&b, g)?.map(|u| u.map(f32::to_bits))
                && group(&a, f)? == group(&b, g)?,
            "exterior attributes",
        )?;
        for (i, v) in ids.into_iter().enumerate() {
            let k = 3 * f + i as u32;
            let l = 3 * g + i as u32;
            check(
                get(a.position(v))?.map(f32::to_bits) == get(b.position(v))?.map(f32::to_bits)
                    && get(a.corner_normal(k))?.map(|n| n.map(f32::to_bits))
                        == get(b.corner_normal(l))?.map(|n| n.map(f32::to_bits))
                    && get(a.obj_corner_indices(k))? == get(b.obj_corner_indices(l))?,
                "exterior corner",
            )?;
        }
    }
    let mut edges = HashMap::new();
    let (mut good, mut total, mut drift) = (0, 0, 0_f64);
    let mut creases = [0.; 4];
    let mut spans: [Vec<[f32; 2]>; 4] = std::array::from_fn(|_| Vec::new());
    for f in get(b.faces().iter())? {
        let ids = get(b.triangle(f))?;
        let pts = [
            get(b.position(ids[0]))?,
            get(b.position(ids[1]))?,
            get(b.position(ids[2]))?,
        ];
        let [p, q, t] = pts;
        let normal = [0, 1, 2].map(|i| {
            let (j, k) = ((i + 1) % 3, (i + 2) % 3);
            (q[j] - p[j]) * (t[k] - p[k]) - (q[k] - p[k]) * (t[j] - p[j])
        });
        let [u, v, w] = uvs(&b, f)?;
        check(
            (v[0] - u[0]) * (w[1] - u[1]) > (v[1] - u[1]) * (w[0] - u[0]),
            "UV flip",
        )?;
        let chart = group(&b, f)?;
        let inside = selected(&b, f)?;
        for i in 0..3 {
            let n = get(b.corner_normal(3 * f + i as u32))?.ok_or("normal")?;
            check(
                (0..3).map(|i| normal[i] * n[i]).sum::<f32>() > 0.,
                "flipped",
            )?;
            let j = (i + 1) % 3;
            if let Some((other, both)) = edges.remove(&(ids[j], ids[i])) {
                let len = length(pts[i], pts[j]);
                if chart != other {
                    for [_, y, z] in [pts[i], pts[j]] {
                        drift = drift.max(((y as f64).abs() - half).hypot((z as f64).abs() - 1.));
                    }
                    let index = (pts[i][1] > 0.) as usize * 2 + (pts[i][2] > 0.) as usize;
                    creases[index] += len;
                    let mut interval = [pts[i][0], pts[j][0]];
                    interval.sort_by(f32::total_cmp);
                    spans[index].push(interval);
                } else if both && inside {
                    total += 1;
                    good += usize::from((0.8 * h..=4. * h / 3.).contains(&len));
                }
            } else {
                edges.insert((ids[i], ids[j]), (chart, inside));
            }
        }
    }
    for mut intervals in spans {
        intervals.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let mut end = -1.;
        for [lo, hi] in intervals {
            check(lo == end && hi > lo, "sharp edge gap or overlap")?;
            end = hi;
        }
        check(end == 1., "short crease")?;
    }
    let health = get(diagnose(&b))?;
    println!(
        "exterior=6000 strict={good}/{total} sharp_lengths={creases:?} drift_m={drift} drift_pct={} health={health:?}",
        100. * drift / d
    );
    check(
        creases.iter().all(|l| (l - 2_f64).abs() < 1e-9)
            && drift <= 0.0005 * d
            && total > 0
            && good * 10 >= 9 * total
            && health.boundary_edges == 4000
            && (health.area_m2 / (12. + n as f64) - 1.).abs() <= 0.002
            && (good, total) == (r.in_range, r.editable)
            && health.self_intersections == Metric::Measured(0)
            && health.inconsistent_winding_edges == 0
            && health.boundary_loops == Metric::Measured(2),
        "M03 geometry",
    )?;
    measure(
        &a,
        &b,
        d,
        Texture {
            set: 0,
            width: 4096,
            height: 4096,
        },
    )
}
fn main() -> Result<()> {
    for arg in std::env::args().skip(1) {
        let path = Path::new(&arg);
        if path.is_dir() {
            for n in 1..=5 {
                m03(&path.join(format!("M03-{n}.obj")), n)?;
            }
        } else if path.extension().is_some_and(|x| x == "obj") {
            let n = path
                .file_stem()
                .and_then(|x| x.to_str())
                .and_then(|x| x.strip_prefix("M03-"))
                .ok_or("asset name")?;
            m03(path, get(n.parse())?)?;
        } else {
            m02(path)?;
        }
    }
    Ok(())
}
