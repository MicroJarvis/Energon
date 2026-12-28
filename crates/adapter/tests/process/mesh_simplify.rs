use super::{Client, Value, compare_routes, fs, parse, reject};

fn error(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}

fn compare_simplify<T: std::fmt::Debug + PartialEq>(run: impl Fn(&str, bool) -> Result<T, String>) {
    compare_routes(|bin, pipe| {
        let result = run(bin, pipe);
        assert!(result.is_ok(), "{bin} pipe={pipe} {result:?}");
        result
    });
}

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
    compare_simplify(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fs::write(c.dir.join("in.obj"), input()).map_err(error)?;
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
            .map_err(error)?;
        assert_eq!(noop["scene"].text().map_err(error)?, "unchanged");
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
        let info = c.transcript[fail + 1].object().map_err(error)?;
        assert_eq!(info["maps"], parse("[]"));
        assert_eq!(
            info["simplifications"],
            c.transcript[fail].object().map_err(error)?["simplifications"]
        );
        let diag = info["simplifications"].array().map_err(error)?[0]
            .object()
            .map_err(error)?;
        assert_eq!(
            diag["locked_edges"].object().map_err(error)?["boundary"],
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
        assert_eq!(
            *c.transcript.last().ok_or("missing response")?,
            c.transcript[original]
        );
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
        let r = receipt.object().map_err(error)?;
        assert_eq!(r["scene"].text().map_err(error)?, "committed");
        assert_eq!(
            r["output"].object().map_err(error)?["readback"]
                .text()
                .map_err(error)?,
            "passed"
        );
        c.eval("reduce", &ops, child);
        assert_eq!(c.transcript[index], c.transcript[index + 1]);
        let diag = c
            .call("inspect", r#"{"topic":"mesh.simplify","id":"reduce"}"#)
            .object()
            .map_err(error)?;
        let map = diag["maps"].array().map_err(error)?[0]
            .object()
            .map_err(error)?;
        assert_eq!(map["merged"].array().map_err(error)?.len(), 4);
        assert_eq!(map["removed_faces"].array().map_err(error)?.len(), 8);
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
            assert_eq!(r.object().map_err(error)?["ok"], Value::Bool(true));
        }
        let bytes = fs::read(c.dir.join("out.obj")).map_err(error)?;
        Ok((c.finish(), bytes))
    });
}

