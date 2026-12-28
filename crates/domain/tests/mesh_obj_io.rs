use energon_core::{
    Column, PAGE_BYTES,
    transaction::{Fault, Metadata},
};
use energon_domain::{
    AxisConvention, ContractError, LengthUnit, Mat3, Mat4, Mesh, MeshColumns, MeshObjError,
    ObjProblem as Problem, Object, Scene, SceneStore, SignedAxis, SourceTransform,
    read_mesh_obj_bytes, read_mesh_obj_reader, write_mesh_obj_bytes, write_mesh_obj_writer,
    write_mesh_ply_bytes,
};
use std::io::{self, Read, Write};

const TRI: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\n";
const SEAMS: &str = "\
v 0 0 0
v 1 0 0
v 0 1 0
v 0 0 1
vt 0 0
vt 1 0
vt 0 1
vt 0.5 0.5
vt 0 0
vn 0 0 1
vn 1 0 0
vn 0 1 0
o part one
g left outer
s off
f 1/1/1 2/2/1 3/3/1
g right
f 1/4/2 3/3/2 4/2/2
o 另一个
s 3
f 1/5/3 4/2/3 2/3/3
";

fn read(input: &str) -> Mesh {
    read_mesh_obj_bytes(input.as_bytes(), &SourceTransform::identity()).unwrap()
}

fn export(mesh: &Mesh) -> String {
    String::from_utf8(write_mesh_obj_bytes(mesh).unwrap()).unwrap()
}

#[test]
fn three_islands_keep_coincident_uv_ids_object_and_group_membership() {
    let mesh = read(SEAMS);
    assert_eq!(mesh.vertices().iter().unwrap().count(), 4);
    assert!(mesh.columns().vertex_normals.is_none());
    assert_eq!(mesh.columns().uv_sets.len(), 1);
    for (face, uv, id, normal, object, groups) in [
        (0, [0., 0.], 0, [0., 0., 1.], "part one", "left outer"),
        (1, [0.5, 0.5], 3, [1., 0., 0.], "part one", "right"),
        (2, [0., 0.], 4, [0., 1., 0.], "另一个", "right"),
    ] {
        assert_eq!(mesh.triangle(face).unwrap()[0], 0);
        assert_eq!(mesh.corner_uv(0, face * 3), Ok(uv));
        assert_eq!(mesh.corner_normal(face * 3), Ok(Some(normal)));
        assert_eq!(
            mesh.obj_corner_indices(face * 3),
            Ok((Some(id), Some(face)))
        );
        let names = mesh.obj_names(face).unwrap().unwrap();
        assert_eq!(names.object.as_deref(), Some(object));
        assert_eq!(names.groups.as_ref(), groups);
    }
    assert_eq!(export(&mesh), SEAMS);
    assert!(write_mesh_ply_bytes(&mesh).is_err());
}

#[test]
fn editing_a_shared_uv_splits_only_that_reference_and_compaction_preserves_membership() {
    let mut mesh = read(SEAMS);
    let snapshot = mesh.clone();
    mesh.set_corner_uv(0, 4, [0.25, 0.75]).unwrap();
    let text = export(&mesh);
    assert!(text.contains("vt 0.25 0.75\nf 1/4/2 3/6/2 4/2/2"));
    assert_eq!(read(&text).corner_uv(0, 2), Ok([0., 1.]));
    mesh.delete_vertex(1).unwrap();
    assert!(mesh.obj_names(0).is_err());
    assert!(mesh.corner_normal(7).is_err());
    let live = export(&mesh);
    assert_eq!(
        live.lines()
            .filter(|s| s.starts_with("f "))
            .collect::<Vec<_>>(),
        ["f 1/4/2 2/6/2 3/2/2"]
    );
    assert_eq!(read(&live).obj_names(0), snapshot.obj_names(1));
    assert_eq!(export(&snapshot), SEAMS);
    mesh.delete_face(1).unwrap();
    assert!(matches!(
        write_mesh_obj_bytes(&mesh),
        Err(MeshObjError::Unsupported(_))
    ));
}

