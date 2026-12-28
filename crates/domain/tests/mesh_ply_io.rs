use energon_core::{
    Column, PAGE_BYTES, PAGE_LEN, StorageError,
    transaction::{Fault, Metadata, Options, Step},
};
use energon_domain::{
    Axis, AxisConvention, ContractError, Field, LayoutError, LengthUnit, Mat3, Mat4, Mesh,
    MeshColumns, MeshPlyError, Object, Scene, SceneStore, SignedAxis, SourceTransform,
    read_mesh_ply_bytes, read_mesh_ply_reader, write_mesh_ply_bytes, write_mesh_ply_writer,
};
use std::io::{self, Cursor, Write};

const TRI: &[u8] = include_bytes!("../../../benchmarks/m0/negative/unknown_units.ply");
const XYZ: &str = "property float x\nproperty float y\nproperty float z\n";
const N: &str = "property float nx\nproperty float ny\nproperty float nz\n";
const RGB: &str = "property uchar red\nproperty uchar green\nproperty uchar blue\n";

fn header(n: usize, f: usize, extra: &str) -> String {
    format!(
        "ply\nformat binary_little_endian 1.0\nelement vertex {n}\n{XYZ}{extra}element face {f}\nproperty list uchar int vertex_indices\nend_header\n"
    )
}

fn triangle(points: [[f32; 3]; 3], normal: [f32; 3]) -> Vec<u8> {
    let mut bytes = header(3, 1, &format!("{N}{RGB}")).into_bytes();
    for (i, p) in points.into_iter().enumerate() {
        for component in p.into_iter().chain(normal) {
            bytes.extend(component.to_le_bytes());
        }
        bytes.extend([i as u8, 127, 255]);
    }
    bytes.extend([3]);
    for index in [0_i32, 1, 2] {
        bytes.extend(index.to_le_bytes());
    }
    bytes
}

fn read(bytes: &[u8]) -> Result<Mesh, MeshPlyError> {
    read_mesh_ply_bytes(bytes, &SourceTransform::identity())
}

// Independent fixed-schema decoder. No production PLY parser, offsets or transforms.
fn decode(bytes: &[u8]) -> ([[f32; 6]; 3], [[u8; 3]; 3], [i32; 3]) {
    let expected = header(3, 1, &format!("{N}{RGB}"));
    let data = bytes.strip_prefix(expected.as_bytes()).unwrap();
    assert_eq!(data.len(), 3 * 27 + 13);
    let values = std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            let offset = 27 * i + 4 * j;
            f32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
        })
    });
    let colors = std::array::from_fn(|i| data[27 * i + 24..27 * i + 27].try_into().unwrap());
    assert_eq!(data[81], 3);
    let indices = std::array::from_fn(|i| {
        i32::from_le_bytes(data[82 + 4 * i..86 + 4 * i].try_into().unwrap())
    });
    (values, colors, indices)
}

#[test]
fn reordered_crlf_and_small_integer_faces_preserve_layout() {
    let mut bytes = b"ply\r\nformat binary_little_endian 1.0\r\ncomment end_header\r\nelement vertex 3\r\nproperty uint8 blue\r\nproperty float32 z\r\nproperty float ny\r\nproperty uchar green\r\nproperty float y\r\nproperty float x\r\nproperty float nz\r\nproperty float nx\r\nproperty uchar red\r\nelement face 1\r\nproperty list ushort short vertex_indices\r\nend_header\r\n".to_vec();
    for i in 0..3 {
        bytes.push(255);
        bytes.extend(4_f32.to_le_bytes());
        bytes.extend(3_f32.to_le_bytes());
        bytes.push(127);
        for x in [5_f32, i as f32, 4., 0.] {
            bytes.extend(x.to_le_bytes());
        }
        bytes.push(i);
    }
    for v in [3_i16, 2, 0, 1] {
        bytes.extend(v.to_le_bytes());
    }
    let mesh = read(&bytes).unwrap();
    assert_eq!(mesh.vertex_rgb(1), Ok(Some([1, 127, 255])));
    let output = write_mesh_ply_bytes(&mesh).unwrap();
    let header = "ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty uchar blue\nproperty float z\nproperty float ny\nproperty uchar green\nproperty float y\nproperty float x\nproperty float nz\nproperty float nx\nproperty uchar red\nelement face 1\nproperty list ushort short vertex_indices\nend_header\n";
    let data = output.strip_prefix(header.as_bytes()).unwrap();
    assert_eq!(&data[81..], &[3, 0, 2, 0, 0, 0, 1, 0]);
    for (i, row) in data[..81].as_chunks::<27>().0.iter().enumerate() {
        let f = |off: usize| f32::from_le_bytes(row[off..off + 4].try_into().unwrap());
        assert_eq!([f(14), f(10), f(1)], [i as f32, 5., 4.]);
        assert_eq!([row[26], row[9], row[0]], [i as u8, 127, 255]);
        let [x, y, z] = [f(22), f(5), f(18)].map(f64::from);
        let dot = (3. * y + 4. * z) / (5. * (x * x + y * y + z * z).sqrt());
        assert!(dot.clamp(-1., 1.).acos().to_degrees() <= 0.1);
    }
}

