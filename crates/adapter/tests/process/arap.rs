use super::{Client, Value, compare_routes, fs, parse, reject};
const ZERO: &str = r#""geodesic",4,[3],[0,1],[[0,0,0]],0"#;
const MOVE: &str = r#""geodesic","400cm",[3],[0,1],[["10mm",0,-0.0]],128"#;
fn start(bin: &str, pipe: bool) -> Client {
    let mut c = Client::new(bin, pipe);
    let core = c.call("inspect", "{}").object().unwrap();
    assert!(
        core["capabilities"]
            .array()
            .unwrap()
            .contains(&parse(r#""mesh.arap""#))
    );
    assert_eq!(
        c.call("inspect", r#"{"topic":"mesh.arap"}"#)
            .object()
            .unwrap()["reversible"],
        Value::Bool(true)
    );
    fs::write(
        c.dir.join("m.obj"),
        "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 1 1 0\nf 1 2 3\nf 2 4 3\n",
    )
    .unwrap();
    let m = ("load", r#""m.obj","mesh""#.into());
    assert_eq!(
        c.eval("load", &[m.clone(), m], "").object().unwrap()["ok"],
        Value::Bool(true)
    );
    c
}
fn report(v: &Value, i: usize) -> &super::json::Object {
    let o = v.object().unwrap();
    assert_eq!(o["ok"], Value::Bool(true), "{v:?}");
    o["measurements"].array().unwrap()[i].object().unwrap()["arap"]
        .object()
        .unwrap()
}
fn arap(args: &str) -> (&'static str, String) {
    ("mesh.arap", args.into())
}
fn on(rev: usize) -> (&'static str, String) {
    ("on", format!(r#""m1",{rev}"#))
}
#[test]
fn arap_drafts_keys_and_history() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let zero = c.eval("zero", &[on(1), arap(ZERO)], "");
        assert_eq!(zero.object().unwrap()["changed"], parse("0"));
        assert_eq!(report(zero, 0)["builds"], parse("1"));
        let ops = [on(1), arap(MOVE)];
        let index = c.transcript.len();
        let success = c.eval("edit", &ops, "");
        assert_eq!(report(success, 0)["cache_hit"], parse("true"));
        assert_eq!(success.object().unwrap()["changed"], parse("2"));
        c.pipe = !pipe;
        c.eval(
            "edit",
            &[on(1), arap(r#""geodesic",4,[3],[0,1],[[0.01,0,0]],128"#)],
            "",
        );
        assert_eq!(c.transcript.last(), c.transcript.get(index));
        c.pipe = pipe;
        c.receipt("edit");
        assert_eq!(c.transcript.last(), c.transcript.get(index));
        reject(
            c.eval("edit", &[on(1), arap(ZERO)], ""),
            "key_conflict",
            1,
            "aborted",
        );
        reject(c.eval("stale", &ops, ""), "stale_rev", 1, "aborted");
        for (action, rev) in [("undo", 1), ("redo", 2)] {
            let tx = c.call(
                "tx",
                &format!(r#"{{"key":"{action}","action":"{action}","head":"t{rev}"}}"#),
            );
            assert_eq!(tx.object().unwrap()["ok"], Value::Bool(true));
            let read = c.eval(
                &format!("after{rev}"),
                &[
                    on(rev + 2),
                    arap(ZERO),
                    ("weight.field", r#""euclidean",4,[3],[],[2]"#.into()),
                ],
                "",
            );
            assert_eq!(report(read, 0)["cache_hit"], parse("false"));
            let sample = read.object().unwrap()["measurements"].array().unwrap()[1]
                .object()
                .unwrap()["weight_field"]
                .object()
                .unwrap()["samples"]
                .array()
                .unwrap()[0]
                .object()
                .unwrap();
            let d = sample["distance_m"]
                .number()
                .unwrap()
                .parse::<f64>()
                .unwrap();
            if rev == 1 {
                assert_eq!(d, 1.);
            } else {
                assert!(d > 1. && d < 1.01);
            }
        }
        let draft = c.eval(
            "draft",
            &[
                on(4),
                arap(ZERO),
                ("move_x", "0.125".into()),
                ("on", r#""m2",1"#.into()),
                on(4),
                arap(MOVE),
                arap(ZERO),
            ],
            "",
        );
        assert_eq!(report(draft, 0)["cache_hit"], parse("true"));
        for i in [1, 2] {
            assert_eq!(report(draft, i)["cache_hit"], parse("false"));
        }
        assert_eq!(report(draft, 2)["builds"], parse("5"));
        assert_eq!(report(draft, 2)["invalidations"], parse("4"));
        c.finish()
    });
}

#[test]
fn arap_failure_rolls_back_prefix_and_does_not_publish_cache() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let before = c.transcript.len();
        c.call("inspect", "{}");
        c.call("inspect", r#"{"topic":"history"}"#);
        for (n, (args, code)) in [
            (r#""geodesic",4,[3],[0,1],[[0.1,0,0]],1"#, "not_converged"),
            (
                r#""geodesic",4,[3],[3],[[0.1,0,0]],10"#,
                "constraint_conflict",
            ),
            (r#""geodesic",4,[3],[],[[0.1,0,0]],10"#, "underconstrained"),
            (r#""euclidean",4,[3],[0,1,2],[[-2,0,0]],10"#, "fold"),
            (r#""euclidean",4,[4],[0,1],[[0.1,0,0]],10"#, "bad_args"),
        ]
        .into_iter()
        .enumerate()
        {
            let key = format!("bad{n}");
            let ops = [on(1), ("move_x", "0.125".into()), arap(MOVE), arap(args)];
            let index = c.transcript.len();
            let failed = c.eval(&key, &ops, "");
            reject(failed, code, 4, "rolled_back");
            assert!(!failed.object().unwrap().contains_key("measurements"));

            if n == 0 {
                assert_eq!(failed.object().unwrap()["iterations"], parse("1"));
            }
            c.eval(&key, &ops, "");
            assert_eq!(c.transcript.last(), c.transcript.get(index));
            c.call("inspect", "{}");
            assert_eq!(c.transcript.last(), c.transcript.get(before));
            c.call("inspect", r#"{"topic":"history"}"#);
            assert_eq!(c.transcript.last(), c.transcript.get(before + 1));
        }
        reject(
            c.eval(
                "guard",
                &[on(1), arap(MOVE), ("assert", r#""faces","==",1"#.into())],
                "",
            ),
            "assert_failed",
            3,
            "rolled_back",
        );
        for (n, arg) in [r#"["1kg",0,0]"#, "[1e400,0,0]", "[1,0]"]
            .iter()
            .enumerate()
        {
            let op = arap(&format!(r#""geodesic",4,[3],[0,1],[{arg}],20"#));
            reject(
                c.eval(&format!("decode{n}"), &[on(1), op], ""),
                "bad_args",
                2,
                "aborted",
            );
        }
        let good = c.eval("retry", &[on(1), arap(MOVE)], "");
        assert_eq!(report(good, 0)["builds"], parse("1"));
        assert_eq!(report(good, 0)["hits"], parse("0"));
        let mut fresh = start(bin, pipe);
        assert_eq!(fresh.eval("retry", &[on(1), arap(MOVE)], ""), good);
        fresh.finish();
        c.finish()
    });
}

#[test]
fn arap_tiny_nonzero_rejects_prefix_export_and_preserves_history() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let history = r#"{"topic":"history"}"#;
        let before = c.transcript.len();
        c.call("inspect", history);
        for (i, x) in [
            "1e-200",
            "-1e-160",
            "1e-162",
            "-2.2250738585072014e-308",
            "5e-324",
            "-5e-324",
        ]
        .into_iter()
        .enumerate()
        {
            let key = format!("tiny{i}");
            let args = format!(r#""geodesic",4,[2,3],[0,1],[[0,-0.0,0],[-0.0,{x},5e-324]],0"#);
            let ops = [on(1), ("move_x", "1".into()), arap(&args)];
            let child = format!(
                r#","output":{{"key":"export{i}","kind":"export","q":{{"path":"post.obj","verify":"mesh-v1"}}}}"#
            );
            let index = c.transcript.len();
            let failed = c.eval(&key, &ops, &child);
            reject(failed, "not_converged", 3, "rolled_back");
            let obj = failed.object().unwrap();
            assert_eq!(obj["iterations"], parse("0"));
            assert!(
                obj["residual_m"].number().unwrap().parse::<f64>().unwrap()
                    >= x.parse::<f64>().unwrap().abs()
            );
            c.eval(&key, &ops, &child);
            assert_eq!(c.transcript.last(), c.transcript.get(index));
            c.call("inspect", history);
            assert_eq!(c.transcript.last(), c.transcript.get(before));
            c.files(&["m.obj"]);
        }
        let zero = c.eval(
            "zero",
            &[
                on(1),
                arap(r#""geodesic",4,[2,3],[0,1],[[0,-0.0,0],[-0.0,0,0]],0"#),
            ],
            "",
        );
        assert_eq!(report(zero, 0)["builds"], parse("1"));
        assert_eq!(zero.object().unwrap()["changed"], parse("0"));
        c.finish()
    });
}

#[test]
fn arap_identical_objects_rebuild_and_same_object_target_hits() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        for (i, (m, counts)) in [
            (1, [1, 0, 0]),
            (2, [2, 0, 1]),
            (1, [3, 0, 2]),
            (1, [3, 1, 2]),
        ]
        .into_iter()
        .enumerate()
        {
            let ops = [
                ("on", format!(r#""m{m}",1"#)),
                arap(if i == 3 { MOVE } else { ZERO }),
            ];
            let value = report(c.eval(&format!("key{i}"), &ops, ""), 0);
            assert_eq!(value["cache_hit"], Value::Bool(i == 3));
            for (name, n) in ["builds", "hits", "invalidations"].into_iter().zip(counts) {
                assert_eq!(value[name], parse(&n.to_string()));
            }
        }
        c.finish()
    });
}

#[test]
fn arap_uv_seam_keeps_opposite_transition_exactly_still() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let obj = "v 0 0 0\nv 1 0 0\nv 2 0 0\nv 0 1 0\nv 1 1 0\nv 2 1 0\nvt 0 0\nvt 1 0\nvt 0 1\nvt 1 1\nf 1/1 2/2 4/3\nf 2/2 5/4 4/3\nf 2/1 3/2 5/3\nf 3/2 6/4 5/3\n";
        fs::write(c.dir.join("uv.obj"), obj).unwrap();
        let value=c.eval("drag",&[("load",r#""uv.obj","mesh""#.into()),arap(r#""geodesic",3,[0,5],[],[[0,0.01,0],[0,0,0]],512"#)],r#","output":{"key":"publish","kind":"export","q":{"path":"post.obj","verify":"mesh-v1"}}"#);
        assert_eq!(report(value, 0)["free"], parse("2"));
        assert_eq!(value.object().unwrap()["changed"], parse("2"));
        let output = fs::read_to_string(c.dir.join("post.obj")).unwrap();
        let vertices = output
            .lines()
            .filter_map(|line| line.strip_prefix("v "))
            .map(|s| {
                s.split_whitespace()
                    .map(|v| v.parse::<f64>().unwrap())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(vertices[0], [0., 0.01f32 as f64, 0.]);
        assert_ne!(vertices[3], [0., 1., 0.]);
        assert_eq!(vertices[1], [1., 0., 0.]);
        assert_eq!(vertices[4], [1., 1., 0.]);
        assert_eq!(vertices[2], [2., 0., 0.]);
        assert_eq!(vertices[5], [2., 1., 0.]);
        (c.finish(), output)
    });
}
