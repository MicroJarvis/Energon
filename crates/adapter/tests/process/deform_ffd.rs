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