#[test]
fn mirrored_nonuniform_frame_preserves_winding_normals_and_source_precision() {
    let tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(Mat3::from_diagonal([0.01, 0.02, -0.04]), [1e15, 2., -3.]),
        LengthUnit::Centimeter,
        SignedAxis::PosY,
    )
    .unwrap()
    .with_origin_shift([1e15, 2., -3.])
    .unwrap();
    let points = [[0.125, 0., 0.], [1.125, 0., 0.], [0.125, 1., 1.]];
    let source = triangle(points, [1., 2., 4.]);
    let mut mesh = read_mesh_ply_bytes(&source, &tx).unwrap();
    assert_eq!(mesh.source_transform(), &tx);
    assert_eq!(mesh.position(0), Ok([0.00125, 0., 0.]));
    assert_eq!(mesh.position(2), Ok([0.00125, 0.02, -0.04]));
    assert_eq!(mesh.triangle(0), Ok([0, 2, 1]));
    let n = mesh.vertex_normal(1).unwrap().unwrap();
    for (a, b) in n.into_iter().zip([1., 1., -1.]) {
        assert!((a - b / 3_f32.sqrt()).abs() < 1e-6);
    }
    let bytes = write_mesh_ply_bytes(&mesh).unwrap();
    assert_eq!(bytes, source);
    let (rows, _, face) = decode(&bytes);
    assert_eq!(face, [0, 1, 2]);
    let diagonal = (0.01_f64.powi(2) + 0.02_f64.powi(2) + 0.04_f64.powi(2)).sqrt();
    for (actual, expected) in rows.into_iter().zip(points) {
        let error = [0.01, 0.02, -0.04]
            .into_iter()
            .enumerate()
            .map(|(i, s)| (f64::from(actual[i] - expected[i]) * s).powi(2))
            .sum::<f64>()
            .sqrt();
        assert!(error <= 1e-6 * diagonal);
    }
    mesh.set_position(0, [0.00125, 0.04, 0.08]).unwrap();
    let (rows, _, _) = decode(&write_mesh_ply_bytes(&mesh).unwrap());
    assert_eq!(&rows[0][..3], &[0.125, 2., -2.]);
}

#[test]
fn large_source_auto_anchor_and_transaction_history_keep_attributes_and_charge_pages() {
    let tx = SourceTransform::from_convention(
        AxisConvention::Z_UP_RH,
        LengthUnit::Millimeter,
        [3., 4., 5.],
    )
    .unwrap();
    let source = triangle(
        [[1e9, 0., 0.], [1e9 + 64., 0., 0.], [1e9, 1., 0.]],
        [0., 0., 1.],
    );
    let mesh = read_mesh_ply_bytes(&source, &tx).unwrap();
    assert_eq!(mesh.source_transform().origin_shift(), [1_000_003., 4., 5.]);
    // The binary64 approximation to 0.001 leaves a tiny residual at 1e9 mm.
    assert!(mesh.position(0).unwrap()[0].abs() <= 0.064e-6);
    assert_eq!(mesh.position(1), Ok([0.064, 0., 0.]));
    assert_eq!(mesh.vertex_normal(1), Ok(Some([0., 1., 0.])));
    let mut scene = Scene::default();
    let handle = scene.insert(Object::Mesh(mesh)).unwrap();
    let meta = |name: &str| Metadata {
        name: name.to_string(),
        rev: 1,
    };
    // 3 coordinates, 3 normals, 1 RGB, 1 topology, 2 masks, 6 original columns.
    assert!(matches!(
        SceneStore::new(scene.clone(), 1, 16 * PAGE_BYTES - 1, meta),
        Err(Fault::ResourceLimit)
    ));
    let store = SceneStore::new(scene, 1, 17 * PAGE_BYTES, meta).unwrap();
    assert_eq!(store.usage(), (16 * PAGE_BYTES, 0));
    let export = || {
        let root = store.snapshot();
        let Object::Mesh(m) = root.state().objects().get(handle).unwrap() else {
            unreachable!()
        };
        write_mesh_ply_bytes(m).unwrap()
    };
    let mut batch = store
        .begin(
            Options {
                if_rev: Some(1),
                reserve_bytes: 0,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(handle, 1), Step::Action],
        )
        .unwrap();
    batch.step(|_| Ok(())).unwrap();
    batch
        .step(|editor| editor.write(Field::Position(Axis::Y), 0, 0.125))
        .unwrap();
    assert_eq!(export(), source);
    batch.commit().unwrap();
    let edited = export();
    assert_eq!(decode(&edited).0[0], [1e9, 0., 125., 0., 0., 1.]);
    assert_eq!(&edited[edited.len() - 70..], &source[source.len() - 70..]);
    assert_eq!(store.usage(), (17 * PAGE_BYTES, 0));
    store.undo(store.snapshot().tx_id()).unwrap();
    assert_eq!(export(), source);
    store.redo(store.snapshot().tx_id()).unwrap();
    assert_eq!(export(), edited);
}