#[test]
fn all_four_schemas_and_relative_indices_use_table_lengths_at_each_face() {
    for (input, expected) in [
        ("-3 +2 -1", "1 2 3"),
        ("1/-1 -2/1 -1/-1", "1/1 2/1 3/1"),
        ("-3//-2 2//-1 3//1", "1//1 2//2 3//1"),
        ("-3/-1/1 2/1/-1 -1/-1/-2", "1/1/1 2/1/2 3/1/1"),
    ] {
        let input = format!(
            "{TRI}vt 0 0\nvn 0 1 0\nvn 0 0 1\n\t f  {input} # comment\r\nv 0 0 -1\nvt 1 1\nvn 1 0 0\ng a\ng\nf {expected}"
        );
        let mesh = read(&input);
        assert_eq!(mesh.triangle(0), Ok([0, 1, 2]));
        assert_eq!(mesh.obj_names(1).unwrap().unwrap().groups.as_ref(), "");
        assert_eq!(
            export(&mesh)
                .lines()
                .filter_map(|s| s.strip_prefix("f "))
                .collect::<Vec<_>>(),
            [expected, expected]
        );
    }
}

#[test]
fn reflected_non_uniform_transform_permutes_each_corner_and_restores_source_edits() {
    let tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(Mat3::from_diagonal([0.01, 0.02, -0.04]), [1e15, 2., -3.]),
        LengthUnit::Centimeter,
        SignedAxis::PosY,
    )
    .unwrap();
    let input = format!(
        "{TRI}vt 0 0\nvt 1 0\nvt 0 1\nvn 1 2 4\nvn 0 0 1\nvn 1 0 0\ng test\nf 1/3/1 2/1/2 3/2/3\n"
    );
    let mut mesh = read_mesh_obj_reader(input.as_bytes(), &tx).unwrap();
    assert_eq!(mesh.source_transform().origin_shift(), [1e15, 2., -3.]);
    assert_eq!(mesh.position(1), Ok([0.01, 0., 0.]));
    assert_eq!(mesh.position(2), Ok([0., 0.02, 0.]));
    assert_eq!(mesh.triangle(0), Ok([0, 2, 1]));
    assert_eq!(mesh.corner_uv(0, 1), Ok([1., 0.]));
    assert_eq!(mesh.corner_uv(0, 2), Ok([0., 0.]));
    assert_eq!(mesh.corner_normal(1), Ok(Some([1., 0., 0.])));
    assert_eq!(mesh.corner_normal(2), Ok(Some([0., 0., -1.])));
    let normal = mesh.corner_normal(0).unwrap().unwrap();
    for (a, b) in normal.into_iter().zip([1., 1., -1.]) {
        assert!((a - b / 3_f32.sqrt()).abs() < 1e-6);
    }
    assert_eq!(export(&mesh), input);
    mesh.set_position(0, [0.125, 0.25, 0.5]).unwrap();
    mesh.set_corner_uv(0, 1, [0.5, 0.25]).unwrap();
    let text = export(&mesh);
    assert!(text.starts_with("v 12.5 12.5 -12.5\n"));
    assert!(text.ends_with("vt 0.5 0.25\nf 1/3/1 2/1/2 3/4/3\n"));
}

#[test]
fn z_up_centimeters_with_explicit_shift_and_room_translation() {
    let tx = SourceTransform::from_convention(
        AxisConvention::Z_UP_RH,
        LengthUnit::Centimeter,
        [1., 0., 0.],
    )
    .unwrap()
    .with_origin_shift([1., 1., -1.])
    .unwrap();
    let input = "v 100 200 300\nv 200 200 300\nv 100 300 300\nvn 0 0 2\nf 1//1 2//1 3//1\n";
    let mesh = read_mesh_obj_bytes(input.as_bytes(), &tx).unwrap();
    assert_eq!(mesh.source_transform(), &tx);
    assert_eq!(mesh.position(0), Ok([1., 2., -1.]));
    assert_eq!(mesh.corner_normal(1), Ok(Some([0., 1., 0.])));
    assert_eq!(export(&mesh), input);
}

