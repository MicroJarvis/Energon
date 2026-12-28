use super::{Client, Value, compare_routes, fs, parse, reject};

fn input() -> String {
    let mut obj = String::from("vn 0 0 1\n");
    for y in 0..7 {
        for x in 0..7 {
            obj.push_str(&format!("v {x} {y} 0\nvt {x} {y}\n"));
        }
    }
    for y in 0..6 {
        for x in 0..6 {
            let a = 1 + y * 7 + x;
            for [i, j, k] in [[a, a + 1, a + 8], [a, a + 8, a + 7]] {
                obj.push_str(&format!("f {i}/{i}/1 {j}/{j}/1 {k}/{k}/1\n"));
            }
        }
    }
    obj
}

#[test]
fn simplify_transaction_selection_conflict_and_roundtrip() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fs::write(c.dir.join("in.obj"), input()).unwrap();
        c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
        let on = ("on", r#""m1",1"#.into());
        let cut = ("mesh.simplify", "64".into());
        let original = c.transcript.len();
        c.call("inspect", "{}");
        let noop = c
            .eval(
                "same",
                &[
                    on.clone(),
                    ("mesh.simplify", "72".into()),
                    ("assert", r#""changed","==",0"#.into()),
                ],
                "",
            )
            .object()
            .unwrap();
        assert_eq!(noop["scene"].text().unwrap(), "unchanged");
        assert_eq!(noop["changed"], parse("0"));
        reject(
            c.eval(
                "empty",
                &[
                    on.clone(),
                    ("select", r#""face","row<0""#.into()),
                    cut.clone(),
                ],
                "",
            ),
            "empty_selection",
            3,
            "aborted",
        );
        let fail = c.transcript.len();
        c.eval("conflict", &[on.clone(), ("mesh.simplify", "2".into())], "");
        reject(&c.transcript[fail], "target_conflict", 2, "aborted");
        c.call("inspect", r#"{"topic":"mesh.simplify","id":"conflict"}"#);
        let info = c.transcript[fail + 1].object().unwrap();
        assert_eq!(info["maps"], parse("[]"));
        assert_eq!(
            info["simplifications"],
            c.transcript[fail].object().unwrap()["simplifications"]
        );
        let diag = info["simplifications"].array().unwrap()[0]
            .object()
            .unwrap();
        assert_eq!(
            diag["locked_edges"].object().unwrap()["boundary"],
            parse("24")
        );
        assert_eq!(diag["conflict"], Value::Bool(true));
        assert_ne!(diag["reachable_faces"], parse("2"));
        reject(
            c.eval(
                "rollback",
                &[
                    on.clone(),
                    cut.clone(),
                    ("assert", r#""faces","==",72"#.into()),
                ],
                "",
            ),
            "assert_failed",
            3,
            "rolled_back",
        );
        reject(
            c.call("inspect", r#"{"topic":"mesh.simplify","id":"rollback"}"#),
            "bad_args",
            1,
            "aborted",
        );
        reject(
            c.eval(
                "second",
                &[on.clone(), cut.clone(), ("mesh.simplify", "2".into())],
                "",
            ),
            "target_conflict",
            3,
            "rolled_back",
        );
        c.call("inspect", "{}");
        assert_eq!(*c.transcript.last().unwrap(), c.transcript[original]);
        let ops = [
            on,
            ("select", r#""face","row<36""#.into()),
            ("assert", r#""fraction","==",0.5"#.into()),
            cut,
            ("assert", r#""faces","==",64"#.into()),
            ("assert", r#""vertices","==",45"#.into()),
            ("assert", r#""changed","==",4"#.into()),
        ];
        let child =
            r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
        let index = c.transcript.len();
        let receipt = c.eval("reduce", &ops, child);
        let r = receipt.object().unwrap();
        assert_eq!(r["scene"].text().unwrap(), "committed");
        assert_eq!(
            r["output"].object().unwrap()["readback"].text().unwrap(),
            "passed"
        );
        c.eval("reduce", &ops, child);
        assert_eq!(c.transcript[index], c.transcript[index + 1]);
        let diag = c
            .call("inspect", r#"{"topic":"mesh.simplify","id":"reduce"}"#)
            .object()
            .unwrap();
        let map = diag["maps"].array().unwrap()[0].object().unwrap();
        assert_eq!(map["merged"].array().unwrap().len(), 4);
        assert_eq!(map["removed_faces"].array().unwrap().len(), 8);
        for (key, action, head, rev, faces) in
            [("undo", "undo", "t1", 3, 72), ("redo", "redo", "t2", 4, 64)]
        {
            c.call(
                "tx",
                &format!(r#"{{"key":"{key}","action":"{action}","head":"{head}"}}"#),
            );
            let r = c.eval(
                &format!("check{rev}"),
                &[
                    ("on", format!(r#""m1",{rev}"#)),
                    ("assert", format!(r#""faces","==",{faces}"#)),
                ],
                "",
            );
            assert_eq!(r.object().unwrap()["ok"], Value::Bool(true));
        }
        let bytes = fs::read(c.dir.join("out.obj")).unwrap();
        (c.finish(), bytes)
    });
}

#[test]
fn selection_uses_moved_draft_and_active_population_across_routes() {
    compare_routes(|bin, pipe| {
        let mut transcript = Vec::new();
        let mut outputs = Vec::new();
        for split in [false, true] {
            let mut c = Client::new(bin, pipe);
            fs::write(c.dir.join("in.obj"), input()).unwrap();
            c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
            let on = ("on", r#""m1",1"#.into());
            let translate = ("move_x", "100".into());
            let cut = ("mesh.simplify", "66".into());
            let prefix = if split {
                c.eval("move", &[on.clone(), translate.clone()], "");
                vec![("on", r#""m1",2"#.into())]
            } else {
                vec![on, translate]
            };
            let original = c.transcript.len();
            c.call("inspect", "{}");
            let mut steps = prefix.clone();
            steps.extend([("select", r#""vertex","x<10m""#.into()), cut.clone()]);
            let child = r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
            reject(
                c.eval("empty", &steps, child),
                "empty_selection",
                steps.len(),
                if split { "aborted" } else { "rolled_back" },
            );
            c.call("inspect", "{}");
            assert_eq!(c.transcript[original], *c.transcript.last().unwrap());
            c.files(&["in.obj"]);
            let mut steps = prefix;
            steps.extend([
                ("select", r#""vertex","x<104m""#.into()),
                ("assert", r#""fraction","<",0.58"#.into()),
                ("assert", r#""fraction",">",0.57"#.into()),
                cut,
                ("select", r#""face","row<72""#.into()),
                ("assert", r#""fraction","==",1"#.into()),
                ("select", r#""vertex","x<110m""#.into()),
                ("assert", r#""fraction","==",1"#.into()),
            ]);
            let r = c.eval("reduce", &steps, child).object().unwrap();
            assert_eq!(r["ok"], Value::Bool(true), "{r:?}");
            assert_eq!(r["changed"], parse(if split { "3" } else { "52" }));
            let d = c
                .call("inspect", r#"{"topic":"mesh.simplify","id":"reduce"}"#)
                .object()
                .unwrap();
            let map = d["maps"].array().unwrap()[0].object().unwrap();
            for pair in map["merged"].array().unwrap() {
                for v in pair.array().unwrap() {
                    let Value::Number(v) = v else { panic!() };
                    assert!(v.parse::<u32>().unwrap() % 7 < 3);
                }
            }
            for f in map["removed_faces"].array().unwrap() {
                let Value::Number(f) = f else { panic!() };
                assert!(f.parse::<u32>().unwrap() / 2 % 6 < 3);
            }
            outputs.push(fs::read(c.dir.join("out.obj")).unwrap());
            transcript.extend(c.finish());
        }
        assert_eq!(outputs[0], outputs[1]);
        (transcript, outputs.remove(0))
    });
}
