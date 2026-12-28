use super::{Client, Value, compare_routes, fs, parse, reject};

const INPUT: &str = "v 0 0 0\nv 2 0 0\nv 0 2 0\nv 0 0 -1\n\
v 5 0 0\nv 7 0 0\nv 5 2 0\nv 5 0 -1\n\
g left\nf 1 2 4\nf 2 3 4\nf 3 1 4\ng right\nf 5 6 8\nf 6 7 8\nf 7 5 8\n";
const HEALTH: &str = r#"{"topic":"mesh.health","id":"m1"}"#;
const CHILD: &str =
    r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;

fn open(bin: &str, pipe: bool, bytes: &[u8]) -> Client {
    let mut c = Client::new(bin, pipe);
    fs::write(c.dir.join("in.obj"), bytes).unwrap();
    assert_eq!(
        c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "")
            .object()
            .unwrap()["ok"],
        Value::Bool(true)
    );
    c
}

fn loops(c: &mut Client, n: u32) {
    let r = c.call("inspect", HEALTH).object().unwrap();
    assert_eq!(r["boundary_edges"], parse(&(n * 3).to_string()));
    assert_eq!(r["self_intersection_pairs"], parse("[]"));
}

#[test]
fn fill_holes_draft_selection_rollback_history_and_reopen() {
    compare_routes(|bin, pipe| {
        let mut c = open(bin, pipe, INPUT.as_bytes());
        let on = ("on", r#""m1",1"#.into());
        let fill = ("mesh.fill_holes", String::new());
        reject(
            c.eval("bare", &[on.clone(), fill.clone()], ""),
            "bad_args",
            2,
            "aborted",
        );
        let select = ("select", r#""vertex","x>14m""#.into());
        let mut ops = vec![
            on,
            ("move_x", "10".into()),
            select,
            fill.clone(),
            ("assert", r#""faces","==",6"#.into()),
        ];
        reject(c.eval("abort", &ops, ""), "assert_failed", 5, "rolled_back");
        reject(
            c.call("inspect", r#"{"topic":"mesh.fill_holes","id":"abort"}"#),
            "bad_args",
            1,
            "aborted",
        );
        loops(&mut c, 2);
        ops.pop();
        ops.push(("assert", r#""changed","==",9"#.into()));
        ops.push(("assert", r#""faces","==",7"#.into()));
        let index = c.transcript.len();
        c.eval("fill", &ops, CHILD);
        c.eval("fill", &ops, CHILD);
        assert_eq!(c.transcript[index], c.transcript[index + 1]);
        c.call("inspect", r#"{"topic":"mesh.fill_holes","id":"fill"}"#);
        let r = c.transcript[index].object().unwrap();
        assert_eq!(
            r["output"].object().unwrap()["readback"].text().unwrap(),
            "passed"
        );
        assert_eq!(
            r["repairs"],
            c.transcript[index + 2].object().unwrap()["repairs"]
        );
        let boundaries = r["repairs"].array().unwrap()[0].object().unwrap()["boundaries"]
            .array()
            .unwrap();
        assert_eq!(
            boundaries[0].object().unwrap()["status"].text().unwrap(),
            "preserved"
        );
        let closed = boundaries[1].object().unwrap();
        assert_eq!(closed["faces"], parse("[6,7]"));
        assert_eq!(closed["corner_sources"].array().unwrap().len(), 1);
        let bytes = fs::read(c.dir.join("out.obj")).unwrap();
        let mut fresh = open(bin, pipe, &bytes);
        loops(&mut fresh, 1);
        loops(&mut c, 1);
        c.call("tx", r#"{"key":"undo","action":"undo","head":"t1"}"#);
        loops(&mut c, 2);
        c.call("tx", r#"{"key":"redo","action":"redo","head":"t2"}"#);
        loops(&mut c, 1);
        let r = c
            .eval(
                "noop",
                &[
                    ("on", r#""m1",4"#.into()),
                    ("select", r#""face","x>14m""#.into()),
                    fill,
                    ("assert", r#""changed","==",0"#.into()),
                ],
                "",
            )
            .object()
            .unwrap();
        assert_eq!(r["scene"].text().unwrap(), "unchanged");
        assert!(!r.contains_key("tx"));
        assert_eq!(c.call("inspect", "{}").object().unwrap()["rev"], parse("3"));
        (c.finish(), fresh.finish(), bytes)
    });
}

#[test]
fn fill_holes_inventory_exact_id_and_partial_selection() {
    compare_routes(|bin, pipe| {
        let mut c = open(bin, pipe, INPUT.as_bytes());
        let on = ("on", r#""m1",1"#.into());
        let list = ("mesh.fill_holes", r#""list""#.into());
        let help = c
            .call("inspect", r#"{"topic":"mesh.fill_holes"}"#)
            .object()
            .unwrap();
        assert_eq!(help["topic"].text().unwrap(), "mesh.fill_holes");
        let result = c
            .eval("list", &[on.clone(), list.clone()], "")
            .object()
            .unwrap();
        assert_eq!(result["changed"], parse("0"));
        let id = result["repairs"].array().unwrap()[0].object().unwrap()["boundaries"]
            .array()
            .unwrap()[0]
            .object()
            .unwrap()["id"]
            .text()
            .unwrap()
            .to_owned();
        let partial = c
            .eval(
                "partial",
                &[
                    on.clone(),
                    ("select", r#""face","x<0.2m""#.into()),
                    ("mesh.fill_holes", String::new()),
                ],
                "",
            )
            .object()
            .unwrap();
        assert_eq!(partial["changed"], parse("0"));
        loops(&mut c, 2);
        let target = ("mesh.fill_holes", format!("{id:?}"));
        let zero = ("assert", r#""deviation_max","==",0"#.into());
        reject(
            c.eval(
                "guarded-id",
                &[on.clone(), zero, list.clone(), target.clone()],
                CHILD,
            ),
            "indeterminate",
            4,
            "aborted",
        );
        reject(
            c.eval(
                "mixed",
                &[
                    on.clone(),
                    ("select", r#""face","x>4m""#.into()),
                    target.clone(),
                ],
                "",
            ),
            "bad_args",
            3,
            "aborted",
        );
        let result = c
            .eval("target", &[on, target.clone(), list], CHILD)
            .object()
            .unwrap();
        assert_eq!(result["changed"], parse("1"));
        assert_eq!(
            result["output"].object().unwrap()["readback"]
                .text()
                .unwrap(),
            "passed"
        );
        loops(&mut c, 1);
        reject(
            c.eval("stale", &[("on", r#""m1",2"#.into()), target], ""),
            "bad_args",
            2,
            "aborted",
        );
        c.finish()
    });
}

const GAP: &[u8] = b"v 0 0 0\nv 3 0 0\nv 0 3 0\nv 0 0 -3\nf 1 4 2\nf 2 4 3\nf 3 4 1\n";

#[test]
fn fill_holes_invalidates_identity_and_translation_proofs() {
    compare_routes(|bin, pipe| {
        let mut c = open(bin, pipe, GAP);
        let on = ("on", r#""m1",1"#.into());
        let select = ("select", r#""vertex","z>-1m""#.into());
        let fill = ("mesh.fill_holes", String::new());
        let shift = ("move_x", "1".into());
        let guard = |limit| ("assert", format!(r#""deviation_max","<=",{limit}"#));
        for (key, steps, scene) in [
            (
                "before",
                vec![on.clone(), guard(0), select.clone(), fill.clone()],
                "aborted",
            ),
            (
                "after",
                vec![on.clone(), select.clone(), fill.clone(), guard(0)],
                "rolled_back",
            ),
            (
                "translated-before",
                vec![
                    on.clone(),
                    shift.clone(),
                    guard(1),
                    select.clone(),
                    fill.clone(),
                ],
                "rolled_back",
            ),
            (
                "translated-after",
                vec![on, shift, select, fill, guard(1)],
                "rolled_back",
            ),
        ] {
            reject(
                c.eval(key, &steps, CHILD),
                "indeterminate",
                steps.len(),
                scene,
            );
            assert!(!c.dir.join("out.obj").exists());
            loops(&mut c, 1);
        }
        c.finish()
    });
}

#[test]
fn fill_holes_deviation_uses_draft_and_committed_triangles() {
    compare_routes(|bin, pipe| {
        let mut c = open(bin, pipe, GAP);
        let on = ("on", r#""m1",1"#.into());
        let select = ("select", r#""vertex","z>-1m""#.into());
        let fill = ("mesh.fill_holes", String::new());
        let guard = ("assert", r#""deviation_max","<=","1mm""#.into());
        let measure = ("measure", r#""deviation_max""#.into());
        reject(
            c.eval(
                "cap-guard",
                &[on.clone(), select.clone(), fill.clone(), guard.clone()],
                CHILD,
            ),
            "indeterminate",
            4,
            "rolled_back",
        );
        assert!(!c.dir.join("out.obj").exists());
        loops(&mut c, 1);
        reject(
            c.call("inspect", r#"{"topic":"mesh.fill_holes","id":"cap-guard"}"#),
            "bad_args",
            1,
            "aborted",
        );
        reject(
            c.eval(
                "move-guard",
                &[on.clone(), ("move_x", "1".into()), guard.clone()],
                "",
            ),
            "assert_failed",
            3,
            "rolled_back",
        );
        reject(
            c.eval(
                "when-guard",
                &[
                    on.clone(),
                    select.clone(),
                    fill.clone(),
                    (
                        "when",
                        r#""deviation_max","<=","1mm",[{"op":"move_x","args":[1]}]"#.into(),
                    ),
                ],
                "",
            ),
            "indeterminate",
            4,
            "rolled_back",
        );
        loops(&mut c, 1);
        let i = c.transcript.len();
        c.eval(
            "cap",
            &[
                on,
                ("mesh.fill_holes", r#""list""#.into()),
                select,
                measure.clone(),
                fill,
                measure.clone(),
            ],
            "",
        );
        c.call("inspect", HEALTH);
        let r = c.transcript[i].object().unwrap();
        assert_eq!(r["changed"], parse("1"));
        let values = r["measurements"].array().unwrap();
        assert_eq!(values.len(), 2);
        assert_eq!(
            values[0].object().unwrap()["deviation_max"]
                .object()
                .unwrap()["bounds"],
            parse("[0,0]")
        );
        let after = values[1].object().unwrap();
        assert_eq!(after["step"], parse("6"));
        let health = c.transcript[i + 1].object().unwrap();
        assert_eq!(health["deviation_max"], after["deviation_max"]);
        assert_eq!(
            after["deviation_max"].object().map(|v| &v["witness"]),
            Ok(&parse(r#""axis_extrema_cross_box_l1_v1""#))
        );
        let bounds = health["deviation_max"].object().unwrap()["bounds"]
            .array()
            .unwrap();
        // The cap centroid is 1/sqrt(3) m from the old surface.
        assert_eq!(bounds[0], parse("0"));
        assert!(bounds[1].number().unwrap().parse::<f64>().unwrap() >= 1. / 3f64.sqrt());
        reject(
            c.eval("later", &[("on", r#""m1",2"#.into()), guard.clone()], ""),
            "indeterminate",
            2,
            "aborted",
        );
        loops(&mut c, 0);
        c.call("tx", r#"{"key":"undo","action":"undo","head":"t1"}"#);
        loops(&mut c, 1);
        let result = c
            .eval(
                "restored",
                &[("on", r#""m1",3"#.into()), measure, guard],
                "",
            )
            .object()
            .unwrap();
        assert_eq!(result["scene"].text().unwrap(), "unchanged");
        c.finish()
    });
}

#[test]
fn fill_holes_list_keeps_frozen_and_current_selection_valid() {
    compare_routes(|bin, pipe| {
        let mut c = open(bin, pipe, GAP);
        let on = ("on", r#""m1",1"#.into());
        let list = ("mesh.fill_holes", r#""list""#.into());
        let fill = ("mesh.fill_holes", String::new());
        let pick = ("select", r#""vertex","z>-1m""#.into());
        let use_s1 = ("use", r#""s1""#.into());
        let r = c
            .eval("pick", &[on.clone(), pick.clone()], "")
            .object()
            .unwrap();
        assert_eq!(r["n"], parse("3"));
        assert_eq!(r["sel"].text().unwrap(), "s1");
        reject(
            c.eval(
                "typo",
                &[on.clone(), ("mesh.fill_holes", r#""List""#.into())],
                "",
            ),
            "bad_args",
            2,
            "aborted",
        );
        reject(
            c.eval(
                "dirty",
                &[
                    on.clone(),
                    ("move_x", "1".into()),
                    list.clone(),
                    use_s1.clone(),
                ],
                "",
            ),
            "stale_selection",
            4,
            "aborted",
        );
        let r = c
            .eval("reuse", &[on, list.clone(), use_s1, fill.clone()], "")
            .object()
            .unwrap();
        assert_eq!(r["scene"].text().unwrap(), "committed");
        assert_eq!(r["changed"], parse("1"));
        let steps = r["repairs"].array().unwrap();
        assert_eq!(steps[0].object().unwrap()["changed"], parse("0"));
        assert_eq!(steps[1].object().unwrap()["changed"], parse("1"));
        loops(&mut c, 0);
        c.call("tx", r#"{"key":"undo","action":"undo","head":"t1"}"#);
        let r = c
            .eval(
                "active",
                &[("on", r#""m1",3"#.into()), pick, list, fill],
                "",
            )
            .object()
            .unwrap();
        assert_eq!(r["changed"], parse("1"));
        loops(&mut c, 0);
        c.finish()
    });
}

#[test]
fn fill_holes_empty_selection_rejects_dynamic_frozen_and_moved_drafts() {
    compare_routes(|bin, pipe| {
        let mut c = open(bin, pipe, GAP);
        let on = ("on", r#""m1",1"#.into());
        let fill = ("mesh.fill_holes", String::new());
        let empty = ("select", r#""vertex","z>1m""#.into());
        let r = c
            .eval("pick", &[on.clone(), empty.clone()], "")
            .object()
            .unwrap();
        assert_eq!(r["n"], parse("0"));
        for (key, selection) in [
            ("frozen", ("use", r#""s1""#.into())),
            ("direct", empty.clone()),
            ("faces", ("select", r#""face","z>1m""#.into())),
        ] {
            reject(
                c.eval(key, &[on.clone(), selection, fill.clone()], ""),
                "empty_selection",
                3,
                "aborted",
            );
        }
        reject(
            c.eval(
                "draft",
                &[on.clone(), ("move_x", "1".into()), empty, fill.clone()],
                CHILD,
            ),
            "empty_selection",
            4,
            "rolled_back",
        );
        assert!(!c.dir.join("out.obj").exists());
        loops(&mut c, 1);
        let r = c
            .eval(
                "partial",
                &[
                    on,
                    ("select", r#""vertex","x>2m""#.into()),
                    fill,
                    ("assert", r#""deviation_max","==",0"#.into()),
                ],
                "",
            )
            .object()
            .unwrap();
        assert_eq!(r["n"], parse("1"));
        assert_eq!(r["changed"], parse("0"));
        assert_eq!(r["scene"].text().unwrap(), "unchanged");
        assert_eq!(c.call("inspect", "{}").object().unwrap()["rev"], parse("0"));
        c.finish()
    });
}

const TRIANGLE: &[u8] = b"v 0 0 0\nv 3 0 0\nv 0 3 0\nf 1 2 3\n";

fn pair(bin: &str, pipe: bool, second: &[u8]) -> Client {
    open_pair(bin, pipe, GAP, second)
}

fn open_pair(bin: &str, pipe: bool, first: &[u8], second: &[u8]) -> Client {
    let mut c = Client::new(bin, pipe);
    fs::write(c.dir.join("a.obj"), first).unwrap();
    fs::write(c.dir.join("b.obj"), second).unwrap();
    let load = [
        ("load", r#""a.obj","mesh""#.into()),
        ("load", r#""b.obj","mesh""#.into()),
    ];
    assert_eq!(
        c.eval("load", &load, "").object().unwrap()["ok"],
        Value::Bool(true)
    );
    c
}

fn fill_then_switch() -> Vec<(&'static str, String)> {
    vec![
        ("on", r#""m1",1"#.into()),
        ("select", r#""vertex","z>-1m""#.into()),
        ("mesh.fill_holes", String::new()),
        ("on", r#""m2",1"#.into()),
    ]
}

fn check_pair(c: &mut Client, expected: [(&str, u32, u32); 2]) {
    for (src, faces, edges) in expected {
        let (id, _) = src.split_once('@').unwrap();
        let h = c
            .call(
                "inspect",
                &format!(r#"{{"topic":"mesh.health","id":"{id}"}}"#),
            )
            .object()
            .unwrap();
        assert_eq!(h["src"].text().unwrap(), src);
        assert_eq!(h["faces"], parse(&faces.to_string()));
        assert_eq!(h["boundary_edges"], parse(&edges.to_string()));
    }
}

#[test]
fn fill_holes_target_controls_guards_branches_and_measurements() {
    compare_routes(|bin, pipe| {
        let mut c = pair(bin, pipe, GAP);
        let mut steps = fill_then_switch();
        steps.push(("assert", r#""faces","==",4"#.into()));
        reject(
            c.eval("guard", &steps, ""),
            "assert_failed",
            5,
            "rolled_back",
        );
        check_pair(&mut c, [("m1@1", 3, 3), ("m2@1", 3, 3)]);
        steps.pop();
        let measure = ("measure", r#""deviation_max""#.into());
        steps.extend([
            measure.clone(),
            ("select", r#""vertex","z>-1m""#.into()),
            (
                "when",
                r#""faces","==",4,[{"op":"mesh.fill_holes","args":[]}]"#.into(),
            ),
            ("on", r#""m1",1"#.into()),
            ("assert", r#""faces","==",4"#.into()),
            measure,
        ]);
        let r = c.eval("branch", &steps, "").object().unwrap();
        assert_eq!(r["changed"], parse("1"));
        let values = r["measurements"].array().unwrap();
        assert_eq!(values.len(), 2);
        for (i, step) in [5, 11].into_iter().enumerate() {
            let m = values[i].object().unwrap();
            assert_eq!(m["step"], parse(&step.to_string()));
            assert_eq!(
                m["deviation_max"].object().unwrap()["bounds"] == parse("[0,0]"),
                i == 0
            );
        }
        check_pair(&mut c, [("m1@2", 4, 0), ("m2@1", 3, 3)]);
        c.finish()
    });
}

#[test]
fn fill_holes_counts_follow_each_draft_but_changed_spans_the_batch() {
    compare_routes(|bin, pipe| {
        let mut c = pair(bin, pipe, TRIANGLE);
        let a = ("on", r#""m1",1"#.into());
        let b = ("on", r#""m2",1"#.into());
        let repair = ("mesh.repair", String::new());
        let control = [
            a.clone(),
            repair.clone(),
            b.clone(),
            ("assert", r#""faces","==",3"#.into()),
        ];
        reject(
            c.eval("control", &control, ""),
            "assert_failed",
            4,
            "aborted",
        );
        let mut steps = fill_then_switch();
        let shift = ("move_x", "1".into());
        steps.extend([shift.clone(), ("assert", r#""changed","==",5"#.into())]);
        reject(
            c.eval("wrong", &steps, ""),
            "assert_failed",
            6,
            "rolled_back",
        );
        check_pair(&mut c, [("m1@1", 3, 3), ("m2@1", 1, 3)]);
        steps.pop();
        steps.extend([
            ("assert", r#""changed","==",4"#.into()),
            ("assert", r#""vertices","==",3"#.into()),
            repair,
            a,
            ("assert", r#""faces","==",4"#.into()),
            ("assert", r#""vertices","==",4"#.into()),
            shift,
            b,
            ("assert", r#""faces","==",1"#.into()),
            ("assert", r#""changed","==",8"#.into()),
        ]);
        let r = c.eval("roundtrip", &steps, "").object().unwrap();
        assert_eq!(r["changed"], parse("8"));
        check_pair(&mut c, [("m1@2", 4, 0), ("m2@2", 1, 3)]);
        c.finish()
    });
}

#[test]
fn fill_holes_other_target_keeps_use_and_rebind_valid_with_or_without_list() {
    compare_routes(|bin, pipe| {
        let mut runs = vec![];
        for binding in ["use", "rebind"] {
            for list in [false, true] {
                let mut c = pair(bin, pipe, GAP);
                let freeze = [
                    ("on", r#""m2",1"#.into()),
                    ("select", r#""vertex","z>-1m""#.into()),
                ];
                let s = c.eval("pick", &freeze, "").object().unwrap();
                assert_eq!(s["sel"].text().unwrap(), "s1");
                let mut steps = fill_then_switch();
                if list {
                    steps.push(("mesh.fill_holes", r#""list""#.into()));
                }
                steps.extend([
                    (binding, r#""s1""#.into()),
                    ("mesh.fill_holes", String::new()),
                ]);
                let r = c.eval("both", &steps, "").object().unwrap();
                assert_eq!(r["changed"], parse("2"));
                assert_eq!(r["revisions"], parse(r#"{"m1":2,"m2":2}"#));
                check_pair(&mut c, [("m1@2", 4, 0), ("m2@2", 4, 0)]);
                runs.push(c.finish());
            }
        }
        runs
    });
}

#[test]
fn fill_holes_returning_to_a_moved_mesh_after_clipping_another() {
    compare_routes(|bin, pipe| {
        let mut c = pair(bin, pipe, TRIANGLE);
        let steps = [
            ("on", r#""m1",1"#.into()),
            ("move_x", "10".into()),
            ("on", r#""m2",1"#.into()),
            ("mesh.clip_box", "[-1,-1,-1],[2,4,1]".into()),
            ("assert", r#""faces","==",2"#.into()),
            ("on", r#""m1",1"#.into()),
            ("assert", r#""faces","==",3"#.into()),
            ("select", r#""vertex","x>9m""#.into()),
            ("mesh.fill_holes", String::new()),
            ("on", r#""m2",1"#.into()),
            ("assert", r#""faces","==",2"#.into()),
        ];
        let r = c.eval("cut", &steps, "").object().unwrap();
        assert_eq!(r["scene"].text().unwrap(), "committed");
        check_pair(&mut c, [("m1@2", 4, 0), ("m2@2", 2, 4)]);
        c.finish()
    });
}

// Both cones reach x=[10,13]. Only the second entry box intersects the clip box.
const OFFSET_GAP: &[u8] = b"v 8 0 0\nv 11 0 0\nv 8 3 0\nv 8 0 -3\nf 1 4 2\nf 2 4 3\nf 3 4 1\n";

fn moved_clip(distance: &str) -> Vec<(&'static str, String)> {
    vec![
        ("on", r#""m1",1"#.into()),
        ("move_x", distance.into()),
        ("on", r#""m2",1"#.into()),
        ("select", r#""vertex","z>-1m""#.into()),
        ("mesh.fill_holes", String::new()),
        ("on", r#""m1",1"#.into()),
        ("mesh.clip_box", "[9,-1,-4],[12,4,1]".into()),
        ("mesh.fill_holes", r#""list""#.into()),
    ]
}

#[test]
fn fill_holes_clip_rejects_rebound_entry_rows_after_either_translation() {
    compare_routes(|bin, pipe| {
        [(GAP, "10"), (OFFSET_GAP, "2")].map(|(src, distance)| {
            let mut c = open_pair(bin, pipe, src, GAP);
            let freeze = [
                ("on", r#""m1",1"#.into()),
                ("select", r#""vertex","z>-1m""#.into()),
            ];
            let s = c.eval("freeze", &freeze, "").object().unwrap();
            assert_eq!(s["sel"].text().unwrap(), "s1");
            assert_eq!(s["n"], parse("3"));
            for (key, op) in [
                ("cap", ("mesh.fill_holes", String::new())),
                ("shift", ("move_x", r#""selection",1"#.into())),
            ] {
                let mut steps = moved_clip(distance);
                steps.extend([("rebind", r#""s1""#.into()), op]);
                // Draft-aware rebind rejects changed topology before either write.
                reject(
                    c.eval(key, &steps, ""),
                    "ambiguous_mapping",
                    9,
                    "rolled_back",
                );
                check_pair(&mut c, [("m1@1", 3, 3), ("m2@1", 3, 3)]);
                for topic in ["mesh.clip_box", "mesh.fill_holes"] {
                    let args = format!(r#"{{"topic":"{topic}","id":"{key}"}}"#);
                    reject(c.call("inspect", &args), "bad_args", 1, "aborted");
                }
            }
            let h = c
                .call("inspect", r#"{"topic":"history"}"#)
                .object()
                .unwrap();
            assert_eq!(h["undo"], parse("0"));
            c.finish()
        })
    });
}

#[test]
fn fill_holes_clip_guard_sees_the_same_surface_after_either_translation() {
    compare_routes(|bin, pipe| {
        let runs = [(GAP, "10"), (OFFSET_GAP, "2")].map(|(src, distance)| {
            let mut c = open_pair(bin, pipe, src, GAP);
            let mut steps = moved_clip(distance);
            steps.extend([
                ("when", r#""faces","==",3,[{"op":"select","args":["vertex","x>9m"]},{"op":"mesh.fill_holes","args":[]}]"#.into()),
                ("assert", r#""faces","==",5"#.into()),
                ("assert", r#""vertices","==",6"#.into()),
            ]);
            let r = c.eval("guard", &steps, "").object().unwrap();
            assert_eq!(r["changed"], parse("11"));
            let clip = r["clips"].array().unwrap()[0].object().unwrap();
            assert_eq!(clip["step"], parse("7"));
            assert_eq!(clip["faces"], parse("5"));
            assert_eq!(clip["vertices"], parse("6"));
            let repairs = r["repairs"].array().unwrap();
            assert_eq!(repairs.len(), 2);
            let rim = repairs[1].object().unwrap()["boundaries"].array().unwrap()[0].object().unwrap();
            assert_eq!(rim["edges"], parse("5"));
            assert_eq!(rim["status"].text().unwrap(), "preserved");
            check_pair(&mut c, [("m1@2", 5, 5), ("m2@2", 4, 0)]);
            c.finish()
        });
        // Entry-relative deviation may differ, but the entire edit receipt agrees.
        assert_eq!(runs[0][1], runs[1][1]);
        runs
    });
}

#[test]
fn fill_holes_clip_moved_out_of_box_preserves_the_draft() {
    compare_routes(|bin, pipe| {
        let mut c = open(bin, pipe, GAP);
        let steps = [
            ("on", r#""m1",1"#.into()),
            ("move_x", "10".into()),
            ("mesh.clip_box", "[-1,-1,-4],[2,4,1]".into()),
            ("assert", r#""faces","==",3"#.into()),
            ("assert", r#""changed","==",4"#.into()),
            ("select", r#""vertex","x>9m""#.into()),
            ("mesh.fill_holes", String::new()),
        ];
        let r = c.eval("miss", &steps, "").object().unwrap();
        assert!(!r.contains_key("clips"));
        assert_eq!(r["changed"], parse("5"));
        loops(&mut c, 0);
        c.finish()
    });
}

#[test]
fn fill_holes_noop_clip_keeps_stable_rebind_after_a_move() {
    compare_routes(|bin, pipe| {
        let mut c = open(bin, pipe, GAP);
        let on = ("on", r#""m1",1"#.into());
        let freeze = [on.clone(), ("select", r#""vertex","z>-1m""#.into())];
        assert_eq!(
            c.eval("freeze", &freeze, "").object().unwrap()["n"],
            parse("3")
        );
        let steps = [
            on,
            ("move_x", "10".into()),
            ("mesh.clip_box", "[9,-1,-4],[14,4,1]".into()),
            ("mesh.repair", String::new()),
            ("rebind", r#""s1""#.into()),
            ("mesh.fill_holes", String::new()),
        ];
        let r = c.eval("uncut", &steps, "").object().unwrap();
        assert_eq!(r["changed"], parse("5"));
        loops(&mut c, 0);
        c.finish()
    });
}

#[test]
fn fill_holes_rebinds_ordered_original_faces_but_caps_have_no_prior_face() {
    compare_routes(|bin, pipe| {
        let mut c = open(bin, pipe, GAP);
        let on = ("on", r#""m1",1"#.into());
        c.eval(
            "pick",
            &[on.clone(), ("select", r#""face",[2,0,1]"#.into())],
            "",
        );
        let steps = [
            on,
            ("use", r#""s1""#.into()),
            ("mesh.fill_holes", String::new()),
            ("rebind", r#""s1""#.into()),
            ("mesh.fill_holes", r#""list""#.into()),
            ("measure", r#""deviation_max""#.into()),
        ];
        let result = c.eval("fill", &steps, "").object().unwrap();
        assert_eq!(result["changed"], parse("1"));
        assert_eq!(result["measurements"].array().unwrap().len(), 1);
        assert_eq!(
            result["rebindings"].array().unwrap()[0].object().unwrap()["sel"],
            parse(r#""s2""#)
        );
        let ordered = c
            .call("inspect", r#"{"topic":"select","id":"s2"}"#)
            .object()
            .unwrap();
        assert_eq!(ordered["members"], parse("[2,0,1]"));
        let next = ("on", r#""m1",2"#.into());
        assert_eq!(
            c.eval("use", &[next.clone(), ("use", r#""s2""#.into())], "")
                .object()
                .unwrap()["ok"],
            Value::Bool(true)
        );
        c.eval("cap", &[next, ("select", r#""face",[3]"#.into())], "");
        c.call("tx", r#"{"key":"undo","action":"undo","head":"t1"}"#);
        reject(
            c.eval(
                "reverse",
                &[("on", r#""m1",3"#.into()), ("rebind", r#""s3""#.into())],
                "",
            ),
            "ambiguous_mapping",
            2,
            "aborted",
        );
        c.finish()
    });
}