#[test]
fn decimal_coordinates_auto_anchor_even_under_identity_and_refuse_unrepresentable_edits() {
    let input =
        "v 1000000000000.125 0 0\nv 1000000000000.25 0 0\nv 1000000000000.125 1 0\nf 1 2 3\n";
    let mut mesh = read(input);
    assert_eq!(
        mesh.source_transform().origin_shift(),
        [1e12 + 0.125, 0., 0.]
    );
    assert_eq!(mesh.position(1), Ok([0.125, 0., 0.]));
    assert_eq!(export(&mesh), input);
    mesh.set_position(0, [1e-5, 0., 0.]).unwrap();
    assert!(matches!(
        write_mesh_obj_bytes(&mesh),
        Err(MeshObjError::Export {
            field: "v",
            row: 0,
            ..
        })
    ));
    let tx = SourceTransform::identity()
        .with_origin_shift([1e15, 0., 0.])
        .unwrap();
    assert!(matches!(
        read_mesh_obj_bytes(input.as_bytes(), &tx),
        Err(MeshObjError::Input {
            problem: Problem::Precision("v"),
            ..
        })
    ));
}

fn reject(input: &str, line: usize, expected: Problem) {
    match read_mesh_obj_bytes(input.as_bytes(), &SourceTransform::identity()) {
        Err(MeshObjError::Input {
            line: actual,
            problem,
        }) => {
            assert_eq!(actual, line, "{input}");
            assert_eq!(problem, expected, "{input}");
        }
        _ => panic!("expected located rejection for {input}"),
    }
}

fn bad_index(table: &'static str, corner: usize, raw: i64, count: usize) -> Problem {
    Problem::Index {
        table,
        corner,
        error: ContractError::IndexOutOfBounds {
            element_index: 0,
            vertex_index: raw,
            vertex_count: count,
        },
    }
}

#[test]
fn bounds_report_face_table_signed_index_and_corner_including_invalid_fixture() {
    reject(
        include_str!("../../../benchmarks/m0/negative/invalid.obj"),
        4,
        bad_index("v", 2, 4, 3),
    );
    reject("f 1 2 3", 1, bad_index("v", 0, 1, 0));
    for (token, table, raw, count) in [
        ("0", "v", 0, 3),
        ("-4", "v", -4, 3),
        ("-9223372036854775808", "v", i64::MIN, 3),
        ("2/-2", "vt", -2, 1),
        ("2/0", "vt", 0, 1),
        ("2/2", "vt", 2, 1),
        ("2//-2", "vn", -2, 1),
        ("2//0", "vn", 0, 1),
        ("2/1/2", "vn", 2, 1),
    ] {
        reject(
            &format!("{TRI}vt 1 1\nvn 0 0 1\nf 1 {token} 3\nv 2 2 2"),
            6,
            bad_index(table, 1, raw, count),
        );
    }
}

#[test]
fn truncated_malformed_missing_and_unrepresentable_records_are_located() {
    reject("# empty", 2, Problem::Missing("v"));
    reject(TRI, 4, Problem::Missing("f"));
    reject("v 0 2", 1, Problem::Missing("z"));
    reject("vt 0", 1, Problem::Missing("v"));
    reject("vn 1 2", 1, Problem::Missing("nz"));
    reject(
        "v 0 0 0 1",
        1,
        Problem::InvalidRecord("extra numeric component"),
    );
    reject("vt 1000000000.5 1", 1, Problem::Precision("vt"));
    reject(
        "vn 0 0 0",
        1,
        Problem::Contract(ContractError::ZeroDirectionVector { norm: 0. }),
    );
    reject("l 1 2", 1, Problem::UnsupportedDirective("l".into()));
    reject(
        &format!("{TRI}vt 0 1\nf 1/1 2 3/1"),
        5,
        Problem::InconsistentAttributes { corner: 1 },
    );
    for (face, arity) in [("1 2", 2), ("1 2 3 1", 4)] {
        reject(
            &format!("{TRI}f {face}"),
            4,
            Problem::Contract(ContractError::UnsupportedFaceArity {
                face_index: 0,
                arity,
            }),
        );
    }
    for token in ["3/", "3//", "3/1/", "3/1/1/1", "3///1", "/1/1", "x", "1.0"] {
        reject(
            &format!("{TRI}f 1 2 {token}"),
            4,
            Problem::MalformedCorner {
                corner: 2,
                token: token.into(),
            },
        );
    }
    for (record, field, row) in [
        ("v NaN 0 0", "x", 3),
        ("vt 0 inf", "v", 0),
        ("vn 1 -inf 0", "ny", 0),
    ] {
        reject(
            &format!("{TRI}{record}"),
            4,
            Problem::Contract(ContractError::NonFiniteValue {
                field,
                index: Some(row),
            }),
        );
    }
}