#[test]
fn live_rows_compact_across_pages_without_mutating_the_snapshot() {
    let n = PAGE_LEN + 2;
    let end = n as u32 - 1;
    let mut mesh = Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&(0..n).map(|i| i as f32).collect::<Vec<_>>()),
            Column::filled(n, 0.),
            Column::filled(n, 0.),
        ],
        vertex_rgb: Some(Column::from_slice(&(0..=end).collect::<Vec<_>>())),
        corner_vertices: Column::from_slice(&[0, 1, end, 1, 2, end, 2, end - 1, end]),
        ..Default::default()
    })
    .unwrap();
    let old = mesh.clone();
    mesh.delete_vertex(0).unwrap();
    mesh.delete_face(1).unwrap();
    assert_eq!(mesh.vertex_rgb(0), Err(StorageError::InactiveRow));
    let bytes = write_mesh_ply_bytes(&mesh).unwrap();
    let payload = bytes
        .strip_prefix(header(n - 1, 1, RGB).as_bytes())
        .unwrap();
    assert_eq!(payload.len(), (n - 1) * 15 + 13);
    assert_eq!(&payload[12..15], &[1, 0, 0]);
    let last = &payload[payload.len() - 28..];
    assert_eq!(
        f32::from_le_bytes(last[..4].try_into().unwrap()),
        end as f32
    );
    assert_eq!(&last[12..16], &[1, 16, 0, 3]);
    for (i, vertex) in [1, end - 2, end - 1].into_iter().enumerate() {
        assert_eq!(&last[16 + 4 * i..20 + 4 * i], &vertex.to_le_bytes());
    }
    assert_eq!(old.triangle(0), Ok([0, 1, end]));
    assert_eq!(old.vertices().iter().unwrap().count(), n);
}

#[test]
fn optional_attribute_groups_and_empty_mesh_have_exact_lengths() {
    for extra in ["", N, RGB] {
        let mut bytes = header(1, 0, extra).into_bytes();
        bytes.extend([0; 12]);
        if extra == N {
            bytes.extend([0; 8]);
            bytes.extend(1_f32.to_le_bytes());
        } else if extra == RGB {
            bytes.extend([255, 0, 32]);
        }
        let mut input = Cursor::new([&b"prefix"[..], &bytes].concat());
        input.set_position(6);
        let mut mesh = read_mesh_ply_reader(input, &SourceTransform::identity()).unwrap();
        assert_eq!(write_mesh_ply_bytes(&mesh).unwrap(), bytes);
        mesh.delete_vertex(0).unwrap();
        assert_eq!(
            write_mesh_ply_bytes(&mesh).unwrap(),
            header(0, 0, extra).as_bytes()
        );
    }
}