#[test]
fn selection_uses_moved_draft_and_active_population_across_routes() {
    compare_simplify(|bin, pipe| {
        let mut transcript = Vec::new();
        let mut outputs = Vec::new();
        for split in [false, true] {
            let mut c = Client::new(bin, pipe);
            fs::write(c.dir.join("in.obj"), input()).map_err(error)?;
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
            assert_eq!(
                c.transcript[original],
                *c.transcript.last().ok_or("missing response")?
            );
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
            let r = c.eval("reduce", &steps, child).object().map_err(error)?;
            assert_eq!(r["ok"], Value::Bool(true), "{r:?}");
            assert_eq!(r["changed"], parse(if split { "3" } else { "52" }));
            let d = c
                .call("inspect", r#"{"topic":"mesh.simplify","id":"reduce"}"#)
                .object()
                .map_err(error)?;
            let map = d["maps"].array().map_err(error)?[0]
                .object()
                .map_err(error)?;
            for pair in map["merged"].array().map_err(error)? {
                for v in pair.array().map_err(error)? {
                    let Value::Number(v) = v else {
                        return Err("expected numeric row".into());
                    };
                    assert!(v.parse::<u32>().map_err(error)? % 7 < 3);
                }
            }
            for f in map["removed_faces"].array().map_err(error)? {
                let Value::Number(f) = f else {
                    return Err("expected numeric row".into());
                };
                assert!(f.parse::<u32>().map_err(error)? / 2 % 6 < 3);
            }
            outputs.push(fs::read(c.dir.join("out.obj")).map_err(error)?);
            transcript.extend(c.finish());
        }
        assert_eq!(outputs[0], outputs[1]);
        Ok((transcript, outputs.remove(0)))
    });
}

fn selection_grid(bin: &str, pipe: bool) -> Result<Client, String> {
    let mut c = Client::new(bin, pipe);
    let mut obj = String::new();
    for i in 0..16 {
        obj.push_str(&format!("v {} {} 0\n", i % 4, i / 4));
    }
    for i in 1..=11 {
        if i % 4 != 0 {
            obj.push_str(&format!(
                "f {i} {} {}\nf {i} {} {}\n",
                i + 1,
                i + 5,
                i + 5,
                i + 4
            ));
        }
    }
    fs::write(c.dir.join("in.obj"), obj).map_err(error)?;
    c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
    let r = c
        .eval(
            "preview",
            &[
                ("on", r#""m1",1"#.into()),
                ("select", r#""vertex","x<3m""#.into()),
            ],
            "",
        )
        .object()
        .map_err(error)?;
    assert_eq!(r["n"], parse("12"));
    assert_eq!(r["active"], parse("16"));
    assert_eq!(r["sel"], parse(r#""s1""#));
    let s = c
        .call("inspect", r#"{"topic":"select","id":"s1"}"#)
        .object()
        .map_err(error)?;
    assert_eq!(s["members"], parse("[0,1,2,4,5,6,8,9,10,12,13,14]"));
    Ok(c)
}

#[test]
fn ambiguous_draft_rebind_rolls_back_before_fraction_and_use_stays_strict() {
    compare_simplify(|bin, pipe| {
        let mut c = selection_grid(bin, pipe)?;
        let on = ("on", r#""m1",1"#.into());
        let cut = ("mesh.simplify", "16".into());
        let guard = ("assert", r#""fraction",">",0.77"#.into());
        let use_s1 = ("use", r#""s1""#.into());
        let child =
            r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
        let initial = c.transcript.len();
        c.call("inspect", "{}");
        reject(
            c.eval(
                "ambiguous",
                &[
                    on.clone(),
                    cut.clone(),
                    ("rebind", r#""s1""#.into()),
                    guard.clone(),
                ],
                child,
            ),
            "ambiguous_mapping",
            3,
            "rolled_back",
        );
        reject(
            c.call("inspect", r#"{"topic":"mesh.simplify","id":"ambiguous"}"#),
            "bad_args",
            1,
            "aborted",
        );
        for (key, write) in [
            ("old_topology", cut.clone()),
            ("old_data", ("move_x", "100".into())),
        ] {
            reject(
                c.eval(key, &[on.clone(), write, use_s1.clone(), guard.clone()], ""),
                "stale_selection",
                3,
                "aborted",
            );
        }
        let fresh = ("select", r#""vertex","x<3m""#.into());
        reject(
            c.eval(
                "fresh_guard",
                &[on.clone(), cut.clone(), fresh.clone(), guard],
                "",
            ),
            "assert_failed",
            4,
            "rolled_back",
        );
        c.call("inspect", "{}");
        assert_eq!(
            c.transcript[initial],
            *c.transcript.last().ok_or("missing response")?
        );
        c.files(&["in.obj"]);
        let ok = c
            .eval(
                "valid",
                &[
                    on.clone(),
                    use_s1,
                    ("assert", r#""fraction","==",0.75"#.into()),
                    ("assert", r#""faces","==",18"#.into()),
                ],
                "",
            )
            .object()
            .map_err(error)?;
        assert_eq!(ok["ok"], Value::Bool(true));
        let r = c
            .eval(
                "fresh",
                &[
                    on,
                    cut,
                    fresh,
                    ("assert", r#""fraction",">",0.73"#.into()),
                    ("assert", r#""fraction","<",0.74"#.into()),
                ],
                child,
            )
            .object()
            .map_err(error)?;
        assert_eq!(r["scene"].text().map_err(error)?, "committed");
        let d = c
            .call("inspect", r#"{"topic":"mesh.simplify","id":"fresh"}"#)
            .object()
            .map_err(error)?;
        assert_eq!(
            d["maps"],
            parse(r#"[{"step":2,"removed_faces":[3,8],"merged":[[6,5]]}]"#)
        );
        reject(
            c.eval(
                "split",
                &[("on", r#""m1",2"#.into()), ("rebind", r#""s1""#.into())],
                "",
            ),
            "ambiguous_mapping",
            2,
            "aborted",
        );
        let bytes = fs::read(c.dir.join("out.obj")).map_err(error)?;
        Ok((c.finish(), bytes))
    });
}

#[test]
fn moved_draft_rebind_keeps_ids_and_matches_split_reduction() {
    compare_simplify(|bin, pipe| {
        let mut transcript = Vec::new();
        let mut outputs = Vec::new();
        for split in [false, true] {
            let mut c = selection_grid(bin, pipe)?;
            let mut steps = vec![("on", r#""m1",1"#.into()), ("move_x", "100".into())];
            if split {
                c.eval("move", &steps, "");
                steps = vec![("on", r#""m1",2"#.into())];
            }
            steps.extend([("rebind", r#""s1""#.into()), ("mesh.simplify", "16".into())]);
            let child = r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
            let r = c.eval("reduce", &steps, child).object().map_err(error)?;
            assert_eq!(r["scene"].text().map_err(error)?, "committed");
            assert_eq!(r["changed"], parse(if split { "1" } else { "17" }));
            assert_eq!(
                r["output"].object().map_err(error)?["readback"]
                    .text()
                    .map_err(error)?,
                "passed"
            );
            let d = c
                .call("inspect", r#"{"topic":"mesh.simplify","id":"reduce"}"#)
                .object()
                .map_err(error)?;
            let map = d["maps"].array().map_err(error)?[0]
                .object()
                .map_err(error)?;
            assert_eq!(map["merged"], parse("[[9,5]]"));
            assert_eq!(map["removed_faces"], parse("[6,9]"));
            let obj = fs::read_to_string(c.dir.join("out.obj")).map_err(error)?;
            assert_eq!(obj.lines().filter(|l| l.starts_with("f ")).count(), 16);
            let xs: Vec<f32> = obj
                .lines()
                .filter_map(|l| l.strip_prefix("v "))
                .map(|l| {
                    l.split_whitespace()
                        .next()
                        .ok_or("missing x coordinate".to_owned())?
                        .parse()
                        .map_err(error)
                })
                .collect::<Result<_, String>>()?;
            assert_eq!(xs.len(), 15);
            assert!(xs.iter().all(|x| (100.0..=103.0).contains(x)));
            outputs.push(obj);
            transcript.extend(c.finish());
        }
        assert_eq!(outputs[0], outputs[1]);
        Ok((transcript, outputs.remove(0)))
    });
}

#[test]
fn simplify_invalidates_entry_and_translation_deviation_proofs() {
    compare_simplify(|bin, pipe| {
        let mut c = selection_grid(bin, pipe)?;
        let on = ("on", r#""m1",1"#.into());
        let cut = ("mesh.simplify", "16".into());
        let shift = ("move_x", "1".into());
        let guard = |limit| ("assert", format!(r#""deviation_max","<=",{limit}"#));
        for (key, steps, scene) in [
            ("before", vec![on.clone(), guard(0), cut.clone()], "aborted"),
            (
                "after",
                vec![on.clone(), cut.clone(), guard(0)],
                "rolled_back",
            ),
            (
                "translated_before",
                vec![on.clone(), shift.clone(), guard(1), cut.clone()],
                "rolled_back",
            ),
            (
                "translated_after",
                vec![on.clone(), shift, cut, guard(1)],
                "rolled_back",
            ),
        ] {
            reject(c.eval(key, &steps, ""), "indeterminate", steps.len(), scene);
        }
        let unchanged = c.eval(
            "verify",
            &[on, ("assert", r#""faces","==",18"#.into()), guard(0)],
            "",
        );
        assert_eq!(unchanged.object().map_err(error)?["ok"], Value::Bool(true));
        Ok(c.finish())
    });
}
