use super::{Client, Value, compare_routes, fs, parse, reject};

const INPUT: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\n\
    vt 0 0\nvt 1 0\nvt 0 1\nvn 1 0 0\nvn 0 1 0\nvn 0 0 1\ng base\n\
    f 1/1/1 2/2/2 3/3/3\ng sides\nf 1/1/1 2/2/2 4/3/3\n\
    f 1/1/1 4/2/2 3/3/3\nf 2/1/1 3/2/2 4/3/3\n";
const HEALTH: &str = r#"{"topic":"mesh.health","id":"m1"}"#;

fn load(bin: &str, pipe: bool, input: &str) -> Client {
    let mut c = Client::new(bin, pipe);
    fs::write(c.dir.join("in.obj"), input).unwrap();
    assert_eq!(
        c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "")
            .object()
            .unwrap()["ok"],
        Value::Bool(true)
    );
    c
}

#[test]
fn orientation_assert_history_source_map_export_and_independent_readback() {
    compare_routes(|bin, pipe| {
        let mut c = load(bin, pipe, INPUT);
        assert_eq!(
            c.call("inspect", r#"{"topic":"mesh.orient"}"#)
                .object()
                .unwrap()["topic"]
                .text()
                .unwrap(),
            "mesh.orient"
        );
        let on = ("on", r#""m1",1"#.into());
        let orient = ("mesh.orient", String::new());
        reject(
            c.eval(
                "abort",
                &[
                    on.clone(),
                    orient.clone(),
                    ("assert", r#""changed","==",0"#.into()),
                ],
                "",
            ),
            "assert_failed",
            3,
            "rolled_back",
        );
        reject(
            c.call("inspect", r#"{"topic":"mesh.orient","id":"abort"}"#),
            "bad_args",
            1,
            "aborted",
        );
        fn health(c: &mut Client) -> &Value {
            &c.call("inspect", HEALTH).object().unwrap()["inconsistent_winding_edges"]
        }
        assert_eq!(health(&mut c), &parse("3"));
        let ops = [
            on,
            orient.clone(),
            ("assert", r#""changed","==",1"#.into()),
            ("assert", r#""faces","==",4"#.into()),
            ("assert", r#""vertices","==",4"#.into()),
        ];
        let child =
            r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
        let index = c.transcript.len();
        c.eval("fix", &ops, child);
        c.eval("fix", &ops, child);
        assert_eq!(c.transcript[index], c.transcript[index + 1]);
        let body = c.transcript[index].object().unwrap();
        assert_eq!(body["tx"].text().unwrap(), "t1");
        assert_eq!(
            body["output"].object().unwrap()["readback"].text().unwrap(),
            "passed"
        );
        let map = c
            .call("inspect", r#"{"topic":"mesh.repair","id":"fix"}"#)
            .object()
            .unwrap()["repairs"]
            .array()
            .unwrap()[0]
            .object()
            .unwrap();
        assert_eq!(map["flipped_faces"], parse("[0]"));
        assert_eq!(map["flipped_corner_sources"], parse("[0,2,1]"));
        assert_eq!(
            map["regions"],
            parse(r#"[{"faces":[0,1,2,3],"status":"closed","depth":0}]"#)
        );
        assert_eq!(health(&mut c), &parse("0"));
        let output = fs::read_to_string(c.dir.join("out.obj")).unwrap();
        assert_eq!(
            output
                .lines()
                .filter(|s| s.starts_with("f "))
                .collect::<Vec<_>>(),
            [
                "f 1/1/1 3/3/3 2/2/2",
                "f 1/1/1 2/2/2 4/3/3",
                "f 1/1/1 4/2/2 3/3/3",
                "f 2/1/1 3/2/2 4/3/3"
            ]
        );
        let mut fresh = load(bin, pipe, &output);
        assert_eq!(health(&mut fresh), &parse("0"));
        assert_eq!(
            c.call("tx", r#"{"key":"undo","action":"undo","head":"t1"}"#)
                .object()
                .unwrap()["tx"]
                .text()
                .unwrap(),
            "t2"
        );
        assert_eq!(health(&mut c), &parse("3"));
        assert_eq!(
            c.call("tx", r#"{"key":"redo","action":"redo","head":"t2"}"#)
                .object()
                .unwrap()["tx"]
                .text()
                .unwrap(),
            "t3"
        );
        assert_eq!(health(&mut c), &parse("0"));
        let r = c
            .eval(
                "noop",
                &[
                    ("on", r#""m1",4"#.into()),
                    orient,
                    ("assert", r#""changed","==",0"#.into()),
                ],
                "",
            )
            .object()
            .unwrap();
        assert_eq!(r["scene"].text().unwrap(), "unchanged");
        assert!(!r.contains_key("tx"));
        assert_eq!(c.call("inspect", "{}").object().unwrap()["rev"], parse("3"));
        (c.finish(), fresh.finish(), output)
    });
}

#[test]
fn orientation_selection_is_local_and_empty_selection_never_widens() {
    compare_routes(|bin, pipe| {
        let mut c = load(
            bin,
            pipe,
            "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\nf 1 4 2\nf 1 3 4\nf 2 4 3\n",
        );
        let on = ("on", r#""m1",1"#.into());
        let orient = ("mesh.orient", String::new());
        reject(
            c.eval(
                "empty",
                &[
                    on.clone(),
                    ("select", r#""face","z>10m""#.into()),
                    orient.clone(),
                ],
                "",
            ),
            "empty_selection",
            3,
            "aborted",
        );
        let preview = c
            .eval(
                "preview",
                &[on.clone(), ("select", r#""face","z<0.1m""#.into())],
                "",
            )
            .object()
            .unwrap();
        assert_eq!(preview["n"], parse("1"));
        let key = format!("{:?}", preview["sel"].text().unwrap());
        let ops = [
            on,
            ("use", key),
            ("assert", r#""fraction","==",0.25"#.into()),
            orient.clone(),
            ("assert", r#""changed","==",1"#.into()),
        ];
        assert_eq!(
            c.eval("one", &ops, "").object().unwrap()["scene"]
                .text()
                .unwrap(),
            "committed"
        );
        let map = c
            .call("inspect", r#"{"topic":"mesh.orient","id":"one"}"#)
            .object()
            .unwrap()["repairs"]
            .array()
            .unwrap()[0]
            .object()
            .unwrap();
        assert_eq!(map["flipped_faces"], parse("[0]"));
        let ops = [
            ("on", r#""m1",2"#.into()),
            orient,
            ("assert", r#""changed","==",3"#.into()),
            ("mesh.repair", String::new()),
        ];
        assert_eq!(
            c.eval("rest", &ops, "").object().unwrap()["scene"]
                .text()
                .unwrap(),
            "committed"
        );
        c.finish()
    });
}

#[test]
fn orientation_unrepaired_reasons_and_physical_ids_survive_a_noop() {
    compare_routes(|bin, pipe| {
        let mut c = load(
            bin,
            pipe,
            "v 0 0 0\nv 0 1 0\nv 1 0 0\nv 1 1 0\nv 2 0 1\nv 2 1 -1\nv 4 0 0\nv 5 0 0\nv 4 1 0\nf 1 3 2\nf 2 3 4\nf 3 5 4\nf 4 5 6\nf 5 2 6\nf 6 2 1\nf 7 8 9\n",
        );
        let r = c
            .eval(
                "check",
                &[
                    ("on", r#""m1",1"#.into()),
                    ("mesh.orient", String::new()),
                    ("assert", r#""changed","==",0"#.into()),
                ],
                "",
            )
            .object()
            .unwrap();
        assert_eq!(r["scene"].text().unwrap(), "unchanged");
        assert_eq!(
            r["repairs"],
            parse(
                r#"[{"step":2,"changed":0,"unrepaired":{"non_orientable":6,"insufficient_evidence":1}}]"#
            )
        );
        let map = c
            .call("inspect", r#"{"topic":"mesh.orient","id":"check"}"#)
            .object()
            .unwrap()["repairs"]
            .array()
            .unwrap()[0]
            .object()
            .unwrap();
        assert_eq!(
            map["regions"],
            parse(
                r#"[{"faces":[0,1,2,3,4,5],"status":"unrepaired","reason":"non_orientable"},{"faces":[6],"status":"unrepaired","reason":"insufficient_evidence"}]"#
            )
        );
        c.finish()
    });
}

#[test]
fn orientation_open_bowl_respects_world_space_vertex_scope_and_noop_receipt() {
    compare_routes(|bin, pipe| {
        let mut c = load(
            bin,
            pipe,
            "v 100 0 -1\nv 101 0 0\nv 100 1 0\nv 99 0 0\nv 100 -1 0\nf 1 2 3\nf 1 3 4\nf 1 4 5\nf 1 5 2\n",
        );
        for (rev, count) in [(1, 2), (2, 0)] {
            let ops = [
                ("on", format!(r#""m1",{rev}"#)),
                ("select", r#""vertex","x<100.5m""#.into()),
                ("mesh.orient", String::new()),
                ("assert", format!(r#""changed","==",{count}"#)),
            ];
            let body = c.eval(&format!("patch{rev}"), &ops, "").object().unwrap();
            assert_eq!(body["changed"], parse(&count.to_string()));
            assert_eq!(
                body["repairs"].array().unwrap()[0].object().unwrap()["changed"],
                parse(&count.to_string())
            );
        }
        let map = c
            .call("inspect", r#"{"topic":"mesh.orient","id":"patch1"}"#)
            .object()
            .unwrap()["repairs"]
            .array()
            .unwrap()[0]
            .object()
            .unwrap();
        assert_eq!(map["flipped_faces"], parse("[1,2]"));
        assert_eq!(
            map["regions"],
            parse(r#"[{"faces":[1,2],"status":"open"}]"#)
        );
        c.finish()
    });
}

// Regression fixtures for thin shells, local subdivision and exact face selection.
const THIN: &str = "v -1 -1 0\nv 1 -1 0\nv 0 1 0\nv 0 0 0.00000000001\nv -0.05 -0.05 0.000000000002\nv 0.05 -0.05 0.000000000002\nv 0 0.05 0.000000000002\nv 0 0 0.000000000006\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\nf 5 6 7\nf 5 8 6\nf 5 7 8\nf 6 8 7\n";
const NESTED: &str = "v 0 0 0\nv 10 0 0\nv 0 10 0\nv 0 0 10\nv 0.00001 0 0\nv 0 0.00001 0\nv 1 1 1\nv 2 1 1\nv 1 2 1\nv 1 1 2\nf 1 6 5\nf 5 6 2\nf 2 6 3\nf 1 5 4\nf 5 2 4\nf 1 4 6\nf 6 4 3\nf 2 3 4\nf 7 8 9\nf 7 10 8\nf 7 9 10\nf 8 10 9\n";
const CENTROID: &str = "v 0 0 0\nv 72057594037927936 0 0\nv -72057594037927936 72057594037927936 0\nv 1 0 72057594037927936\nf 1 2 3\nf 1 4 2\nf 1 3 4\nf 2 4 3\n";

#[test]
fn orientation_preserves_cavities_and_only_flips_exactly_selected_faces() {
    for (input, flipped, regions) in [
        (
            THIN,
            "[]",
            r#"[{"faces":[0,1,2,3],"status":"closed","depth":0},{"faces":[4,5,6,7],"status":"closed","depth":1}]"#,
        ),
        (
            NESTED,
            "[]",
            r#"[{"faces":[0,1,2,3,4,5,6,7],"status":"closed","depth":0},{"faces":[8,9,10,11],"status":"closed","depth":1}]"#,
        ),
        (
            CENTROID,
            "[0,2]",
            r#"[{"faces":[0,2],"status":"closed","depth":0}]"#,
        ),
    ] {
        compare_routes(|bin, pipe| {
            let mut c = load(bin, pipe, input);
            let mut ops = vec![("on", r#""m1",1"#.into())];
            let count = if input == CENTROID {
                ops.push(("select", r#""face","x<=0m""#.into()));
                2
            } else {
                0
            };
            ops.push(("mesh.orient", String::new()));
            ops.push(("assert", format!(r#""changed","==",{count}"#)));
            let result = c.eval("fix", &ops, "").object().unwrap();
            assert_eq!(result["ok"], Value::Bool(true));
            assert_eq!(result.contains_key("tx"), count != 0);
            let map = c
                .call("inspect", r#"{"topic":"mesh.orient","id":"fix"}"#)
                .object()
                .unwrap()["repairs"]
                .array()
                .unwrap()[0]
                .object()
                .unwrap();
            assert_eq!(map["flipped_faces"], parse(flipped));
            assert_eq!(map["regions"], parse(regions));
            c.finish()
        });
    }
}

#[test]
fn orientation_rejects_a_subthreshold_face_and_its_possible_cavity() {
    const LOWER: &str = "v 1 1 0\nv 0 0 0\nv 0 0.00000000000399998 0\nv 0 0 1\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";
    const UNCERTAIN: &str = "v 1 1 0\nv 0 0 0\nv 0 0.00000000000399998 0\nv 0 0 1\nv 1e-12 2e-12 1e-12\nv 1.5e-12 2e-12 1e-12\nv 1e-12 2.5e-12 1e-12\nv 1e-12 2e-12 1.5e-12\nf 1 2 3\nf 1 4 2\nf 1 3 4\nf 2 4 3\nf 5 7 6\nf 5 6 8\nf 5 8 7\nf 6 7 8\n";
    for (input, count) in [(LOWER, 4), (UNCERTAIN, 8)] {
        compare_routes(|bin, pipe| {
            let mut c = load(bin, pipe, input);
            let body = c
                .eval(
                    "fix",
                    &[
                        ("on", r#""m1",1"#.into()),
                        ("mesh.orient", String::new()),
                        ("assert", r#""changed","==",0"#.into()),
                    ],
                    "",
                )
                .object()
                .unwrap();
            assert_eq!(body["scene"].text().unwrap(), "unchanged");
            assert!(!body.contains_key("tx"));
            let stats = body["repairs"].array().unwrap()[0].object().unwrap();
            assert_eq!(
                stats["unrepaired"].object().unwrap()["insufficient_evidence"],
                parse(&count.to_string())
            );
            let map = c
                .call("inspect", r#"{"topic":"mesh.orient","id":"fix"}"#)
                .object()
                .unwrap()["repairs"]
                .array()
                .unwrap()[0]
                .object()
                .unwrap();
            assert_eq!(map["flipped_faces"], parse("[]"));
            let regions = map["regions"].array().unwrap();
            assert_eq!(regions.len(), count / 4);
            for (i, region) in regions.iter().enumerate() {
                let region = region.object().unwrap();
                assert_eq!(
                    region["faces"],
                    parse(if i == 0 { "[0,1,2,3]" } else { "[4,5,6,7]" })
                );
                assert_eq!(region["reason"].text().unwrap(), "insufficient_evidence");
            }
            c.finish()
        });
    }
}
