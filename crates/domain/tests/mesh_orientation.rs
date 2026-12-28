use energon_core::Column;
use energon_domain::{
    Fault, Mesh, MeshColumns, SourceTransform,
    mesh_diagnostics::diagnose,
    mesh_repair::{
        OrientationScope::{self, Whole},
        Verdict, orient_mesh,
    },
    read_mesh_obj_bytes, write_mesh_obj_bytes,
};

type Tri = [u32; 3];
const TET: [[f32; 3]; 4] = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
const OUT: [Tri; 4] = [[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
const BOWL: [[f32; 3]; 5] = [
    [0., 0., -1.],
    [1., 0., 0.],
    [0., 1., 0.],
    [-1., 0., 0.],
    [0., -1., 0.],
];
const OPEN: [Tri; 4] = [[0, 2, 1], [0, 3, 2], [0, 4, 3], [0, 1, 4]];
const STRIP: [[f32; 3]; 6] = [
    [0., 0., 0.],
    [0., 1., 0.],
    [1., 0., 0.],
    [1., 1., 0.],
    [2., 0., 1.],
    [2., 1., -1.],
];
const MOBIUS: [Tri; 6] = [
    [0, 2, 1],
    [1, 2, 3],
    [2, 4, 3],
    [3, 4, 5],
    [4, 1, 5],
    [5, 1, 0],
];

fn reverse([a, b, c]: Tri) -> Tri {
    [a, c, b]
}

fn error(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}

fn mesh(points: &[[f32; 3]], tris: &[Tri]) -> Result<Mesh, String> {
    let n = tris.len();
    let column = |offset: usize| {
        Column::from_slice(&(0..n * 3).map(|i| (i + offset) as f32).collect::<Vec<_>>())
    };
    let mut m = Mesh::new(MeshColumns {
        positions: std::array::from_fn(|k| {
            Column::from_slice(&points.iter().map(|p| p[k]).collect::<Vec<_>>())
        }),
        vertex_rgb: Some(Column::from_slice(
            &(0..points.len() as u32).collect::<Vec<_>>(),
        )),
        vertex_normals: Some([0., 1., 0.].map(|x| Column::filled(points.len(), x))),
        corner_vertices: Column::from_slice(tris.as_flattened()),
        uv_sets: vec![[column(0), column(123)], [column(500), column(222)]],
        corner_normals: Some(std::array::from_fn(|axis| {
            Column::from_slice(
                &(0..n * 3)
                    .map(|i| if i % 3 == axis { 1. } else { -0. })
                    .collect::<Vec<_>>(),
            )
        })),
        face_groups: Some(Column::from_slice(&(0..n as u32).collect::<Vec<_>>())),
        face_materials: Some(Column::from_slice(&(0..n as u32).rev().collect::<Vec<_>>())),
    })
    .map_err(error)?;
    for i in 0..n as u32 {
        m.mark_seam(3 * i + i % 3).map_err(error)?;
    }
    Ok(m)
}

fn attributes(
    before: &Mesh,
    after: &Mesh,
    flipped: &[u32],
) -> Result<(), energon_core::StorageError> {
    assert_eq!(
        before.vertices().iter()?.collect::<Vec<_>>(),
        after.vertices().iter()?.collect::<Vec<_>>()
    );
    assert_eq!(
        before.faces().iter()?.collect::<Vec<_>>(),
        after.faces().iter()?.collect::<Vec<_>>()
    );
    for v in before.vertices().iter()? {
        assert_eq!(before.position(v)?, after.position(v)?);
        assert_eq!(before.vertex_normal(v)?, after.vertex_normal(v)?);
        assert_eq!(before.vertex_rgb(v)?, after.vertex_rgb(v)?);
    }
    for f in before.faces().iter()? {
        let swap = flipped.contains(&f);
        assert_eq!(before.face_material(f)?, after.face_material(f)?);
        assert_eq!(before.obj_names(f)?, after.obj_names(f)?);
        let group = |m: &Mesh| {
            m.columns()
                .face_groups
                .as_ref()
                .map(|g| g.get(f as usize))
                .transpose()
        };
        assert_eq!(group(before)?, group(after)?);
        assert_eq!(
            before.columns().uv_sets.len(),
            after.columns().uv_sets.len()
        );
        for local in 0..3 {
            let dst = f * 3 + local;
            let src = if swap { f * 3 + (3 - local) % 3 } else { dst };
            assert_eq!(before.corner_vertex(src)?, after.corner_vertex(dst)?);
            assert_eq!(
                before.obj_corner_indices(src)?,
                after.obj_corner_indices(dst)?
            );
            assert_eq!(
                before.corner_normal(src)?.map(|n| n.map(f32::to_bits)),
                after.corner_normal(dst)?.map(|n| n.map(f32::to_bits))
            );
            for set in 0..before.columns().uv_sets.len() {
                assert_eq!(
                    before.corner_uv(set, src)?.map(f32::to_bits),
                    after.corner_uv(set, dst)?.map(f32::to_bits)
                );
            }
            let edge = if swap { f * 3 + 2 - local } else { dst };
            assert_eq!(before.seam_marked(edge)?, after.seam_marked(dst)?);
        }
    }
    Ok(())
}

#[test]
fn every_local_flip_pattern_of_closed_and_open_shells_is_idempotent() -> Result<(), String> {
    for (points, target, verdict) in [
        (&TET[..], OUT, Verdict::Closed { depth: 0 }),
        (&BOWL[..], OPEN, Verdict::Open),
    ] {
        for mask in 0..16 {
            let mut source = target;
            let mut flips = Vec::new();
            for (i, t) in source.iter_mut().enumerate() {
                if mask & (1 << i) != 0 {
                    *t = reverse(*t);
                    flips.push(i as u32);
                }
            }
            let before = mesh(points, &source)?;
            let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
            assert_eq!(r.regions[0].verdict, verdict);
            assert_eq!(r.flipped_faces, flips);
            assert_eq!(next.is_none(), mask == 0);
            let fixed = next.as_ref().unwrap_or(&before);
            attributes(&before, fixed, &flips).map_err(error)?;
            for (i, t) in target.iter().enumerate() {
                assert_eq!(fixed.triangle(i as u32).map_err(error)?, *t);
            }
            assert_eq!(
                diagnose(fixed).map_err(error)?.inconsistent_winding_edges,
                0
            );
            let (again, r) = orient_mesh(fixed, Whole).map_err(error)?;
            assert!(again.is_none() && r.flipped_faces.is_empty());
        }
    }
    Ok(())
}

#[test]
fn translated_nested_cavities_alternate_and_aabb_overlap_is_not_containment() -> Result<(), String>
{
    let mut points = Vec::new();
    let mut faces = Vec::new();
    for (shift, scale, inward) in [
        (0., 128., true),
        (8., 64., false),
        (16., 8., true),
        (100., 8., false),
        (200., 16., true),
    ] {
        let base = points.len() as u32;
        points.extend(TET.map(|p| p.map(|v| 10_000_000. + shift + v * scale)));
        faces.extend(
            OUT.map(|t| if inward { reverse(t) } else { t })
                .map(|t| t.map(|v| v + base)),
        );
    }
    let before = mesh(&points, &faces)?;
    let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
    let flipped: Vec<_> = (0..12).chain(16..20).collect();
    assert_eq!(r.flipped_faces, flipped);
    let next = next.ok_or("missing oriented mesh")?;
    attributes(&before, &next, &flipped).map_err(error)?;
    for (region, depth) in r.regions.iter().zip([0, 1, 2, 0, 0]) {
        assert_eq!(region.verdict, Verdict::Closed { depth });
    }
    assert!(orient_mesh(&next, Whole).map_err(error)?.0.is_none());
    let (_, partial) =
        orient_mesh(&before, OrientationScope::Faces((4..8).collect())).map_err(error)?;
    assert_eq!(partial.flipped_faces, vec![4, 5, 6, 7]);
    assert_eq!(partial.regions[0].verdict, Verdict::Closed { depth: 1 });
    Ok(())
}

#[test]
fn partial_face_and_vertex_edits_preserve_all_unselected_rows_and_tombstones() -> Result<(), String>
{
    let mut before = mesh(
        &TET,
        &[[0, 1, 2], [0, 1, 2], [0, 3, 1], [0, 2, 3], [1, 3, 2]],
    )?;
    before.delete_face(0).map_err(error)?;
    for scope in [
        OrientationScope::Faces([1].into()),
        OrientationScope::Vertices([0, 1, 2].into()),
    ] {
        let (next, report) = orient_mesh(&before, scope).map_err(error)?;
        assert_eq!(report.flipped_faces, [1]);
        assert_eq!(report.regions[0].faces, [1]);
        attributes(&before, &next.ok_or("missing oriented mesh")?, &[1]).map_err(error)?;
    }
    assert!(matches!(
        orient_mesh(&before, OrientationScope::Vertices([0, 1].into())),
        Err(Fault::EmptySelection)
    ));
    assert_eq!(before.triangle(1).map_err(error)?, [0, 1, 2]);
    Ok(())
}

#[test]
fn obj_declared_normals_uv_and_group_identity_follow_corners() -> Result<(), String> {
    let input=b"v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nvt 0 0\nvt 1 0\nvt 0 1\nvt 1 0\nvn 1 0 0\nvn 0 1 0\nvn 0 0 1\nvn 0 0 1\ng bottom\nf 1/1/1 2/4/4 3/3/2\ng top\nf 1/1/1 2/2/2 4/3/3\nf 1/1/1 4/2/2 3/3/3\nf 2/1/1 3/2/2 4/3/3\n";
    let tx = SourceTransform::identity();
    let before = read_mesh_obj_bytes(input, &tx).map_err(error)?;
    let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
    assert_eq!(r.flipped_faces, [0]);
    let next = next.ok_or("missing oriented mesh")?;
    attributes(&before, &next, &[0]).map_err(error)?;
    assert_eq!(
        next.obj_corner_indices(2).map_err(error)?,
        (Some(3), Some(3))
    );
    let bytes = write_mesh_obj_bytes(&next).map_err(error)?;
    let read = read_mesh_obj_bytes(&bytes, &tx).map_err(error)?;
    assert_eq!(read.triangle(0).map_err(error)?, OUT[0]);
    for c in 0..12 {
        assert_eq!(
            read.corner_normal(c).map_err(error)?,
            next.corner_normal(c).map_err(error)?
        );
        assert_eq!(
            read.corner_uv(0, c).map_err(error)?,
            next.corner_uv(0, c).map_err(error)?
        );
    }
    Ok(())
}

#[test]
fn conflict_flat_double_sided_shallow_and_zero_volume_regions_are_never_partially_fixed()
-> Result<(), String> {
    let flat = [[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]];
    let mut thin = TET;
    thin[3][2] = 1e-13;
    let mut shallow = BOWL;
    shallow[0][2] = -1e-5;
    for (before, reason) in [
        (mesh(&STRIP, &MOBIUS)?, Verdict::NonOrientable),
        (mesh(&flat, &[[0, 1, 2]])?, Verdict::InsufficientEvidence),
        (
            mesh(&flat, &[[0, 1, 2], [0, 3, 2]])?,
            Verdict::InsufficientEvidence,
        ),
        (
            mesh(&flat, &[[0, 1, 2], [2, 1, 0]])?,
            Verdict::InsufficientEvidence,
        ),
        (mesh(&flat, &OUT)?, Verdict::InsufficientEvidence),
        (
            mesh(&thin, &OUT.map(reverse))?,
            Verdict::InsufficientEvidence,
        ),
        (
            mesh(&shallow, &[OPEN[0], reverse(OPEN[1]), OPEN[2], OPEN[3]])?,
            Verdict::InsufficientEvidence,
        ),
    ] {
        for scope in [Whole, OrientationScope::Faces([0].into())] {
            let (after, r) = orient_mesh(&before, scope).map_err(error)?;
            assert!(after.is_none() && r.flipped_faces.is_empty());
            assert_eq!(r.regions.len(), 1);
            assert_eq!(r.regions[0].verdict, reason);
        }
    }
    Ok(())
}

#[test]
fn overfull_edges_do_not_join_or_propagate_between_surfaces() -> Result<(), String> {
    let m = mesh(&BOWL, &[[0, 1, 2], [0, 1, 3], [0, 4, 1]])?;
    let (after, r) = orient_mesh(&m, Whole).map_err(error)?;
    assert!(after.is_none());
    assert_eq!(r.regions.len(), 3);
    assert!(
        r.regions
            .iter()
            .all(|p| p.faces.len() == 1 && p.verdict == Verdict::InsufficientEvidence)
    );
    Ok(())
}

#[test]
fn permutation_and_cyclic_corner_invariance_in_mixed_repair() -> Result<(), String> {
    let mut points = Vec::new();
    let mut tris = Vec::new();
    for (p, t) in [
        (&TET[..], &OUT[..]),
        (&BOWL[..], &OPEN[..]),
        (&STRIP[..], &MOBIUS[..]),
        (&TET[..], &OUT[..1]),
    ] {
        let base = points.len() as u32;
        points.extend(p.iter().map(|&pt| pt.map(|x| x + base as f32)));
        tris.extend(t.iter().map(|tri| tri.map(|v| v + base)));
    }
    for i in [1, 3, 4, 6, 8, 14] {
        tris[i] = reverse(tris[i]);
    }
    for seed in 0..30 {
        let mut order: Vec<_> = (0..tris.len()).collect();
        order.rotate_left(seed % tris.len());
        if seed % 2 == 0 {
            order.reverse();
        }
        let rotated: Vec<_> = order
            .iter()
            .map(|&i| {
                let mut t = tris[i];
                t.rotate_left((seed + i) % 3);
                t
            })
            .collect();
        let before = mesh(&points, &rotated)?;
        let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
        attributes(
            &before,
            &next.ok_or("missing oriented mesh")?,
            &r.flipped_faces,
        )
        .map_err(error)?;
        let remap = |ids: &[u32]| {
            let mut source: Vec<_> = ids.iter().map(|&i| order[i as usize]).collect();
            source.sort_unstable();
            source
        };
        assert_eq!(remap(&r.flipped_faces), [1, 3, 4, 6]);
        assert_eq!(r.regions.len(), 4);
        for (region, (start, end, verdict)) in r.regions.iter().zip([
            (0, 4, Verdict::Closed { depth: 0 }),
            (4, 8, Verdict::Open),
            (8, 14, Verdict::NonOrientable),
            (14, 15, Verdict::InsufficientEvidence),
        ]) {
            assert_eq!(region.verdict, verdict);
            assert_eq!(remap(&region.faces), (start..end).collect::<Vec<_>>());
        }
    }
    Ok(())
}

#[test]
fn sampled_hemisphere_keeps_its_rim_across_translation_scale_and_reordering() -> Result<(), String>
{
    // Latitude rings on the lower hemisphere. The ordered cross products
    // point away from the sphere center even on the outermost ring.
    let mut points = vec![[0., 0., -1.]];
    let mut outward = Vec::new();
    let sectors = 24;
    for ring in 0..4 {
        let latitude = std::f32::consts::FRAC_PI_2 * (ring + 1) as f32 / 4.;
        for i in 0..sectors {
            let angle = std::f32::consts::TAU * i as f32 / sectors as f32;
            points.push([
                latitude.sin() * angle.cos(),
                latitude.sin() * angle.sin(),
                -latitude.cos(),
            ]);
            let a = 1 + ring * sectors + i;
            let b = 1 + ring * sectors + (i + 1) % sectors;
            if ring == 0 {
                outward.push([0, b, a]);
            } else {
                outward.extend([[a - sectors, b, a], [a - sectors, b - sectors, b]]);
            }
        }
    }
    for (scale, shift) in [(1., 0.), (1e-18, 0.), (1e20, 0.), (8., 1_000_000.)] {
        let points: Vec<_> = points
            .iter()
            .map(|p| p.map(|x| scale * x + shift))
            .collect();
        outward.reverse();
        for (i, t) in outward.iter_mut().enumerate() {
            t.rotate_left(i % 3);
        }
        let input: Vec<_> = outward
            .iter()
            .copied()
            .enumerate()
            .map(|(i, t)| if i % 4 == 0 { t } else { reverse(t) })
            .collect();
        let before = mesh(&points, &input)?;
        let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
        assert_eq!(r.regions[0].verdict, Verdict::Open);
        let fixed = next.ok_or("missing oriented mesh")?;
        attributes(&before, &fixed, &r.flipped_faces).map_err(error)?;
        assert_eq!(
            diagnose(&fixed).map_err(error)?.boundary_edges,
            sectors as usize
        );
        for (i, t) in outward.iter().enumerate() {
            assert_eq!(fixed.triangle(i as u32).map_err(error)?, *t);
        }
        assert!(orient_mesh(&fixed, Whole).map_err(error)?.0.is_none());
    }
    Ok(())
}

#[test]
fn exact_volume_and_containment_keep_thin_cavities_in_either_direction() -> Result<(), String> {
    let points = [
        [-1., -1., 0.],
        [1., -1., 0.],
        [0., 1., 0.],
        [0., 0., 1e-11],
        [-0.05, -0.05, 2e-12],
        [0.05, -0.05, 2e-12],
        [0., 0.05, 2e-12],
        [0., 0., 6e-12],
    ];
    let mut faces = OUT.to_vec();
    faces.extend(OUT.map(|t| reverse(t).map(|v| v + 4)));
    for flip in [0..0, 0..4, 4..8, 0..8] {
        let mut input = faces.clone();
        for i in flip.clone() {
            input[i] = reverse(input[i]);
        }
        let before = mesh(&points, &input)?;
        let (next, report) = orient_mesh(&before, Whole).map_err(error)?;
        assert_eq!(
            report.flipped_faces,
            flip.map(|i| i as u32).collect::<Vec<_>>()
        );
        assert_eq!(report.regions[0].verdict, Verdict::Closed { depth: 0 });
        assert_eq!(report.regions[1].verdict, Verdict::Closed { depth: 1 });
        assert_eq!(next.is_none(), report.flipped_faces.is_empty());
        attributes(
            &before,
            next.as_ref().unwrap_or(&before),
            &report.flipped_faces,
        )
        .map_err(error)?;
    }
    Ok(())
}

#[test]
fn subdivision_and_rejected_outer_shells_preserve_nested_depth_or_abstain() -> Result<(), String> {
    let mut points = TET.map(|p| p.map(|x| x * 16.)).to_vec();
    points.extend([[1e-5, 0., 0.], [0., 1e-5, 0.]]);
    // A small corner triangle, then a cavity, an island and a disjoint solid.
    let mut faces = vec![
        [0, 5, 4],
        [4, 5, 1],
        [1, 5, 2],
        [0, 4, 3],
        [4, 1, 3],
        [0, 3, 5],
        [5, 3, 2],
        [1, 2, 3],
    ];
    for (offset, scale) in [(1., 8.), (2., 1.), (32., 1.)] {
        let base = points.len() as u32;
        points.extend(TET.map(|p| p.map(|v| v * scale + offset)));
        faces.extend(OUT.map(|t| reverse(t).map(|v| v + base)));
    }
    let before = mesh(&points, &faces)?;
    let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
    assert_eq!(r.flipped_faces, (12..20).collect::<Vec<_>>());
    for (region, depth) in r.regions.iter().zip([0, 1, 2, 0]) {
        assert_eq!(region.verdict, Verdict::Closed { depth });
    }
    attributes(
        &before,
        &next.ok_or("missing oriented mesh")?,
        &r.flipped_faces,
    )
    .map_err(error)?;

    // Collapsing one subdivision edge leaves the closed topology intact.
    points[4] = points[0];
    let before = mesh(&points, &faces)?;
    let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
    assert_eq!(r.flipped_faces, (16..20).collect::<Vec<_>>());
    assert!(
        r.regions[..3]
            .iter()
            .all(|r| r.verdict == Verdict::InsufficientEvidence)
    );
    attributes(
        &before,
        &next.ok_or("missing oriented mesh")?,
        &r.flipped_faces,
    )
    .map_err(error)?;
    let (next, r) =
        orient_mesh(&before, OrientationScope::Faces((8..12).collect())).map_err(error)?;
    assert!(next.is_none() && r.flipped_faces.is_empty());
    assert_eq!(r.regions[0].verdict, Verdict::InsufficientEvidence);
    Ok(())
}

#[test]
fn nonorientable_and_zero_volume_closed_candidates_cannot_disappear() -> Result<(), String> {
    // Six-vertex projective plane. Every edge occurs twice.
    let projective = [
        [0, 1, 2],
        [0, 1, 3],
        [0, 2, 4],
        [0, 3, 5],
        [0, 4, 5],
        [1, 2, 5],
        [1, 3, 4],
        [1, 4, 5],
        [2, 3, 4],
        [2, 3, 5],
    ];
    for (mut points, mut faces, reason) in [
        (
            vec![
                [0., 0., 0.],
                [10., 0., 0.],
                [0., 10., 0.],
                [0., 0., 10.],
                [5., 4., 4.],
                [6., 3., 5.],
            ],
            projective.to_vec(),
            Verdict::NonOrientable,
        ),
        // Coplanar but with positive extent on all three axes.
        (
            vec![
                [0., 0., 0.],
                [10., 0., 10.],
                [0., 10., 10.],
                [10., 10., 20.],
            ],
            OUT.to_vec(),
            Verdict::InsufficientEvidence,
        ),
    ] {
        let base = points.len() as u32;
        points.extend(TET.map(|p| p.map(|x| x + 1.)));
        faces.extend(OUT.map(|t| reverse(t).map(|v| v + base)));
        let before = mesh(&points, &faces)?;
        let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
        assert!(next.is_none() && r.flipped_faces.is_empty());
        assert_eq!(r.regions[0].verdict, reason);
        assert_eq!(r.regions[1].verdict, Verdict::InsufficientEvidence);
    }
    Ok(())
}

#[test]
fn touching_or_crossing_an_outer_face_is_ambiguous_even_away_from_the_ray() -> Result<(), String> {
    let mut faces = OUT.to_vec();
    faces.extend(OUT.map(|t| reverse(t).map(|v| v + 4)));
    for z in [8., 9.] {
        let mut points = TET.map(|p| p.map(|x| x * 10.)).to_vec();
        points.extend([[1., 1., 1.], [2., 1., 1.], [1., 2., 1.], [1., 1., z]]);
        let before = mesh(&points, &faces)?;
        let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
        assert!(next.is_none() && r.flipped_faces.is_empty());
        assert_eq!(r.regions[1].verdict, Verdict::InsufficientEvidence);
    }
    Ok(())
}

#[test]
fn overfull_edges_split_orientation_but_keep_the_possible_enclosing_bounds() -> Result<(), String> {
    // Doubling each octahedron face blocks every edge. No individual
    // triangle box encloses the cavity, but the blocked group might.
    let mut points = vec![
        [4., 0., 0.],
        [0., 4., 0.],
        [-4., 0., 0.],
        [0., -4., 0.],
        [0., 0., 4.],
        [0., 0., -4.],
    ];
    let mut faces = Vec::new();
    for i in 0..4 {
        for pole in [4, 5] {
            faces.extend([[i, (i + 1) % 4, pole]; 2]);
        }
    }
    points.extend(TET.map(|p| p.map(|x| x - 0.25)));
    faces.extend(OUT.map(|t| reverse(t).map(|v| v + 6)));
    let before = mesh(&points, &faces)?;
    let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
    assert!(next.is_none() && r.flipped_faces.is_empty());
    assert_eq!(r.regions.len(), 17);
    assert!(
        r.regions
            .iter()
            .all(|r| r.verdict == Verdict::InsufficientEvidence)
    );
    Ok(())
}

#[test]
fn every_tetrahedron_numbering_agrees_across_the_exact_area_threshold() -> Result<(), String> {
    // The longest edge has squared length 2 and the cross product has
    // magnitude h. These 33 stored f32 heights straddle h = 4 / 10^12.
    let mut counts = [0; 2];
    for step in 0..33 {
        let h = f32::from_bits(0x2c8c_bc4c + 8 * step);
        // For this exponent h = mantissa / 2^61. Compare as integers.
        let significand = u128::from((h.to_bits() & 0x7f_ffff) | (1 << 23));
        let pass = significand * 1_000_000_000_000 > 4_u128 << 61;
        let original = [[1., 1., 0.], [0., 0., 0.], [0., h, 0.], [0., 0., 1.]];
        for a in 0..4 {
            for b in 0..4 {
                for c in 0..4 {
                    if a == b || b == c || a == c {
                        continue;
                    }
                    let ids = [a, b, c, 6 - a - b - c];
                    let mut points = [[0.; 3]; 4];
                    for (i, id) in ids.iter().enumerate() {
                        points[*id as usize] = original[i];
                    }
                    let mut faces = OUT.map(|t| t.map(|v| ids[v as usize]));
                    faces.rotate_left(a as usize);
                    for (i, t) in faces.iter_mut().enumerate() {
                        t.rotate_left((i + b as usize) % 3);
                    }
                    let before = mesh(&points, &faces)?;
                    let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
                    let expected = if pass {
                        Verdict::Closed { depth: 0 }
                    } else {
                        Verdict::InsufficientEvidence
                    };
                    assert_eq!(r.regions[0].verdict, expected, "{h:?} {ids:?}");
                    assert_eq!(
                        r.flipped_faces,
                        if pass { vec![0, 1, 2, 3] } else { vec![] }
                    );
                    assert_eq!(next.is_some(), pass);
                    counts[usize::from(pass)] += 1;
                }
            }
        }
    }
    assert_eq!(counts, [408, 384]);
    Ok(())
}

#[test]
fn exact_equality_abstains_and_the_next_height_is_accepted_at_multiple_scales() -> Result<(), String>
{
    // 5^12 is not a single f32 but is the exact difference of these two
    // endpoints. At h = 2^-11, 5^12 * h == 2 * 10^-12 * (5^12)^2.
    let h = 2_f32.powi(-11);
    for scale in [2_f32.powi(-100), 1., 2_f32.powi(90)] {
        for height in [h.next_down(), h, h.next_up()] {
            let points = [
                [-1., 0., 0.],
                [244140624., 0., 0.],
                [0., height, 0.],
                [0., 0., 1.],
            ]
            .map(|p| p.map(|v| v * scale));
            let before = mesh(&points, &OUT.map(reverse))?;
            let (next, r) = orient_mesh(&before, Whole).map_err(error)?;
            let pass = height > h;
            assert_eq!(next.is_some(), pass, "{scale:?} {height:?}");
            assert_eq!(
                r.regions[0].verdict,
                if pass {
                    Verdict::Closed { depth: 0 }
                } else {
                    Verdict::InsufficientEvidence
                }
            );
        }
    }
    Ok(())
}

#[test]
fn vertex_renumbering_preserves_open_samples_and_mixed_region_reports() -> Result<(), String> {
    let mut pts = TET.to_vec();
    let mut faces = OUT.map(reverse).to_vec();
    let center = pts.len() as u32;
    pts.push([4., 0., -1.]);
    // More faces than the sample budget, with nonuniform rim heights.
    for i in 0..31 {
        let a = i as f32 * std::f32::consts::TAU / 31.;
        pts.push([4. + a.cos(), a.sin(), 0.12 * (3. * a).cos()]);
        let tri = [center, center + 1 + i, center + 1 + (i + 1) % 31];
        faces.push(if i % 2 == 0 { tri } else { reverse(tri) });
    }
    let (_, expected) = orient_mesh(&mesh(&pts, &faces)?, Whole).map_err(error)?;
    assert_eq!(expected.regions[0].verdict, Verdict::Closed { depth: 0 });
    assert_eq!(expected.regions[1].verdict, Verdict::Open);
    for step in 0..pts.len() {
        let mut ids: Vec<_> = (0..pts.len() as u32).rev().collect();
        ids.rotate_left(step);
        let mut reordered = pts.clone();
        for (i, p) in pts.iter().enumerate() {
            reordered[ids[i] as usize] = *p;
        }
        let remapped: Vec<_> = faces.iter().map(|t| t.map(|v| ids[v as usize])).collect();
        let (_, actual) = orient_mesh(&mesh(&reordered, &remapped)?, Whole).map_err(error)?;
        assert_eq!(actual, expected);
    }
    Ok(())
}