#[test]
fn every_prefix_extra_bytes_signed_indices_and_wrong_arity_are_rejected() {
    assert_eq!(write_mesh_ply_bytes(&read(TRI).unwrap()).unwrap(), TRI);
    for n in 0..TRI.len() {
        assert!(read(&TRI[..n]).is_err(), "accepted length {n}");
    }
    for data in [
        include_bytes!("../../../benchmarks/m0/negative/truncated_mesh.ply").as_slice(),
        &[TRI, &[0]].concat(),
    ] {
        assert!(matches!(
            read(data),
            Err(MeshPlyError::Contract(
                ContractError::TruncatedPayload { .. }
            ))
        ));
    }
    let mut negative = TRI.to_vec();
    negative[TRI.len() - 4..].copy_from_slice(&(-1_i32).to_le_bytes());
    for data in [
        include_bytes!("../../../benchmarks/m0/negative/bad_index.ply").as_slice(),
        &negative,
    ] {
        assert!(matches!(
            read(data),
            Err(MeshPlyError::Contract(
                ContractError::IndexOutOfBounds { .. }
            ))
        ));
    }
    let mut wrong = TRI.to_vec();
    wrong[TRI.len() - 13] = 4;
    assert!(matches!(
        read(&wrong),
        Err(MeshPlyError::Contract(
            ContractError::UnsupportedFaceArity { arity: 4, .. }
        ))
    ));
}

#[test]
fn unsupported_or_inconsistent_layouts_are_rejected_before_reading_rows() {
    let h = header(0, 0, "");
    for bad in [
        header(usize::MAX, 0, ""),
        header(0, u32::MAX as usize, ""),
        header(0, 0, "property float nx\n"),
        header(0, 0, "property uchar red\nproperty uchar green\n"),
        header(
            0,
            0,
            "property float red\nproperty uchar green\nproperty uchar blue\n",
        ),
        header(0, 0, "property uchar alpha\n"),
        header(0, 0, "property float opacity\n"),
        header(0, 0, "property float x\n"),
        header(0, 0, "property list uchar float normal\n"),
        h.replace("uchar int", "int int"),
        h.replace("uchar int", "uchar float"),
        h.replace("end_header", "property float confidence\nend_header"),
        h.replace("end_header", "element edge 0\nend_header"),
        h.replace("little", "big"),
        format!(
            "ply\nformat binary_little_endian 1.0\nelement face 0\nproperty list uchar int vertex_indices\nelement vertex 0\n{XYZ}end_header\n"
        ),
        h.replace(
            "element vertex",
            &format!("comment {}\nelement vertex", "a".repeat(1024 * 1024)),
        ),
    ] {
        assert!(read(bad.as_bytes()).is_err(), "accepted invalid header");
    }
    assert!(
        read(include_bytes!(
            "../../../benchmarks/m0/negative/ambiguous.ply"
        ))
        .is_err()
    );
    assert!(
        read(include_bytes!(
            "../../../benchmarks/m0/negative/missing_transform.ply"
        ))
        .is_err()
    );
}

#[test]
fn invalid_values_and_unrepresentable_edits_do_not_succeed() {
    let start = TRI.len() - 94;
    for (offset, v) in [(0, f32::NAN), (20, f32::INFINITY), (31, f32::NEG_INFINITY)] {
        let mut bytes = TRI.to_vec();
        bytes[start + offset..start + offset + 4].copy_from_slice(&v.to_le_bytes());
        assert!(matches!(
            read(&bytes),
            Err(MeshPlyError::Contract(ContractError::NonFiniteValue { .. }))
        ));
    }
    let mut zero = TRI.to_vec();
    zero[start + 20..start + 24].fill(0);
    assert!(matches!(
        read(&zero),
        Err(MeshPlyError::Contract(
            ContractError::ZeroDirectionVector { .. }
        ))
    ));
    let mut mesh = read(TRI).unwrap();
    mesh.set_position(0, [0., f32::INFINITY, 0.]).unwrap();
    assert!(write_mesh_ply_bytes(&mesh).is_err());
    let tx =
        SourceTransform::from_convention(AxisConvention::Y_UP_LH, LengthUnit::Millimeter, [0.; 3])
            .unwrap();
    let mut mesh = read_mesh_ply_bytes(TRI, &tx).unwrap();
    mesh.set_position(0, [f32::MAX; 3]).unwrap();
    assert!(write_mesh_ply_bytes(&mesh).is_err());
    let far = SourceTransform::identity()
        .with_origin_shift([1e15; 3])
        .unwrap();
    assert!(
        read_mesh_ply_bytes(TRI, &far).is_err(),
        "all three vertices would collapse"
    );
}

