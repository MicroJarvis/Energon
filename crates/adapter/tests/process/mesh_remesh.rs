use super::{Client, Value, compare_routes, fs, parse, reject};

const INPUT: &str = "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv 2 0 0\nf 1 2 3\nf 1 3 4\nf 3 2 5\n";

fn field<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    v.object().ok()?.get(name)
}

#[test]
fn mesh_remesh_local_history_and_rejection() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        assert!(fs::write(c.dir.join("in.obj"), INPUT).is_ok());
        c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
        let on = ("on", r#""m1",1"#.into());
        let select = ("select", r#""vertex","x<=1m""#.into());
        let edit = ("mesh.remesh", r#""80cm""#.into());
        reject(
            c.eval("unscoped", &[on.clone(), edit.clone()], ""),
            "bad_args",
            2,
            "aborted",
        );
        reject(
            c.eval(
                "none",
                &[
                    on.clone(),
                    ("select", r#""vertex","x>10m""#.into()),
                    edit.clone(),
                ],
                "",
            ),
            "empty_selection",
            3,
            "aborted",
        );
        reject(
            c.eval(
                "incomplete",
                &[
                    on.clone(),
                    ("select", r#""vertex","x==0m""#.into()),
                    edit.clone(),
                ],
                "",
            ),
            "empty_selection",
            3,
            "aborted",
        );
        for (i, length) in ["0", "-1", "1e-90", "1e200", r#""1kmx""#]
            .into_iter()
            .enumerate()
        {
            reject(
                c.eval(
                    &format!("bad{i}"),
                    &[on.clone(), select.clone(), ("mesh.remesh", length.into())],
                    "",
                ),
                "bad_args",
                3,
                "aborted",
            );
        }
        let before = c.transcript.len();
        c.call("inspect", "{}");
        reject(
            c.eval(
                "fail",
                &[
                    on.clone(),
                    select.clone(),
                    edit.clone(),
                    ("assert", r#""faces","==",3"#.into()),
                ],
                "",
            ),
            "assert_failed",
            4,
            "rolled_back",
        );
        c.call("inspect", "{}");
        assert_eq!(c.transcript.last(), c.transcript.get(before));
        reject(
            c.call("inspect", r#"{"topic":"mesh.remesh","id":"fail"}"#),
            "bad_args",
            1,
            "aborted",
        );
        c.eval("choose", &[on.clone(), select.clone()], "");
        let use_sel = ("use", r#""s1""#.into());
        let ops = [
            on.clone(),
            use_sel.clone(),
            edit.clone(),
            ("assert", r#""changed","==",1"#.into()),
            ("assert", r#""faces","==",5"#.into()),
            ("assert", r#""vertices","==",6"#.into()),
        ];
        let out =
            r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
        let pos = c.transcript.len();
        let saved = c.eval("edit", &ops, out);
        assert_eq!(field(saved, "tx"), Some(&parse(r#""t1""#)));
        assert_eq!(
            field(saved, "output").and_then(|v| field(v, "readback")),
            Some(&parse(r#""passed""#))
        );
        c.eval("edit", &ops, out);
        assert_eq!(c.transcript.last(), c.transcript.get(pos));
        let obj = fs::read_to_string(c.dir.join("out.obj")).ok();
        assert!(obj.as_ref().is_some_and(
            |s| s.replace(" -0\n", " 0\n").contains("v 0.5 0.5 0\n") && s.contains("f 3 2 5\n")
        ));
        let report = c.call("inspect", r#"{"topic":"mesh.remesh","id":"edit"}"#);
        assert_eq!(
            field(report, "remeshes")
                .and_then(|v| v.array().ok()?.first())
                .and_then(|v| field(v, "splits")),
            Some(&parse("1"))
        );
        reject(
            c.eval("old", &[on, select.clone(), edit.clone()], ""),
            "stale_rev",
            1,
            "aborted",
        );
        reject(
            c.eval("stale", &[("on", r#""m1",2"#.into()), use_sel, edit], ""),
            "stale_selection",
            2,
            "aborted",
        );
        c.call("tx", r#"{"key":"undo","action":"undo","head":"t1"}"#);
        let noop = c.eval(
            "noop",
            &[
                ("on", r#""m1",3"#.into()),
                select,
                ("mesh.remesh", "1.25".into()),
            ],
            "",
        );
        assert_eq!(
            noop,
            &parse(r#"{"ok":true,"scene":"unchanged","changed":0}"#)
        );
        let redo = c.call("tx", r#"{"key":"redo","action":"redo","head":"t2"}"#);
        assert_eq!(field(redo, "tx"), Some(&parse(r#""t3""#)));
        assert_eq!(
            field(
                c.call("inspect", r#"{"topic":"mesh.health","id":"m1"}"#),
                "faces"
            ),
            Some(&parse("5"))
        );
        (c.finish(), obj)
    });
}

#[test]
fn split_rejects_one_parent_and_preserves_order_after_obj_resort() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        assert!(fs::write(c.dir.join("in.obj"),"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv 2 0 0\nv 2 1 0\nf 1 2 3\nf 1 3 4\nf 3 2 5\nf 3 5 6\n").is_ok());
        c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
        let on = ("on", r#""m1",1"#.into());
        for (key, ids) in [("outside", "[3,2]"), ("partial", "[3,0]")] {
            c.eval(
                key,
                &[on.clone(), ("select", format!(r#""face",{ids}"#))],
                "",
            );
        }
        let mut plan = vec![
            on,
            ("select", r#""face",[1,0]"#.into()),
            ("mesh.remesh", "0.8".into()),
        ];
        plan.push(("rebind", r#""s2""#.into()));
        reject(
            c.eval("bad", &plan, ""),
            "ambiguous_mapping",
            4,
            "rolled_back",
        );
        plan.pop();
        plan.push(("rebind", r#""s1""#.into()));
        assert_eq!(field(c.eval("ok", &plan, ""), "changed"), Some(&parse("1")));
        assert_eq!(
            field(
                c.call("inspect", r#"{"topic":"select","id":"s4"}"#),
                "members"
            ),
            Some(&parse("[5,4]"))
        );
        let next = [
            ("on", r#""m1",2"#.into()),
            ("use", r#""s4""#.into()),
            ("mesh.remesh", "0.8".into()),
        ];
        assert_eq!(
            field(c.eval("consume", &next, ""), "changed"),
            Some(&parse("1"))
        );
        c.finish()
    });
}
