use super::{Client, Value, compare_routes, fs, parse, reject};

const HEALTH: &str = r#"{"topic":"mesh.health","id":"m1"}"#;
const MAP: &str = r#"{"topic":"mesh.clip_box","id":"cut"}"#;
const INPUT: &str =
    "v -1 0 0\nv 1 0 0\nv 1 2 0\nvt 0 0\nvt 1 0\nvt 1 1\nvn 0 0 1\ng wall\nf 1/1/1 2/2/1 3/3/1\n";

#[test]
fn shared_cut_vertex_has_two_face_local_attribute_sources() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let input = "v -1 0 0\nv 1 0 0\nv 1 2 0\nv -1 2 0\n\
            vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nvt 2 0\nvt 3 1\nvn 0 0 1\nvn 0 1 0\n\
            g a\nf 1/1/1 2/2/1 3/3/1\ng b\nf 1/5/2 3/6/2 4/4/2\n";
        fs::write(c.dir.join("in.obj"), input).unwrap();
        c.eval("open", &[("load", r#""in.obj","mesh""#.into())], "");
        let child =
            r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
        let ops = [
            ("on", r#""m1",1"#.into()),
            ("mesh.clip_box", "[0,-1,-1],[2,3,1]".into()),
        ];
        assert_eq!(
            c.eval("cut", &ops, child).object().unwrap()["output"]
                .object()
                .unwrap()["readback"]
                .text()
                .unwrap(),
            "passed"
        );
        assert_eq!(
            c.call("inspect", HEALTH).object().unwrap()["area_m2"],
            parse("2")
        );
        let map = c.call("inspect", MAP).object().unwrap()["clips"]
            .array()
            .unwrap()[0]
            .object()
            .unwrap();
        assert_eq!(map["face_sources"], parse("[0,0,1]"));
        assert_eq!(map["new_vertices"].array().unwrap().len(), 3);
        let mut sides = [false; 2];
        for corner in map["new_corners"].array().unwrap() {
            let row = corner.object().unwrap();
            let Value::Number(id) = &row["id"] else {
                panic!()
            };
            let side = usize::from(id.parse::<u32>().unwrap() >= 6);
            let weights = if side == 0 {
                "[0.5,0.0,0.5]"
            } else {
                "[0.5,0.5,0.0]"
            };
            sides[side] |= row["weights"] == parse(weights);
        }
        assert_eq!(sides, [true, true]);
        let output = fs::read_to_string(c.dir.join("out.obj")).unwrap();
        assert!(output.contains("vt 0.5 0.5\n") && output.contains("vt 2.5 0.5\n"));
        (c.finish(), output)
    });
}

#[test]
fn mesh_clip_transaction_mapping_export_and_keyed_history() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fs::write(c.dir.join("in.obj"), INPUT).unwrap();
        let load = [("load", r#""in.obj","mesh""#.into())];
        assert_eq!(
            c.eval("load", &load, "").object().unwrap()["ok"],
            Value::Bool(true)
        );
        let on = ("on", r#""m1",1"#.into());
        let clip = ("mesh.clip_box", r#"[0,-2,-2],["200cm",2,2]"#.into());
        let before = c.transcript.len();
        c.call("inspect", "{}");
        for (i, args) in ["[3,0,0],[2,0,0]", "[0,0],[2,2,2]", "[0,0,0],[2,true,2]"]
            .into_iter()
            .enumerate()
        {
            reject(
                c.eval(
                    &format!("bad{i}"),
                    &[on.clone(), ("mesh.clip_box", args.into())],
                    "",
                ),
                "bad_args",
                2,
                "aborted",
            );
        }
        reject(
            c.eval(
                "empty",
                &[on.clone(), ("mesh.clip_box", "[1,0,0],[2,2,2]".into())],
                "",
            ),
            "empty_selection",
            2,
            "aborted",
        );
        reject(
            c.eval(
                "fail",
                &[
                    on.clone(),
                    clip.clone(),
                    ("assert", r#""faces","==",1"#.into()),
                ],
                "",
            ),
            "assert_failed",
            3,
            "rolled_back",
        );
        reject(
            c.call("inspect", r#"{"topic":"mesh.clip_box","id":"fail"}"#),
            "bad_args",
            1,
            "aborted",
        );
        c.call("inspect", "{}");
        assert_eq!(c.transcript[before], *c.transcript.last().unwrap());
        let ops = [
            on,
            clip.clone(),
            ("assert", r#""faces","==",2"#.into()),
            ("assert", r#""vertices","==",4"#.into()),
            ("assert", r#""changed","==",4"#.into()),
        ];
        let child =
            r#","output":{"key":"out","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
        let committed = c.transcript.len();
        let r = c.eval("cut", &ops, child).object().unwrap();
        assert_eq!(r["scene"].text().unwrap(), "committed");
        assert_eq!(r["tx"].text().unwrap(), "t1");
        assert_eq!(r["revisions"], parse(r#"{"m1":2}"#));
        assert_eq!(
            r["clips"],
            parse(
                r#"[{"step":2,"clipped_faces":1,"removed_faces":0,"new_vertices":2,"removed_vertices":1,"faces":2,"vertices":4}]"#
            )
        );
        assert_eq!(
            r["output"].object().unwrap()["readback"].text().unwrap(),
            "passed"
        );
        let bytes = fs::read(c.dir.join("out.obj")).unwrap();
        let map = c.transcript.len();
        let info = c.call("inspect", MAP).object().unwrap()["clips"]
            .array()
            .unwrap()[0]
            .object()
            .unwrap();
        assert_eq!(info["face_sources"], parse("[0,0]"));
        assert_eq!(info["removed_vertices"], parse("[0]"));
        assert_eq!(info["new_vertices"].array().unwrap().len(), 2);
        assert_eq!(
            c.call("inspect", HEALTH).object().unwrap()["area_m2"],
            parse("1.5")
        );
        let undo = r#"{"key":"undo","action":"undo","head":"t1"}"#;
        let u = c.transcript.len();
        assert_eq!(
            c.call("tx", undo).object().unwrap()["tx"].text().unwrap(),
            "t2"
        );
        assert_eq!(
            c.call("inspect", HEALTH).object().unwrap()["area_m2"],
            parse("2")
        );
        let noop = [
            ("on", r#""m1",3"#.into()),
            ("mesh.clip_box", "[-1,-2,-2],[1,2,2]".into()),
        ];
        assert_eq!(
            c.eval("noop", &noop, "").object().unwrap()["scene"]
                .text()
                .unwrap(),
            "unchanged"
        );
        c.call("tx", undo);
        assert_eq!(c.transcript[u], *c.transcript.last().unwrap());
        let redo = r#"{"key":"redo","action":"redo","head":"t2"}"#;
        for _ in 0..2 {
            assert_eq!(
                c.call("tx", redo).object().unwrap()["tx"].text().unwrap(),
                "t3"
            );
        }
        c.eval("cut", &ops, child);
        assert_eq!(c.transcript[committed], *c.transcript.last().unwrap());
        c.receipt("cut");
        assert_eq!(c.transcript[committed], *c.transcript.last().unwrap());
        c.call("inspect", MAP);
        assert_eq!(c.transcript[map], *c.transcript.last().unwrap());
        let replay = c.call("inspect", HEALTH).object().unwrap();
        assert_eq!(replay["area_m2"], parse("1.5"));
        assert_eq!(replay["src"].text().unwrap(), "m1@4");
        let r = c
            .eval("again", &[("on", r#""m1",4"#.into()), clip], "")
            .object()
            .unwrap();
        assert_eq!(r["changed"], parse("0"));
        assert_eq!(
            c.call("inspect", "{}").object().unwrap()["tx"]
                .text()
                .unwrap(),
            "t3"
        );
        assert_eq!(fs::read(c.dir.join("out.obj")).unwrap(), bytes);
        (c.finish(), bytes)
    });
}

#[test]
fn unrepresentable_positive_area_rolls_back_the_entire_batch() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fs::write(c.dir.join("in.obj"), INPUT).unwrap();
        c.eval("open", &[("load", r#""in.obj","mesh""#.into())], "");
        let before = c.transcript.len();
        c.call("inspect", "{}");
        // Exactly one f32 lies in this interval. Its two cut sides
        // would coincide even though the exact surface has positive area.
        let ops = [
            ("on", r#""m1",1"#.into()),
            ("rename", r#""draft""#.into()),
            ("mesh.clip_box", "[0.1,0,0],[0.100000002,2,0]".into()),
        ];
        let child =
            r#","output":{"key":"out","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
        reject(c.eval("cut", &ops, child), "bad_args", 3, "rolled_back");
        c.call("inspect", "{}");
        assert_eq!(c.transcript[before], *c.transcript.last().unwrap());
        reject(c.call("inspect", MAP), "bad_args", 1, "aborted");
        assert!(!c.dir.join("out.obj").exists());
        c.finish()
    });
}

#[test]
fn pinched_shared_edge_aborts_without_publication_or_history() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fs::write(
            c.dir.join("in.obj"),
            "v 1 0 0\nv 2 0 0\nv 0 1 0\nv 0 -1 0\nf 1 2 3\nf 2 1 4\n",
        )
        .unwrap();
        c.eval("open", &[("load", r#""in.obj","mesh""#.into())], "");
        let before = c.transcript.len();
        c.call("inspect", "{}");
        c.call("inspect", HEALTH);
        let child =
            r#","output":{"key":"save","kind":"export","q":{"path":"out.obj","verify":"mesh-v1"}}"#;
        let on = ("on", r#""m1",1"#.into());
        for dirty in [false, true] {
            let mut ops = vec![on.clone()];
            if dirty {
                ops.push(("rename", r#""draft""#.into()));
            }
            ops.push(("mesh.clip_box", "[0,-1,0],[1.000000001,1,0]".into()));
            let key = if dirty { "dirty" } else { "cut" };
            let first = c.transcript.len();
            reject(
                c.eval(key, &ops, child),
                "bad_args",
                ops.len(),
                if dirty { "rolled_back" } else { "aborted" },
            );
            c.eval(key, &ops, child);
            c.receipt(key);
            assert_eq!(c.transcript[first], c.transcript[first + 1]);
            assert_eq!(c.transcript[first], c.transcript[first + 2]);
            reject(
                c.call(
                    "inspect",
                    &format!(r#"{{"topic":"mesh.clip_box","id":"{key}"}}"#),
                ),
                "bad_args",
                1,
                "aborted",
            );
            assert_eq!(c.receipt("save").object().unwrap()["receipt"], Value::Null);
            c.call("inspect", "{}");
            c.call("inspect", HEALTH);
            assert_eq!(
                c.transcript[before..before + 2],
                c.transcript[c.transcript.len() - 2..]
            );
            c.files(&["in.obj"]);
        }
        let ops = [
            on,
            ("mesh.clip_box", "[0,-1,0],[1.0000001192092896,1,0]".into()),
        ];
        let r = c.eval("ulp", &ops, child).object().unwrap();
        assert_eq!(r["tx"].text().unwrap(), "t1");
        assert_eq!(r["revisions"], parse(r#"{"m1":2}"#));
        assert_eq!(
            r["output"].object().unwrap()["readback"].text().unwrap(),
            "passed"
        );
        let h = c.call("inspect", HEALTH).object().unwrap();
        assert_eq!(
            h["boundary_loops"],
            parse(r#"{"quality":"measured","value":1}"#)
        );
        assert_eq!(h["non_manifold_vertices"], parse("0"));
        c.files(&["in.obj", "out.obj"]);
        c.finish()
    });
}