#[test]
fn large_shear_cancellation_keeps_small_edges_and_nonzero_anchor() {
    for (base, edge) in [(2_f32.powi(54), 1.), (1_000_000., 1e-5)] {
        let tx = SourceTransform::from_matrix(
            Mat4::from_linear_translation(
                Mat3::from_rows([[1., 1., 0.], [0., 1., 0.], [0., 0., 1.]]),
                [-f64::from(base), 0., 0.],
            ),
            LengthUnit::Meter,
            SignedAxis::PosY,
        )
        .unwrap();
        for y in [0., edge] {
            let data = triangle(
                [[base, y, 0.], [base, y + edge, 0.], [base, y, edge]],
                [1., 0., 0.],
            );
            let mesh = read_mesh_ply_bytes(&data, &tx).unwrap();
            assert_eq!(
                mesh.source_transform().origin_shift(),
                [f64::from(y), f64::from(y), 0.]
            );
            assert_eq!(mesh.position(0), Ok([0.; 3]));
            assert_eq!(mesh.position(1), Ok([edge, edge, 0.]));
            assert_eq!(mesh.position(2), Ok([0., 0., edge]));
            assert_eq!(write_mesh_ply_bytes(&mesh).unwrap(), data);
        }
    }
}

fn cancelling_frame() -> SourceTransform {
    let k = 2_f64.powi(-38);
    SourceTransform::from_matrix(
        Mat4::from_linear_translation(
            Mat3::from_rows([[1., -1. + k, 0.], [0., k, 0.], [0., 0., 1.]]),
            [0.; 3],
        ),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap()
}

#[test]
fn cancelling_linear_terms_preserve_edges_in_any_vertex_order() {
    let far = [1e9, 1e9, 0.];
    let z = [0., 0., 1. / 256.];
    let expected = 1e9 * 2_f64.powi(-38);
    for (points, index) in [([[0.; 3], far, z], 1), ([far, z, [0.; 3]], 0)] {
        let data = triangle(points, [1., -1., 0.]);
        let mesh = read_mesh_ply_bytes(&data, &cancelling_frame()).unwrap();
        let offset = mesh.source_transform().origin_shift();
        let p = mesh.position(index).unwrap();
        // (x - y) + k*y == k*y when the two source coordinates coincide.
        for i in 0..2 {
            assert!((f64::from(p[i]) + offset[i] - expected).abs() < 1e-9);
        }
        assert_eq!(write_mesh_ply_bytes(&mesh).unwrap(), data);
    }
}

#[test]
fn cancelling_linear_terms_cannot_mask_a_lossy_edit() {
    let edge = 1. / 256.;
    let data = triangle([[0.; 3], [edge, 0., 0.], [0., 0., edge]], [0., -1., 0.]);
    let mut mesh = read_mesh_ply_bytes(&data, &cancelling_frame()).unwrap();
    let ky = 1e9 * 2_f32.powi(-38);
    // Both X and Y encode as 1e9. The true world X is ky, not the next
    // target suggested by independently rounding the two large products.
    mesh.set_position(0, [ky + 27. / 536870912., ky, 0.])
        .unwrap();
    assert!(matches!(
        write_mesh_ply_bytes(&mesh),
        Err(MeshPlyError::Unsupported(_))
    ));
    mesh.set_position(0, [ky, ky, 0.]).unwrap();
    let (positions, _, _) = decode(&write_mesh_ply_bytes(&mesh).unwrap());
    assert_eq!(&positions[0][..3], &[1e9, 1e9, 0.]);
}

#[test]
fn submillimeter_rounding_must_fit_the_world_tolerance() {
    let tx = SourceTransform::from_convention(
        AxisConvention::CANONICAL_Y_UP_RH,
        LengthUnit::Millimeter,
        [0.; 3],
    )
    .unwrap();
    let bytes = triangle(
        [[1e6, 0., 0.], [1_001_000., 0., 0.], [1e6, 1000., 0.]],
        [0., 0., 1.],
    );
    let mut mesh = read_mesh_ply_bytes(&bytes, &tx).unwrap();
    for delta in [[0.0001, 0., 0.], [0.00002, 0.125, 0.]] {
        mesh.set_position(0, delta).unwrap();
        assert!(matches!(
            write_mesh_ply_bytes(&mesh),
            Err(MeshPlyError::Unsupported(_))
        ));
    }
}

#[test]
fn shifted_meter_frame_rejects_partial_loss_and_overshoot() {
    let tx = SourceTransform::identity()
        .with_origin_shift([1e6, 0., 0.])
        .unwrap();
    let bytes = triangle(
        [[1e6, 0., 0.], [1_000_001., 0., 0.], [1e6, 1., 0.]],
        [0., 0., 1.],
    );
    let mut mesh = read_mesh_ply_bytes(&bytes, &tx).unwrap();
    for delta in [[0.01, 0., 0.], [0.01, 0.125, 0.], [0.04, 0., 0.]] {
        mesh.set_position(0, delta).unwrap();
        assert!(matches!(
            write_mesh_ply_bytes(&mesh),
            Err(MeshPlyError::Unsupported(_))
        ));
    }
}

#[test]
fn writing_one_representable_component_cannot_hide_loss_on_another() {
    let tx = SourceTransform::from_convention(
        AxisConvention::CANONICAL_Y_UP_RH,
        LengthUnit::Millimeter,
        [0.; 3],
    )
    .unwrap();
    let bytes = triangle(
        [[1e9, 0., 0.], [1e9 + 64., 0., 0.], [1e9, 100., 0.]],
        [0., 0., 1.],
    );
    let mut mesh = read_mesh_ply_bytes(&bytes, &tx).unwrap();
    // At 1e9 mm source float32 spacing is 64 mm. Y can still represent 50 mm.
    for x in [0.031, 0.047] {
        mesh.set_position(0, [x, 0.05, 0.]).unwrap();
        assert!(matches!(
            write_mesh_ply_bytes(&mesh),
            Err(MeshPlyError::Unsupported(_))
        ));
    }
    mesh.set_position(0, [0.064, 0.05, 0.]).unwrap();
    let (points, _, _) = decode(&write_mesh_ply_bytes(&mesh).unwrap());
    assert_eq!(&points[0][..3], &[1e9 + 64., 50., 0.]);
}

#[test]
fn mesh_checks_attribute_lengths_packing_and_protected_export() {
    let columns = read(TRI).unwrap().columns().clone();
    let mut bad = columns.clone();
    bad.vertex_rgb = Some(Column::filled(2, 0));
    assert!(matches!(Mesh::new(bad), Err(LayoutError::LengthMismatch)));
    let mut bad = columns.clone();
    bad.vertex_normals.as_mut().unwrap()[1] = Column::filled(4, 0.);
    assert!(matches!(Mesh::new(bad), Err(LayoutError::LengthMismatch)));
    let mut bad = columns.clone();
    bad.vertex_rgb = Some(Column::filled(3, 1 << 24));
    assert!(matches!(
        Mesh::new(bad),
        Err(LayoutError::InvalidVertexColor)
    ));
    let protected = Mesh::new(MeshColumns {
        face_groups: Some(Column::filled(1, 1)),
        ..columns
    })
    .unwrap();
    let mut buffer = Vec::new();
    assert!(write_mesh_ply_writer(&protected, &mut buffer).is_err());
    assert!(buffer.is_empty());
}

#[test]
fn output_flush_failure_is_propagated() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("disk failure"))
        }
    }
    assert!(matches!(
        write_mesh_ply_writer(&read(TRI).unwrap(), Broken),
        Err(MeshPlyError::Io(_))
    ));
}