#[test]
fn external_materials_rejected_even_after_valid_faces_with_or_without_reference() {
    for (directive, reference) in [
        ("mtllib", "missing.mtl"),
        ("mtllib", "a.mtl b.mtl"),
        ("usemtl", "Unknown Paint"),
        ("usemtl", ""),
        ("mtllib", ""),
    ] {
        reject(
            &format!("{TRI}f 1 2 3\n {directive} {reference} # comment"),
            5,
            Problem::Material {
                directive,
                reference: reference.into(),
            },
        );
    }
}

#[test]
fn source_precision_and_corner_index_pages_are_charged_to_the_store() {
    let mut scene = Scene::default();
    scene.insert(Object::Mesh(read(SEAMS))).unwrap();
    let meta = |name: &str| Metadata {
        name: name.into(),
        rev: 1,
    };
    // 3 position, 1 vertex reference, 5 corner channels, 1 group, 2 masks,
    // 16 original f64 word columns and 2 original attribute references.
    let bytes = 30 * PAGE_BYTES;
    assert!(matches!(
        SceneStore::new(scene.clone(), 1, bytes - 1, meta),
        Err(Fault::ResourceLimit)
    ));
    assert_eq!(
        SceneStore::new(scene, 1, bytes, meta).unwrap().usage(),
        (bytes, 0)
    );
}

#[test]
fn canonical_mesh_writer_checks_unsupported_columns_nonfinite_edits_and_io_errors() {
    let mut columns = MeshColumns {
        positions: std::array::from_fn(|i| {
            Column::from_slice(&[[0., 1., 0.], [0., 0., 1.], [0.; 3]][i])
        }),
        corner_vertices: Column::from_slice(&[0, 1, 2]),
        uv_sets: vec![[
            Column::from_slice(&[0., 1., 0.]),
            Column::from_slice(&[0., 0., 1.]),
        ]],
        corner_normals: Some([
            Column::filled(3, 0.),
            Column::filled(3, 0.),
            Column::filled(3, 1.),
        ]),
        ..Default::default()
    };
    let mut mesh = Mesh::new(columns.clone()).unwrap();
    let text = export(&mesh);
    assert!(text.ends_with("f 1/1/1 2/2/2 3/3/3\n"));
    assert_eq!(read(&text).corner_uv(0, 1), Ok([1., 0.]));
    mesh.set_corner_uv(0, 2, [0., f32::INFINITY]).unwrap();
    assert!(matches!(
        write_mesh_obj_bytes(&mesh),
        Err(MeshObjError::Export {
            field: "vt",
            row: 2,
            ..
        })
    ));
    columns.face_materials = Some(Column::filled(1, 0));
    assert!(matches!(
        write_mesh_obj_bytes(&Mesh::new(columns).unwrap()),
        Err(MeshObjError::Unsupported(_))
    ));

    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    assert!(matches!(
        read_mesh_obj_reader(Broken, &SourceTransform::identity()),
        Err(MeshObjError::Io(_))
    ));
    assert!(matches!(
        write_mesh_obj_writer(&read(SEAMS), Broken),
        Err(MeshObjError::Io(_))
    ));
}

