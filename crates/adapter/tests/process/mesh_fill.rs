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
