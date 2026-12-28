use super::{Client, Value, compare_routes, fs, parse, reject};

const QUERY: &str = r#"{"topic":"mesh.health","id":"m1"}"#;
const TRI: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";

#[test]
fn mesh_health_is_discoverable_read_only_and_preserves_undefined_evidence() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let core = c.call("inspect", "{}").object().unwrap();
        assert!(
            core["capabilities"]
                .array()
                .unwrap()
                .contains(&parse(r#""mesh.health""#))
        );
        let help = c
            .call("inspect", r#"{"topic":"mesh.health"}"#)
            .object()
            .unwrap();
        assert_eq!(help["topic"].text().unwrap(), "mesh.health");
        for (args, code) in [
            (QUERY, "stale_rev"),
            (r#"{"topic":"mesh.health","id":"g1"}"#, "bad_args"),
            (r#"{"topic":"mesh.health","id":"m0"}"#, "bad_args"),
            (
                r#"{"topic":"mesh.health","id":"m1","q":{"fix":true}}"#,
                "bad_args",
            ),
        ] {
            reject(c.call("inspect", args), code, 1, "aborted");
        }

        let path = c.dir.join("in.obj");
        let load = [("load", r#""in.obj","mesh""#.into())];
        fs::write(&path, "v 0 0 0\nf 1 2 3\n").unwrap();
        reject(c.eval("invalid", &load, ""), "bad_args", 1, "aborted");
        reject(c.call("inspect", QUERY), "stale_rev", 1, "aborted");
        fs::write(&path, TRI).unwrap();
        c.eval("load", &load, "");
        let before = c.transcript.len();
        c.call("inspect", "{}");
        let r = c.call("inspect", QUERY).object().unwrap();
        assert_eq!(r["src"].text().unwrap(), "m1@1");
        assert_eq!(r["scene_rev"], parse("0"));
        assert_eq!(r["faces"], parse("1"));
        assert_eq!(r["boundary_edges"], parse("3"));
        assert_eq!(
            r["boundary_loops"],
            parse(r#"{"quality":"measured","value":1}"#)
        );
        assert_eq!(r["area_m2"], parse("0.5"));
        for name in ["volume_m3", "signed_volume_m3"] {
            assert_eq!(r[name], parse(r#"{"quality":"undefined","reason":"open"}"#));
        }
        assert_eq!(r["wall_min_m"], parse(r#"{"quality":"unchecked"}"#));
        assert_eq!(
            r["self_intersections"],
            parse(r#"{"quality":"measured","value":0}"#)
        );
        assert_eq!(r["self_intersection_pairs"], parse("[]"));
        let on = ("on", r#""m1",1"#.into());
        let guard = ("assert", r#""volume_loss","<=",0.2"#.into());
        reject(
            c.eval("pv6", &[on.clone(), guard.clone()], ""),
            "undefined_metric",
            2,
            "aborted",
        );
        let edit = ("move_x", "1".into());
        reject(
            c.eval("rollback", &[on.clone(), edit.clone(), guard], ""),
            "undefined_metric",
            3,
            "rolled_back",
        );
        let when = (
            "when",
            r#""volume_loss","<=",0.2,[{"op":"move_x","args":[1]}]"#.into(),
        );
        reject(
            c.eval("when", &[on.clone(), when], ""),
            "undefined_metric",
            2,
            "aborted",
        );
        c.call("inspect", "{}");
        assert_eq!(c.transcript[before], *c.transcript.last().unwrap());
        c.eval("edit", &[on, edit], "");
        let r = c.call("inspect", QUERY).object().unwrap();
        assert_eq!(r["src"].text().unwrap(), "m1@2");
        assert_eq!(r["scene_rev"], parse("1"));
        assert_eq!(fs::read_to_string(path).unwrap(), TRI);
        c.finish()
    });
}

#[test]
fn mesh_health_closed_obj_does_not_license_solid_assertions() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fs::write(
            c.dir.join("in.obj"),
            format!("{TRI}v 0 0 1\nf 2 1 4\nf 3 2 4\nf 1 3 4\n"),
        )
        .unwrap();
        c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
        let r = c.call("inspect", QUERY).object().unwrap();
        assert_eq!(r["faces"], parse("4"));
        assert_eq!(r["boundary_edges"], parse("0"));
        assert_eq!(
            r["signed_volume_m3"],
            parse(r#"{"quality":"measured","value":-0.16666666666666666}"#)
        );
        assert_eq!(r["volume_m3"], parse(r#"{"quality":"unchecked"}"#));
        for (key, metric) in [
            ("solid", "volume_loss"),
            ("wall", "wall_min"),
            ("intersection", "self_intersections"),
        ] {
            let ops = [
                ("on", r#""m1",1"#.into()),
                ("assert", format!(r#""{metric}","==",0"#)),
            ];
            reject(c.eval(key, &ops, ""), "unsupported", 2, "aborted");
        }
        c.finish()
    });
}

#[test]
fn mesh_health_ply_defects_have_exact_witnesses() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let mut bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 4\nproperty list uchar int vertex_indices\nend_header\n".to_vec();
        for v in [0_f32, 0., 0., 1., 0., 0., 0., 1., 0.] {
            bytes.extend(v.to_le_bytes());
        }
        for face in [[0_i32, 1, 2], [1, 1, 0], [2, 1, 0], [1, 2, 0]] {
            bytes.push(3);
            for v in face {
                bytes.extend(v.to_le_bytes());
            }
        }
        fs::write(c.dir.join("in.ply"), bytes).unwrap();
        let loaded = c.eval("load", &[("load", r#""in.ply","mesh""#.into())], "");
        assert_eq!(loaded.object().unwrap()["ok"], Value::Bool(true));
        let r = c.call("inspect", QUERY).object().unwrap();
        assert_eq!(r["faces"], parse("4"));
        assert_eq!(r["degenerate_faces"], parse("1"));
        assert_eq!(r["degenerate_face_ids"], parse("[1]"));
        assert_eq!(
            r["self_intersections"],
            parse(r#"{"quality":"indeterminate","reason":"degenerate"}"#)
        );
        assert_eq!(r["self_intersection_pairs"], parse("[[0,2],[0,3],[2,3]]"));
        assert_eq!(r["duplicate_faces"], parse("2"));
        assert_eq!(r["duplicate_face_pairs"], parse("[[0,2],[0,3]]"));
        assert_eq!(r["non_manifold_edges"], parse("3"));
        assert_eq!(r["non_manifold_vertex_ids"], parse("[0,1,2]"));
        assert_eq!(
            r["volume_m3"],
            parse(r#"{"quality":"undefined","reason":"degenerate"}"#)
        );
        c.finish()
    });
}

#[test]
fn volume_loss_guards_use_exact_degeneracy_in_all_four_routes() {
    fn tetrahedron(y: f32, z: f32) -> Vec<u8> {
        let mut bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\nelement face 4\nproperty list uchar int vertex_indices\nend_header\n".to_vec();
        for point in [[1., 1., 0.], [0., 0., 0.], [0., y, 0.], [1., 0., z]] {
            for component in point {
                bytes.extend(component.to_le_bytes());
            }
        }
        for face in [[0_i32, 1, 2], [0, 3, 1], [1, 3, 2], [2, 3, 0]] {
            bytes.push(3);
            for vertex in face {
                bytes.extend(vertex.to_le_bytes());
            }
        }
        bytes
    }

    compare_routes(|bin, pipe| {
        for (y, z, code) in [
            (4.125e-12_f32, 0.25_f32, "undefined_metric"),
            (4.5e-12_f32, 0.5_f32, "unsupported"),
        ] {
            let mut c = Client::new(bin, pipe);
            fs::write(c.dir.join("in.ply"), tetrahedron(y, z)).unwrap();
            c.eval("load", &[("load", r#""in.ply","mesh""#.into())], "");
            let on = ("on", r#""m1",1"#.into());
            let assert = ("assert", r#""volume_loss","<=",0.2"#.into());
            let asserted = c.eval("assert", &[on.clone(), assert], "");
            reject(asserted, code, 2, "aborted");
            let when = (
                "when",
                r#""volume_loss","<=",0.2,[{"op":"move_x","args":[1]}]"#.into(),
            );
            let conditional = c.eval("when", &[on, when], "");
            reject(conditional, code, 2, "aborted");
            c.finish();
        }
    });
}

#[test]
fn crossing_and_isolated_degeneracy_are_read_only_in_all_routes() {
    for (input, metric, pairs) in [
        (
            "v 0 0 0\nv 6 0 0\nv 0 6 0\nv 1 1 -1\nv 1 1 1\nv 2 1 1\nf 1 2 3\nf 4 5 6\n",
            r#"{"quality":"measured","value":1}"#,
            "[[0,1]]",
        ),
        (
            "v 0 0 0\nv 1 0 0\nv 2 0 0\nf 1 2 3\n",
            r#"{"quality":"indeterminate","reason":"degenerate"}"#,
            "[]",
        ),
    ] {
        compare_routes(|bin, pipe| {
            let mut client = Client::new(bin, pipe);
            assert!(fs::write(client.dir.join("in.obj"), input).is_ok());
            client.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
            client.call("inspect", "{}");
            let report = client.call("inspect", QUERY);
            assert_eq!(
                report.object().map(|o| &o["self_intersections"]),
                Ok(&parse(metric))
            );
            assert_eq!(
                report.object().map(|o| &o["self_intersection_pairs"]),
                Ok(&parse(pairs))
            );
            client.call("inspect", QUERY);
            let ops = [
                ("on", r#""m1",1"#.into()),
                ("assert", r#""self_intersections","==",0"#.into()),
            ];
            reject(client.eval("guard", &ops, ""), "unsupported", 2, "aborted");
            client.call("inspect", "{}");
            let transcript = client.finish();
            assert_eq!(transcript[1], transcript[5]);
            assert_eq!(transcript[2], transcript[3]);
            transcript
        });
    }
}
