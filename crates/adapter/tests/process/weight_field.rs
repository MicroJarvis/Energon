use super::{Client, Value, compare_routes, fixture, fs, parse, reject};

fn read(report: &Value, index: usize) -> &super::json::Object {
    let obj = report.object().unwrap();
    assert_eq!(obj["ok"], Value::Bool(true), "{report:?}");
    let entry = &obj["measurements"].array().unwrap()[index];
    entry.object().unwrap()["weight_field"].object().unwrap()
}

fn distance(report: &Value, index: usize) -> f64 {
    let probes = read(report, index)["samples"].array().unwrap();
    probes[0].object().unwrap()["distance_m"]
        .number()
        .unwrap()
        .parse()
        .unwrap()
}

fn start(bin: &str, pipe: bool) -> Client {
    let mut c = Client::new(bin, pipe);
    let core = c.call("inspect", "{}").object().unwrap();
    assert!(
        core["capabilities"]
            .array()
            .unwrap()
            .contains(&parse(r#""weight.field""#))
    );
    assert_eq!(
        c.call("inspect", r#"{"topic":"weight.field"}"#)
            .object()
            .unwrap()["ok"],
        Value::Bool(true)
    );
    fixture(&c.dir.join("s.ply"));
    fs::write(
        c.dir.join("m.obj"),
        "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 1 1 0\nf 1 2 3\nf 2 4 3\n",
    )
    .unwrap();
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

#[test]
fn weights_rollback_conflicts_bad_rows_unknown_modes_and_stale_pins() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let before = c.transcript.len();
        c.call("inspect", "{}");
        let m = ("on", r#""m1",1"#.into());
        let move_x = ("move_x", "1".into());
        for (i, (args, code)) in [
            (r#""euclidean",2,[0],[0],[]"#, "constraint_conflict"),
            (r#""geodesic",1,[],[0],[]"#, "empty_selection"),
            (r#""geodesic",-1,[0],[],[]"#, "invalid_radius"),
            (r#""euclidean",0,[0],[],[]"#, "invalid_radius"),
            (r#""euclidean",2,[0],[4],[]"#, "bad_args"),
            (r#""geodesic",2,[0],[],[5]"#, "bad_args"),
        ]
        .into_iter()
        .enumerate()
        {
            let failed = c.eval(
                &format!("fail{i}"),
                &[m.clone(), move_x.clone(), ("weight.field", args.into())],
                "",
            );
            reject(failed, code, 3, "rolled_back");
            if i == 0 {
                assert_eq!(failed.object().unwrap()["row"], parse("0"));
            }
            assert!(!failed.object().unwrap().contains_key("measurements"));
        }
        for (i, bad) in [
            r#""unknown",1,[0],[],[]"#,
            r#""geodesic",1e400,[0],[],[]"#,
            r#""geodesic",1,[-1],[],[]"#,
            r#""geodesic",1,[1.5],[],[]"#,
        ]
        .into_iter()
        .enumerate()
        {
            reject(
                c.eval(
                    &format!("bad{i}"),
                    &[m.clone(), ("weight.field", bad.into())],
                    "",
                ),
                "bad_args",
                2,
                "aborted",
            );
        }
        let probe = ("weight.field", r#""geodesic",1,[0],[],[]"#.into());
        for (i, pin) in [r#""m1",2"#, r#""g9",1"#].into_iter().enumerate() {
            reject(
                c.eval(&format!("pin{i}"), &[("on", pin.into()), probe.clone()], ""),
                "stale_rev",
                1,
                "aborted",
            );
        }
        reject(
            c.eval("unbound", &[("on", r#""g1",1"#.into()), probe], ""),
            "missing_binding",
            2,
            "aborted",
        );
        c.call("inspect", "{}");
        assert_eq!(c.transcript.get(before), c.transcript.last());
        c.finish()
    });
}

#[test]
fn weights_follow_each_draft_masks_history_and_keys() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let m = ("on", r#""m1",1"#.into());
        let graph = (
            "weight.field",
            r#""geodesic","400cm",[0],[3],[1,0,3]"#.into(),
        );
        let e = ("weight.field", r#""euclidean",4,[0],[3],[1]"#.into());
        let initial = c.eval("probe", &[m.clone(), graph.clone()], "");
        let field = read(initial, 0);
        assert_eq!(field["transition"], parse("2"));
        let p = field["samples"].array().unwrap();
        assert_eq!(p[0].object().unwrap()["w"], parse("0.11865234375"));
        assert_eq!(p[1].object().unwrap()["w"], parse("1.0"));
        assert_eq!(p[2].object().unwrap()["gradient"], parse("[0.0,0.0,0.0]"));
        assert_eq!(
            initial.object().unwrap()["scene"].text().unwrap(),
            "unchanged"
        );
        let g = ("on", r#""g1",1"#.into());
        let delete = [
            g.clone(),
            ("select", r#""splat",[7]"#.into()),
            ("delete", "".into()),
        ];
        let mut invalid = delete.to_vec();
        invalid.push(("weight.field", r#""euclidean",1,[7],[],[]"#.into()));
        reject(
            c.eval("deleted", &invalid, ""),
            "bad_args",
            4,
            "rolled_back",
        );
        let mut ops = delete.to_vec();
        ops.extend([
            m.clone(),
            ("select", r#""vertex",[1]"#.into()),
            ("move_x", r#""selection",0.25"#.into()),
            ("on", r#""m2",1"#.into()),
            graph.clone(),
            g.clone(),
            e.clone(),
            ("on", r#""g2",1"#.into()),
            e.clone(),
            m.clone(),
            graph.clone(),
            e.clone(),
        ]);
        let pos = c.transcript.len();
        let result = c.eval("edit", &ops, "");
        assert_eq!(distance(result, 0), 1.);
        for (i, count) in [(1, 39), (2, 40)] {
            let details = read(result, i);
            let n: usize = ["control", "transition", "fixed"]
                .map(|k| details[k].number().unwrap().parse::<usize>().unwrap())
                .into_iter()
                .sum();
            assert_eq!(n, count);
            assert_eq!(distance(result, i), 1. / 1024.);
        }
        assert_eq!(distance(result, 3), 1.25);
        assert_eq!(distance(result, 4), 1.25);
        assert_eq!(
            result.object().unwrap()["revisions"],
            parse(r#"{"g1":2,"m1":2}"#)
        );
        c.eval("edit", &ops, "");
        assert_eq!(c.transcript.last(), c.transcript.get(pos));
        c.receipt("edit");
        assert_eq!(c.transcript.last(), c.transcript.get(pos));
        reject(
            c.eval("edit", &[m, graph.clone()], ""),
            "key_conflict",
            1,
            "aborted",
        );
        for (action, head, expected) in [("undo", 1, 1.), ("redo", 2, 1.25)] {
            c.call(
                "tx",
                &format!(r#"{{"key":"{action}","action":"{action}","head":"t{head}"}}"#),
            );
            let r = c.eval(
                &format!("read{head}"),
                &[("on", format!(r#""m1",{}"#, head + 2)), graph.clone()],
                "",
            );
            assert_eq!(distance(r, 0), expected);
            assert_eq!(read(r, 0)["scene_rev"], parse(&(head + 1).to_string()));
        }
        c.finish()
    });
}