#[test]
fn repeated_names_and_empty_scopes_do_not_collapse() {
    let input =
        format!("{TRI}o a\ng first second\nf 1 2 3\no a\ng first second\nf 3 1 2\ng\ng unused\n");
    let mesh = read(&input);
    assert_eq!(export(&mesh), input);
    let ids = mesh.columns().face_groups.as_ref().unwrap();
    assert_ne!(ids.get(0), ids.get(1));
    assert_eq!(mesh.obj_names(0), mesh.obj_names(1));
}

#[test]
fn bounded_utf8_lines_and_mixed_schema_across_faces_are_checked() {
    let oversized = "#".repeat(1024 * 1024 + 1);
    reject(&oversized, 1, Problem::InvalidRecord("line exceeds 1 MiB"));
    assert!(matches!(
        read_mesh_obj_bytes(b"# line one\nv \xff", &SourceTransform::identity()),
        Err(MeshObjError::Input {
            line: 2,
            problem: Problem::InvalidRecord("UTF-8")
        })
    ));
    reject(
        &format!("{TRI}f 1 2 3\nvn 0 1 0\nf 1//1 2//1 3//1"),
        6,
        Problem::InconsistentAttributes { corner: 0 },
    );
    reject(
        &format!("{TRI}f 1 2 3\nf 1 2 3\\"),
        5,
        Problem::InvalidRecord("NUL or line continuation"),
    );
}

#[test]
fn editable_columns_and_lossless_roundtrip_pass_independent_decimal_bounds() {
    let input = "v 0.123456789123 0 0\nv 1.123456789123 0 0\nv 0.123456789123 1 0\nvt 0.123456789123 0.987654321987\nvn 1 2 3\nf 1/1/1 2/1/1 3/1/1\n";
    let mesh = read(input);
    let world = mesh.position(0).unwrap().map(f64::from);
    assert!((world[0] - 0.123456789123).abs() < 1e-6 * 2_f64.sqrt());
    let uv = mesh.corner_uv(0, 0).unwrap().map(f64::from);
    assert!((uv[0] - 0.123456789123).abs() < 1e-6 && (uv[1] - 0.987654321987).abs() < 1e-6);
    let [x, y, z] = mesh.corner_normal(0).unwrap().unwrap().map(f64::from);
    let angle = (3. * y - 2. * z)
        .hypot(z - 3. * x)
        .hypot(2. * x - y)
        .atan2(x + 2. * y + 3. * z);
    assert!(angle.to_degrees() < 0.1);
    assert_eq!(export(&mesh), input);
}

// Independent fixed-point oracle for the review fixtures. Never parse the
// golden token or the tolerance through either binary floating-point type.
fn millionths(token: &str) -> i128 {
    let (whole, fraction) = token.split_once('.').unwrap_or((token, ""));
    assert!(fraction.len() <= 6);
    whole.parse::<i128>().unwrap() * 1_000_000 + format!("{fraction:0<6}").parse::<i128>().unwrap()
}

#[test]
fn decimal_uv_budget_includes_digits_lost_before_binary64() {
    let original = "34359738368.000003";
    let rounded = "34359738368";
    let error = millionths(original) - millionths(rounded);
    assert_eq!(error, 3);
    assert!(error > 1); // 1 micro-UV
    for token in [original, "-34359738368.000003", "34359738368000003e-6"] {
        reject(
            &format!("{TRI}vt {token} 0\nf 1/1 2/1 3/1\n"),
            4,
            Problem::Precision("vt"),
        );
    }
    let exact = format!("{TRI}vt {rounded} 0\nf 1/1 2/1 3/1\n");
    assert_eq!(export(&read(&exact)), exact);
    let mut mesh = read(&exact);
    mesh.set_corner_uv(0, 0, [f32::MAX, 0.]).unwrap();
    assert!(matches!(
        write_mesh_obj_bytes(&mesh),
        Err(MeshObjError::Export {
            field: "vt",
            row: 0,
            ..
        })
    ));
}

