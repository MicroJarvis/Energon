use super::{Client, Value, compare_routes, fixture, fs, parse, reject};

type Op = (&'static str, String);

fn start(bin: &str, pipe: bool) -> Client {
    let mut c = Client::new(bin, pipe);
    let core = c.call("inspect", "{}").object().unwrap();
    assert!(
        core["capabilities"]
            .array()
            .unwrap()
            .contains(&parse(r#""deform.ffd""#))
    );
    assert_eq!(
        c.call("inspect", r#"{"topic":"deform.ffd"}"#)
            .object()
            .unwrap()["reversible"],
        Value::Bool(true)
    );
    fs::write(c.dir.join("m.obj"), "v 0 0 0\nv 0.4 0 0\nv 0 0.25 0\nv 0.4 0.25 0\nv 0 0.5 0\nv 0.4 0.5 0\nf 1 2 3\nf 2 4 3\nf 3 4 5\nf 4 6 5\n").unwrap();
    fixture(&c.dir.join("s.ply"));
    let m = ("load", r#""m.obj","mesh""#.into());
    let g = ("load", r#""s.ply","gs","world""#.into());
    assert_eq!(
        c.eval("load", &[m.clone(), m, g.clone(), g], "")
            .object()
            .unwrap()["ok"],
        Value::Bool(true)
    );
    c
}

fn on(id: &str, rev: u32) -> Op {
    ("on", format!(r#""{id}",{rev}"#))
}

fn edit(x: &str, spec: &str) -> Op {
    let offsets = vec![format!("[{x},0,0]"); 64].join(",");
    (
        "deform.ffd",
        format!(r#""whole","world",[[4,4,4],[-1,-1,-1],[1,1,1],[{offsets}]],{spec}"#),
    )
}

fn probe(control: u32, rows: &str) -> Op {
    (
        "weight.field",
        format!(r#""euclidean",2,[{control}],[],[{rows}]"#),
    )
}

fn dist(r: &Value, measurement: usize, row: usize) -> f64 {
    let receipt = r.object().unwrap();
    assert_eq!(receipt["ok"], Value::Bool(true), "{r:?}");
    receipt["measurements"].array().unwrap()[measurement]
        .object()
        .unwrap()["weight_field"]
        .object()
        .unwrap()["samples"]
        .array()
        .unwrap()[row]
        .object()
        .unwrap()["distance_m"]
        .number()
        .unwrap()
        .parse()
        .unwrap()
}

const HANDLE: &str = r#""geodesic","60cm",[4],[0,1]"#;
const POINT: &str = r#""euclidean",0.0001,[0],[1]"#;

#[test]
fn draft_isolation_m04_and_mixed_history() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let m = on("m1", 1);
        let g = on("g1", 1);
        let zero = edit("-0.0", HANDLE);
        let no_op = c.eval("zero", &[m.clone(), zero], "");
        assert_eq!(no_op.object().unwrap()["scene"].text(), Ok("unchanged"));
        let pos = c.transcript.len();
        c.eval("zero", &[m.clone(), edit("0", HANDLE)], "");
        assert_eq!(c.transcript.get(pos - 1), c.transcript.last());
        let pos = c.transcript.len();
        let ops = [
            m.clone(),
            edit(r#""10mm""#, HANDLE),
            g.clone(),
            edit("-0.01", POINT),
            on("m2", 1),
            probe(1, "4,2,0"),
            on("g2", 1),
            probe(0, "1"),
            m.clone(),
            probe(1, "4,2,0"),
            g.clone(),
            probe(0, "1"),
        ];
        let r = c.eval("mix", &ops, "");
        let width = 0.4f32 as f64;
        let initial = width.hypot(0.5);
        let moved = (width - 0.01f32 as f64).hypot(0.5);
        assert_eq!(dist(r, 0, 0), initial);
        assert_eq!(dist(r, 1, 0), 1. / 1024.);
        assert_eq!(dist(r, 2, 0), moved);
        assert!(dist(r, 2, 1) < dist(r, 0, 1) && dist(r, 2, 1) > (width - 0.01).hypot(0.25));
        assert_eq!(dist(r, 2, 2), width);
        assert_eq!(dist(r, 3, 0), 1. / 1024. + 0.01f32 as f64);
        assert_eq!(
            r.object().unwrap()["revisions"],
            parse(r#"{"m1":2,"g1":2}"#)
        );
        c.pipe = !pipe;
        c.eval("mix", &ops, "");
        assert_eq!(c.transcript.last(), c.transcript.get(pos));
        c.pipe = pipe;
        c.receipt("mix");
        assert_eq!(c.transcript.last(), c.transcript.get(pos));
        reject(
            c.eval("mix", &[m.clone(), edit("0.02", HANDLE)], ""),
            "key_conflict",
            1,
            "aborted",
        );
        reject(
            c.eval("stale", &[m, edit("0.01", HANDLE)], ""),
            "stale_rev",
            1,
            "aborted",
        );
        for (action, head, target, d) in
            [("undo", 1, initial, 0.), ("redo", 2, moved, 0.01f32 as f64)]
        {
            let tx = c.call(
                "tx",
                &format!(r#"{{"key":"{action}","head":"t{head}","action":"{action}"}}"#),
            );
            assert_eq!(tx.object().unwrap()["ok"], Value::Bool(true));
            let r = c.eval(
                &format!("read{head}"),
                &[
                    on("m1", head + 2),
                    probe(1, "4"),
                    on("g1", head + 2),
                    probe(0, "1"),
                ],
                "",
            );
            assert_eq!(dist(r, 0, 0), target);
            assert_eq!(dist(r, 1, 0), d + 1. / 1024.);
        }
        c.finish()
    });
}

#[test]
fn selection_and_prior_coordinate_and_mask_edits() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let m = on("m1", 1);
        let select = ("select", r#""vertex",[4]"#.into());
        c.eval("pick", &[m.clone(), select.clone()], "");
        let selected = (
            "deform.ffd",
            edit("0.01", HANDLE)
                .1
                .replace("whole", "selection")
                .replace("world", "local"),
        );
        reject(
            c.eval(
                "cross",
                &[on("m2", 1), ("use", r#""s1""#.into()), selected.clone()],
                "",
            ),
            "stale_selection",
            2,
            "aborted",
        );
        reject(
            c.eval(
                "mask",
                &[
                    on("g1", 1),
                    ("select", r#""splat",[0]"#.into()),
                    ("delete", "".into()),
                    edit("0.02", POINT),
                ],
                "",
            ),
            "bad_args",
            4,
            "rolled_back",
        );
        let r = c.eval(
            "selection",
            &[
                m.clone(),
                select.clone(),
                selected,
                probe(1, "4,2"),
                ("select", r#""vertex","x>5mm""#.into()),
                ("assert", r#""fraction",">",0.6"#.into()),
            ],
            "",
        );
        let width = 0.4f32 as f64;
        assert_eq!(dist(r, 0, 0), (width - 0.01f32 as f64).hypot(0.5));
        assert_eq!(dist(r, 0, 1), width.hypot(0.25));
        c.eval(
            "published",
            &[on("m1", 2), ("select", r#""vertex","x>5mm""#.into())],
            "",
        );
        assert_eq!(
            c.call("inspect", r#"{"topic":"select","id":"s3"}"#)
                .object()
                .unwrap()["members"],
            parse("[1,3,4,5]")
        );
        let r = c.eval(
            "outside",
            &[
                on("m1", 2),
                ("move_x", "3".into()),
                on("m2", 1),
                on("m1", 2),
                edit("0.02", HANDLE),
            ],
            "",
        );
        assert_eq!(r.object().unwrap()["changed"], parse("6"));
        c.finish()
    });
}

#[test]
fn invalid_cage_conflicts_folds_and_late_failures_leave_state_intact() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let m = on("m1", 1);
        let pos = c.transcript.len();
        c.call("inspect", "{}");
        c.call("inspect", r#"{"topic":"history"}"#);
        let good = edit("0.01", HANDLE);
        for (i, args) in [
            good.1.replace("4,4,4", "3,4,4"),
            good.1.replace("4,4,4", "4,4,5"),
            good.1.replace("4,4,4", "4,4,4.5"),
            good.1.replace("-1,-1,-1", "1,0,0"),
            good.1.replace("0.01", "1e400"),
            good.1.replace("world", "invalid"),
            good.1.replace("geodesic", "unknown"),
            good.1.replace("[4]", "[-1]"),
            good.1.replace("[-1,-1,-1]", "[0,0]"),
        ]
        .into_iter()
        .enumerate()
        {
            reject(
                c.eval(
                    &format!("invalid{i}"),
                    &[m.clone(), ("deform.ffd", args)],
                    "",
                ),
                "bad_args",
                2,
                "aborted",
            );
        }
        let fold = edit("0.5", r#""euclidean",0.001,[4],[0]"#);
        let mut reflection = good.clone();
        let offsets = (0..64)
            .map(|i| format!("[{},0,0]", 2. - 4. * (i % 4) as f64 / 3.))
            .collect::<Vec<_>>()
            .join(",");
        reflection.1 = reflection
            .1
            .replace(&vec!["[0.01,0,0]"; 64].join(","), &offsets);
        for (i, (op, code)) in [
            (
                edit("0.01", r#""geodesic",1,[4],[4]"#),
                "constraint_conflict",
            ),
            (edit("0.01", r#""euclidean",1,[],[]"#), "empty_selection"),
            (edit("0.01", r#""euclidean",0,[4],[]"#), "invalid_radius"),
            (edit("0.01", r#""euclidean",2,[9],[]"#), "bad_args"),
            (edit("1e100", r#""euclidean",0.0001,[0],[]"#), "non_finite"),
            (fold, "constraint_conflict"),
            (reflection, "constraint_conflict"),
        ]
        .into_iter()
        .enumerate()
        {
            let failed = c.eval(
                &format!("fail{i}"),
                &[
                    on("g1", 1),
                    edit("-0.01", POINT),
                    m.clone(),
                    probe(0, "1"),
                    op,
                ],
                "",
            );
            reject(failed, code, 5, "rolled_back");
            assert!(!failed.object().unwrap().contains_key("measurements"));
            if code == "constraint_conflict" {
                assert!(failed.object().unwrap().contains_key("row"));
            }
        }
        reject(
            c.eval(
                "late",
                &[m.clone(), good, ("assert", r#""faces","==",0"#.into())],
                "",
            ),
            "assert_failed",
            3,
            "rolled_back",
        );
        c.call("inspect", "{}");
        assert_eq!(c.transcript.get(pos), c.transcript.last());
        c.call("inspect", r#"{"topic":"history"}"#);
        assert_eq!(c.transcript.get(pos + 1), c.transcript.last());
        assert_eq!(
            dist(c.eval("after", &[on("g1", 1), probe(0, "1")], ""), 0, 0),
            1. / 1024.
        );
        c.finish()
    });
}

#[test]
fn named_params_world_origin_shift_and_export() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fs::write(
            c.dir.join("far.obj"),
            "v 1000000 0 0\nv 1000001 0 0\nv 1000000 1 0\nf 1 2 3\n",
        )
        .unwrap();
        let load = ("load", r#""far.obj","mesh""#.to_string());
        let offsets = vec!["[0.125,0,0]"; 64].join(",");
        let cage = format!("[[4,4,4],[1000000,0,-1],[1000001,1,1],[{offsets}]]");
        let named = format!(
            r#""whole",{{"kind":"ffd","space":"world","cage":{cage},"mode":"euclidean","radius":1,"controls":[0],"fixed":[1,2]}}"#
        );
        let save =
            r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
        reject(
            c.eval(
                "bad",
                &[load.clone(), ("deform", named.replace("fixed", "bogus"))],
                "",
            ),
            "bad_args",
            2,
            "aborted",
        );
        let index = c.transcript.len();
        let r = c.eval("move", &[load.clone(), ("deform", named)], save);
        assert_eq!(
            r.object().unwrap()["output"].object().unwrap()["readback"].text(),
            Ok("passed")
        );
        let data = fs::read_to_string(c.dir.join("out.obj")).unwrap();
        let positions = data
            .lines()
            .filter_map(|line| line.strip_prefix("v "))
            .map(|xyz| {
                xyz.split_whitespace()
                    .map(|v| v.parse::<f64>().unwrap())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            positions,
            [
                [1000000.125, 0., 0.],
                [1000001., 0., 0.],
                [1000000., 1., 0.]
            ]
        );
        let args = format!(r#""whole","world",{cage},"euclidean",1,[0],[1,2]"#);
        c.eval("move", &[load, ("deform.ffd", args)], save);
        assert_eq!(c.transcript.last(), c.transcript.get(index));
        let r = c.eval(
            "local",
            &[
                on("m1", 2),
                (
                    "deform.ffd",
                    edit("0.125", r#""euclidean",1,[0],[1,2]"#)
                        .1
                        .replace("world", "local"),
                ),
                probe(0, "1"),
            ],
            "",
        );
        assert_eq!(dist(r, 0, 0), 0.75);
        (c.finish(), data)
    });
}

#[test]
fn new_splat_positions_feed_crop_and_soft_clip() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let bounds = "[-0.25,-1,-1],[-0.1,1,1]";
        for (i, clip) in [
            ("crop_world_box", bounds.to_string()),
            ("gs.soft_clip", format!("{bounds},1,0.000001")),
        ]
        .into_iter()
        .enumerate()
        {
            let r = c.eval(
                &format!("clip{i}"),
                &[
                    on(&format!("g{}", i + 1), 1),
                    edit("-0.2", POINT),
                    clip,
                    probe(0, "0"),
                ],
                "",
            );
            assert_eq!(dist(r, 0, 0), 0.);
            assert_eq!(r.object().unwrap()["changed"], parse("40"));
        }
        c.finish()
    });
}

#[test]
fn strict_stretch_thresholds() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let stretch = |s: f64| {
            let offsets = (0..64)
                .map(|i| format!("[0,0,{}]", (s - 1.) * (2. * (i / 16) as f64 / 3. - 1.)))
                .collect::<Vec<_>>()
                .join(",");
            (
                "deform.ffd",
                format!(
                    r#""whole","local",[[4,4,4],[-1,-1,-1],[1,1,1],[{offsets}]],"euclidean",1,[0,1,2,3,4,5],[]"#
                ),
            )
        };
        reject(
            c.eval("excess", &[on("m1", 1), stretch(11.)], ""),
            "constraint_conflict",
            2,
            "aborted",
        );
        let r = c.eval("warning", &[on("m1", 1), stretch(7.)], "");
        assert_eq!(
            r.object().unwrap()["measurements"].array().unwrap()[0]
                .object()
                .unwrap()["warning"]
                .text(),
            Ok("max_stretch_ratio")
        );
        c.finish()
    });
}

fn mesh_pair(bin: &str, pipe: bool, obj: &str) -> Client {
    let mut c = Client::new(bin, pipe);
    fs::write(c.dir.join("in.obj"), obj).unwrap();
    let load = ("load", r#""in.obj","mesh""#.into());
    assert_eq!(
        c.eval("load", &[load.clone(), load], "").object().unwrap()["ok"],
        Value::Bool(true)
    );
    c
}

fn world_edit(named: bool, scope: &str, cage: &str, controls: &str) -> Op {
    if named {
        (
            "deform",
            format!(
                r#""{scope}",{{"kind":"ffd","space":"world","cage":{cage},"mode":"euclidean","radius":0.1,"controls":{controls},"fixed":[]}}"#
            ),
        )
    } else {
        (
            "deform.ffd",
            format!(r#""{scope}","world",{cage},"euclidean",0.1,{controls},[]"#),
        )
    }
}

const HEALTH: &str = r#"{"topic":"mesh.health","id":"m1"}"#;
const STATE: [&str; 4] = [
    "{}",
    r#"{"topic":"history"}"#,
    HEALTH,
    r#"{"topic":"mesh.health","id":"m2"}"#,
];

fn reject_and_check(c: &mut Client, key: &str, steps: &[Op]) {
    let mut ops = vec![on("m2", 1), ("move_x", "0.25".into()), on("m1", 1)];
    ops.extend_from_slice(steps);
    check_conflict(c, key, &ops, "rolled_back");
}

fn check_conflict(c: &mut Client, key: &str, ops: &[Op], scene: &str) {
    let snapshot = c.transcript.len();
    for q in STATE {
        c.call("inspect", q);
    }
    let receipt = c.transcript.len();
    reject(
        c.eval(key, ops, ""),
        "constraint_conflict",
        ops.len(),
        scene,
    );
    c.eval(key, ops, "");
    assert_eq!(c.transcript.get(receipt), c.transcript.last());
    for (i, q) in STATE.into_iter().enumerate() {
        c.call("inspect", q);
        assert_eq!(c.transcript.get(snapshot + i), c.transcript.last());
    }
}

#[test]
fn thin_cage_rejects_negative_determinant() {
    for named in [false, true] {
        compare_routes(|bin, pipe| {
            let mut c = mesh_pair(bin, pipe, "v 0.5 0 0.5\nv 1 1 0.5\nv 0 1 0.5\nf 1 2 3\n");
            let deform = |h: f64, slope: f64| {
                let offsets = (0..64)
                    .map(|k| {
                        let y = (k / 4 % 4) as f64 * h / 3.;
                        let dy = if k % 4 == 0 { slope * y } else { 0.125 };
                        format!("[0,{dy:e},0]")
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                let cage = format!("[[4,4,4],[0,0,0],[1,{h:e},1],[{offsets}]]");
                world_edit(named, "whole", &cage, "[0]")
            };
            for (i, h) in [1., 1e-10, 1e-20, 1e-100, 1e-300].into_iter().enumerate() {
                reject_and_check(&mut c, &format!("fold{i}"), &[deform(h, -16.)]);
            }
            let r = c.eval("positive", &[on("m1", 1), deform(1e-300, -4.)], "");
            assert_eq!(r.object().unwrap()["changed"], parse("1"));
            c.finish()
        });
    }
}

#[test]
fn only_selected_rows_transport_the_face_normal() {
    for named in [false, true] {
        compare_routes(|bin, pipe| {
            let mut c = mesh_pair(
                bin,
                pipe,
                "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 -1 0\nf 1 2 3\nf 2 1 4\n",
            );
            let offsets = (0..64)
                .map(|k| {
                    let y = -1. + 2. * (k / 4 % 4) as f64 / 3.;
                    let z = -3. + 2. * (k / 16) as f64;
                    format!("[0.125,{},{}]", 0.25 - 2. * y, -2. * z)
                })
                .collect::<Vec<_>>()
                .join(",");
            let cage = format!("[[4,4,4],[-1,-1,-3],[1,1,3],[{offsets}]]");
            let deform = |controls| world_edit(named, "selection", &cage, controls);
            let clean = |c: &mut Client| {
                let health = c.call("inspect", HEALTH).object().unwrap();
                assert_eq!(health["self_intersection_pairs"], parse("[]"));
                assert_eq!(health["area_m2"], parse("1"));
            };
            clean(&mut c);
            // Moving only row 2 changes the first signed double area from +1 to -0.75.
            for (i, controls) in ["[2]", "[0,1,2,3]"].into_iter().enumerate() {
                reject_and_check(
                    &mut c,
                    &format!("flip{i}"),
                    &[("select", r#""vertex",[2]"#.into()), deform(controls)],
                );
            }
            let r = c.eval(
                "rotate",
                &[
                    on("m1", 1),
                    ("select", r#""vertex",[0,1,2,3]"#.into()),
                    deform("[0,1,2,3]"),
                ],
                "",
            );
            assert_eq!(r.object().unwrap()["changed"], parse("4"));
            clean(&mut c);
            c.finish()
        });
    }
}

#[test]
fn world_box_excludes_one_ulp_outside_rebased_obj() {
    let offsets = vec!["[0.125,0,0]"; 64].join(",");
    for named in [false, true] {
        for y in [0, 1_000_000] {
            compare_routes(|bin, pipe| {
                let mut c = mesh_pair(
                    bin,
                    pipe,
                    &format!("v 4 {y} 0\nv 1 {y} 0\nv 4 {} 0\nf 1 2 3\n", y + 1),
                );
                let deform = |lo, hi| {
                    let cage = format!(
                        "[[4,4,4],[{lo},{},-1],[{hi},{},1],[{offsets}]]",
                        y - 1,
                        y + 2
                    );
                    world_edit(named, "whole", &cage, "[1]")
                };
                let snapshot = c.transcript.len();
                for q in STATE {
                    c.call("inspect", q);
                }
                for (key, lo, hi) in [
                    ("lower", 1f64.next_up(), 5.),
                    ("upper", 0., 1f64.next_down()),
                ] {
                    let r = c.eval(key, &[on("m1", 1), deform(lo, hi)], "");
                    assert_eq!(*r, parse(r#"{"ok":true,"scene":"unchanged","changed":0}"#));
                }
                for (i, q) in STATE.into_iter().enumerate() {
                    c.call("inspect", q);
                    assert_eq!(c.transcript.get(snapshot + i), c.transcript.last());
                }
                for (id, lo, hi) in [("m1", 1., 5.), ("m2", 0., 1.)] {
                    let r = c.eval(id, &[on(id, 1), deform(lo, hi), probe(0, "1")], "");
                    assert_eq!(dist(r, 0, 0), 2.875);
                }
                c.finish()
            });
        }
    }
}

#[test]
fn cancelling_derivatives_abort_before_writes_and_roll_back_after_writes() {
    for named in [false, true] {
        compare_routes(|bin, pipe| {
            let mut c = mesh_pair(bin, pipe, "v 0.5 0 0.5\nv 1 1 0.5\nv 0 1 0.5\nf 1 2 3\n");
            let deform = |eps: f64, end: f64| {
                let h = 9. * 2f64.powi(-64);
                let d = [end, -2f64.powi(-61), -eps * 2f64.powi(-61), -end];
                let offsets = (0..64)
                    .map(|k| {
                        let y = if k / 4 % 4 == 1 { d[k % 4] } else { 0. };
                        format!("[0.125,{y:e},0]")
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                world_edit(
                    named,
                    "whole",
                    &format!("[[4,4,4],[0,0,0],[1,{h:e},1],[{offsets}]]"),
                    "[0]",
                )
            };
            for (i, eps) in [1., 2f64.powi(-10), 2f64.powi(-56), 0., -2f64.powi(-56)]
                .into_iter()
                .enumerate()
            {
                for end in [0., 1.] {
                    let step = deform(eps, end);
                    check_conflict(
                        &mut c,
                        &format!("abort{i}{end}"),
                        &[on("m1", 1), step.clone()],
                        "aborted",
                    );
                    reject_and_check(&mut c, &format!("batch{i}{end}"), &[step]);
                }
            }
            let r = c.eval("positive", &[on("m1", 1), deform(-0.5, 1.)], "");
            assert_eq!(r.object().unwrap()["changed"], parse("1"));
            c.finish()
        });
    }
}

#[test]
fn signed_face_alignment_is_independent_of_starting_corner() {
    for named in [false, true] {
        for tri in ["1 2 3", "2 3 1", "3 1 2"] {
            for s in [2f64.powi(-56), 0., -2f64.powi(-56)] {
                compare_routes(|bin, pipe| {
                    let mut c = mesh_pair(
                        bin,
                        pipe,
                        &format!("v 0 0 0\nv 0 {s:e} 1\nv 1 1 0\nf {tri}\n"),
                    );
                    let offsets = vec!["[0,-2,1]"; 64].join(",");
                    let cage = format!("[[4,4,4],[-1,-1,-1],[2,2,2],[{offsets}]]");
                    let op = world_edit(named, "selection", &cage, "[0,1,2]");
                    let ops = [on("m1", 1), ("select", r#""vertex",[2]"#.into()), op];
                    // The exact normal dot product is -s+s², even when 1+s rounds to 1.
                    if s >= 0. {
                        check_conflict(&mut c, "flip", &ops, "rolled_back");
                    } else {
                        let r = c.eval("positive", &ops, "");
                        assert_eq!(r.object().unwrap()["changed"], parse("1"));
                    }
                    c.finish()
                });
            }
        }
    }
}

#[test]
fn changed_faces_always_check_transported_normals() {
    let s = 2f64.powi(-20);
    for named in [false, true] {
        for tri in ["1 2 3", "2 3 1", "3 1 2"] {
            for thin in [false, true] {
                compare_routes(|bin, pipe| {
                    let (b, x, y) = if thin {
                        (3. * s, 2, 6.5 * s)
                    } else {
                        (0., 0, 2.)
                    };
                    let obj =
                        format!("v 0 0 0\nv 1 {b} 0\nv {x} {y} 0\nv 0 -1 0\nf {tri}\nf 2 1 4\n");
                    let mut c = mesh_pair(bin, pipe, &obj);
                    let deform = |dy: [f64; 4]| {
                        let offsets = (0..64)
                            .map(|k| format!("[0,{},{}]", dy[k / 4 % 4], 2 - 2 * (k as i32 / 16)))
                            .collect::<Vec<_>>()
                            .join(",");
                        let cage = format!("[[4,4,4],[-1,-1,-1],[2,2,2],[{offsets}]]");
                        world_edit(named, "whole", &cage, "[0,1,2,3]")
                    };
                    let clean = |c: &mut Client| {
                        let health = c.call("inspect", HEALTH).object().unwrap();
                        assert_eq!(health["self_intersection_pairs"], parse("[]"));
                        assert_eq!(health["degenerate_faces"], parse("0"));
                    };
                    clean(&mut c);
                    // Either the cubic folds the face or f32 rounding flips it after translation.
                    let op = if thin {
                        deform([-14., -16., -18., -20.])
                    } else {
                        deform([5., -3.75, 1., -1.])
                    };
                    check_conflict(&mut c, "single", &[on("m1", 1), op.clone()], "rolled_back");
                    reject_and_check(&mut c, "batch", &[op]);
                    // The same half-turn without the large translation must still commit.
                    let ops = [on("m1", 1), deform([2., 0., -2., -4.])];
                    let result = c.eval("rotate", &ops, "").object().unwrap();
                    assert_eq!(result["scene"].text().unwrap(), "committed");
                    assert_eq!(result["changed"], parse(if thin { "3" } else { "2" }));
                    clean(&mut c);
                    c.finish()
                });
            }
        }
    }
}