#[test]
fn small_middle_term_survives_cancellation_of_outer_terms() {
    let s = 2_f32.powi(36);
    let u = 2_f32.powi(-17);
    let tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(
            Mat3::from_rows([[1., 1., -1.], [0., 1., 0.], [0., 0., 2_f64.powi(-36)]]),
            [0.; 3],
        ),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    let file = |p| triangle([[0.; 3], p, [0., 1., 0.]], [0., 0., 1.]);
    let bytes = file([s, u, s]);
    let mesh = read_mesh_ply_bytes(&bytes, &tx).unwrap();
    assert_eq!(mesh.position(1), Ok([u, u, 1.]));
    assert_eq!(write_mesh_ply_bytes(&mesh).unwrap(), bytes);
    let mut mesh = read_mesh_ply_bytes(&file([1., 0., 0.]), &tx).unwrap();
    mesh.set_position(0, [0., u, 1.]).unwrap();
    assert!(write_mesh_ply_bytes(&mesh).is_err());
    assert!(write_mesh_ply_writer(&mesh, io::sink()).is_err());
    mesh.set_position(0, [u, u, 1.]).unwrap();
    let (points, _, _) = decode(&write_mesh_ply_bytes(&mesh).unwrap());
    assert_eq!(&points[0][..3], &[s, u, s]);
}