#[test]
fn decimal_position_budget_uses_original_edge_in_world_units() {
    let left = "1099511627776";
    let right = "1099511627776.0001";
    let dx = millionths(right) - millionths(left);
    let height = millionths("1");
    assert_eq!(dx, 100);
    // Compare dx > 10^-6 D exactly, with both sides squared.
    assert!(dx.pow(2) * 1_000_000_i128.pow(2) > dx.pow(2) + height.pow(2));
    let input = format!("v {left} 0 0\nv {right} 0 0\nv {left} 1 0\nf 1 2 3\n");
    reject(&input, 2, Problem::Precision("v"));
    reject(
        &input.replace(right, "1.0995116277760001e12"),
        2,
        Problem::Precision("v"),
    );
    // The edge may be inside epsilon when a far-away vertex expands the
    // box. A collapsed face still must not be accepted.
    reject(
        &format!("{input}v 0 0 0\n"),
        2,
        Problem::Precision("triangle"),
    );
    let exact = input.replace(right, "1099511627776.125");
    assert_eq!(export(&read(&exact)), exact);
    reject("v 1e-1000 0 0", 1, Problem::Precision("x"));
}

#[test]
fn decimal_uncertainty_is_transformed_and_exact_source_degeneracy_survives() {
    let tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(
            Mat3::from_rows([[1., -1., 0.], [0., 0.01, 0.], [0., 0., 1.]]),
            [0.; 3],
        ),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    let input = "v 1099511627776 1099511627776 0\nv 1099511627776.0001 1099511627776.0001 1\nv 1099511627777 1099511627776 0\nf 1 2 3\n";
    assert!(matches!(
        read_mesh_obj_bytes(input.as_bytes(), &tx),
        Err(MeshObjError::Input {
            line: 2,
            problem: Problem::Precision("v")
        })
    ));
    let flat = "v 0 0 0\nv 1 1 1\nv 2 2 2\nf 1 1 2\nf 1 2 3\n";
    assert_eq!(export(&read(flat)), flat);
}

#[test]
fn long_exponents_cancel_only_after_counting_every_decimal_place() {
    // Integer counts give the exact exponents, independently of f64 parsing.
    let pair = |places: usize, exponent: usize| {
        [
            format!("1{}e-{exponent}", "0".repeat(places)),
            format!("0.{}1e{exponent}", "0".repeat(places - 1)),
        ]
    };
    for exponent in [655360, 655361, 655369] {
        assert!(exponent - 65536 >= 589824);
        let [tiny, huge] = pair(65536, exponent);
        for (tag, field, index) in [("v", "x", 3), ("vt", "u", 0), ("vn", "nx", 0)] {
            let fixture = |token: &str| {
                let tail = if tag == "vt" { "0" } else { "1 0" };
                format!("{TRI}{tag} {token} {tail}\nf 1 2 3\n")
            };
            reject(&fixture(&tiny), 4, Problem::Precision(field));
            reject(
                &fixture(&huge),
                4,
                Problem::Contract(ContractError::NonFiniteValue {
                    field,
                    index: Some(index),
                }),
            );
        }
    }
    let fixture = |x: &str| {
        format!("v 0 0 0\nv 1 0 0\nv {x} 1 0\nvt {x} 0\nvn {x} 1 0\nf 1/1/1 2/1/1 3/1/1\n")
    };
    reject(
        &fixture(&pair(65536, 655360)[0]),
        3,
        Problem::Precision("x"),
    );
    for places in [65536, 700000] {
        for one in pair(places, places) {
            assert_eq!(export(&read(&fixture(&one))), fixture("1"));
        }
    }
    reject(
        "v 1.23456789012345678901234567890123456789 0 0",
        1,
        Problem::Precision("x"),
    );
}

#[test]
fn shortest_decimal_must_not_erase_the_exact_area() {
    let cross = |y: &str| {
        // x1,y1,x2 are tenths; y2 is in 10^-17 units.
        let units = format!("{:0<17}", y.strip_prefix("0.").unwrap())
            .parse::<i128>()
            .unwrap();
        units - 3 * 3 * 10_i128.pow(16)
    };
    let y = "0.90000000000000001";
    assert_eq!(cross(y), 1); // 10^-18
    assert_eq!(cross("0.9"), 0);
    reject(
        &format!("v 0 0 0\nv 0.1 0.3 0\nv 0.3 {y} 0\nf 1 2 3\n"),
        3,
        Problem::Precision("triangle"),
    );
}

#[test]
fn distant_first_vertex_preserves_the_unit_edge_in_columns_and_text() {
    let large = "10000000000000000";
    let input = format!("v {large} {large} 0\nv 0 0 0\nv 1 0 0\nf 1 2 3\n");
    let mesh = read(&input.replace(large, "1e16"));
    let a = mesh.position(0).unwrap();
    let b = mesh.position(1).unwrap();
    let c = mesh.position(2).unwrap();
    assert_eq!(b, [0.; 3]);
    assert_eq!(c, [1., 0., 0.]);
    // Use the short edge as the base and integer arithmetic as an oracle.
    let exact_area = large.parse::<i128>().unwrap();
    let stored_area = (c[0] as i128 - b[0] as i128) * (a[1] as i128 - b[1] as i128);
    assert!((stored_area - exact_area).abs() * 1_000_000 < exact_area);
    assert_eq!(export(&mesh), input);
    assert_eq!(read(&export(&mesh)).position(2), Ok(c));
}

#[derive(Default)]
struct CountingWriter {
    writes: usize,
    flushes: usize,
    bytes: Vec<u8>,
}

impl Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        self.bytes.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

fn reject_before_write(mesh: &Mesh) -> MeshObjError {
    let mut target = CountingWriter::default();
    let result = write_mesh_obj_writer(mesh, &mut target);
    assert_eq!(
        (target.writes, target.flushes, target.bytes.len()),
        (0, 0, 0)
    );
    result.unwrap_err()
}

#[test]
fn expanding_edits_cannot_increase_the_import_precision_budget() {
    for (origin, edited) in [
        (1_u64 << 35, 8_f32 + 2_f32.powi(-18)),
        (1_u64 << 40, 1024_f32.next_up()),
    ] {
        let mut mesh = read(&format!(
            "v {origin} 0 0\nv {} 0 0\nv {origin} 1 0\nf 1 2 3\n",
            origin + 1
        ));
        let rounded = edited.trunc();
        let lost = f64::from(edited - rounded);
        assert!(lost > 1e-6 * 2_f64.sqrt());
        assert!(lost < 1e-6 * f64::from(rounded).hypot(1.));
        mesh.set_position(1, [edited, 0., 0.]).unwrap();
        assert!(matches!(
            reject_before_write(&mesh),
            MeshObjError::Export {
                field: "v",
                row: 1,
                detail: "position exceeds import precision"
            }
        ));

        // Growth itself is allowed when the edit can be preserved.
        mesh.set_position(1, [rounded, 0., 0.]).unwrap();
        let mut target = CountingWriter::default();
        write_mesh_obj_writer(&mesh, &mut target).unwrap();
        assert_eq!((target.writes, target.flushes), (1, 1));
        let live = read_mesh_obj_bytes(&target.bytes, &SourceTransform::identity()).unwrap();
        assert_eq!(live.position(1), mesh.position(1));
    }
}

#[test]
fn repeated_vertex_faces_round_trip_in_every_corner_order() {
    for tiny in ["1e-12", "1e-20"] {
        for face in ["1 2 2", "2 1 2", "2 2 1", "1 1 2", "1 2 1", "2 1 1"] {
            let input = format!("v 1 0 0\nv {tiny} 0 0\nv 0 1 0\nf 1 2 3\nf {face}\n");
            let mesh = read(&input);
            let text = export(&mesh);
            assert!(text.ends_with(&format!("f 1 2 3\nf {face}\n")));
            let live = read(&text);
            assert_eq!(live.faces().iter().unwrap().count(), 2);
            for id in 0..2 {
                assert_eq!(live.triangle(id), mesh.triangle(id));
            }
            assert_eq!(export(&live), text);
        }
    }
}

#[test]
fn zero_products_certify_flat_edges_but_do_not_excuse_a_lost_height() {
    // Distinct indices exercise the interval product even for a flat face.
    let flat = "v 1 0 0\nv 1e-12 0 0\nv 0 0 0\nf 1 2 3\n";
    let text = export(&read(flat));
    assert_eq!(read(&text).triangle(0), Ok([0, 1, 2]));
    // A nonzero height rounds to zero in f32, even after anchoring.
    reject(
        "v 1 0 0\nv 1e-12 1e-50 0\nv 0 0 0\nf 1 2 3\n",
        2,
        Problem::Precision("triangle"),
    );
}

#[test]
fn compaction_checks_the_live_box_before_publishing_any_bytes() {
    let input = "v 10000000000.1 0 0\nv 10000000001.1 0 0\nv 10000000000.1 1 0\nv 10000000010.1 1 0\nf 1 2 3\nf 2 4 3\n";
    let mut mesh = read(input);
    assert_eq!(export(&mesh), input);
    mesh.delete_vertex(3).unwrap(); // D shrinks from sqrt(101) to sqrt(2).
    assert!(matches!(
        reject_before_write(&mesh),
        MeshObjError::Input {
            line: 2,
            problem: Problem::Precision("v")
        }
    ));

    let mut exact = read(&input.replace(".1 ", ".125 "));
    exact.delete_vertex(3).unwrap();
    let text = export(&exact);
    assert_eq!(read(&text).vertices().iter().unwrap().count(), 3);
    assert_eq!(export(&read(&text)), text);

    // A successfully re-parsed integer spelling can hide loss incurred
    // on the original input. Keep that budget for surviving vertices.
    let mut rounded = read(
        "v 1099511627776 0 0\nv 1099511627777.0001 0 0\nv 1099511627776 1 0\nv 1099511628776 1 0\nf 1 2 3\n",
    );
    assert!(export(&rounded).contains("v 1099511627777 0 0\n"));
    rounded.delete_vertex(3).unwrap();
    assert!(matches!(
        write_mesh_obj_bytes(&rounded),
        Err(MeshObjError::Export {
            field: "v",
            row: 1,
            ..
        })
    ));
}

#[test]
fn edited_uv_sharing_compares_both_zero_signs_and_preserves_source_ids() {
    for (a, b, source, same) in [
        ([0.5, 0.], [0.5, -0.], 1, true),
        ([-0., 0.5], [0., 0.5], 1, true),
        ([0.5, -0.], [0.5, -0.], 1, true),
        ([0.5, 0.], [0.5, 0.25], 1, false),
        ([0.5, 0.], [0.5, -0.], 2, false),
    ] {
        let mut mesh = read(&format!(
            "{TRI}vt 1 1\nvt 1 1\nf 1/1 2/1 3/1\nf 1/{source} 3/1 2/1\n"
        ));
        mesh.set_corner_uv(0, 0, a).unwrap();
        mesh.set_corner_uv(0, 3, b).unwrap();
        let reread = read(&export(&mesh));
        assert_eq!(reread.corner_uv(0, 0), Ok(a));
        assert_eq!(reread.corner_uv(0, 3), Ok(b));
        assert_eq!(
            reread.obj_corner_indices(0) == reread.obj_corner_indices(3),
            same
        );
        assert_eq!(reread.obj_corner_indices(1), Ok((Some(0), None)));
    }
}

#[test]
fn physical_line_limit_includes_lf_crlf_or_no_terminator_for_both_names() {
    const LIMIT: usize = 1024 * 1024;
    for tag in ["g", "o"] {
        for eol in ["\n", "\r\n", ""] {
            let name = "x".repeat(LIMIT - 2 - eol.len());
            let before = format!("{TRI}f 1 2 3\n");
            let valid = format!("{before}{tag} {name}{eol}");
            let text = export(&read(&valid));
            let last = text.strip_prefix(&before).unwrap();
            assert!(last.len() <= LIMIT);
            assert!(last.trim_end_matches('\n') == format!("{tag} {name}"));
            assert!(export(&read(&text)) == text);
            reject(
                &format!("{before}{tag} {name}x{eol}"),
                5,
                Problem::InvalidRecord("line exceeds 1 MiB"),
            );
        }
    }
}
