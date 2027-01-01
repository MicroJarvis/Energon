use super::{Client, Value, compare_routes, fs, parse, reject};
#[path = "../../../domain/tests/support/glb.rs"]
mod samples;

fn output(key: &str, path: &str, scene: usize) -> String {
    format!(
        r#"{{"key":"{key}","kind":"export","scene_rev":{scene},"at":{{"m1":{}}},"q":{{"path":"{path}","verify":"mesh-v1"}}}}"#,
        scene + 1
    )
}
fn published(r: &Value) {
    let o = r.object().unwrap();
    assert_eq!(o["file"], parse(r#""published""#), "{r:?}");
    for key in ["staged_readback", "readback"] {
        assert_eq!(o[key].text().unwrap(), "passed")
    }
}
fn load(c: &mut Client, bytes: &[u8]) {
    fs::write(c.dir.join("in.glb"), bytes).unwrap();
    let r = c.eval("load", &[("load", r#""in.glb","mesh""#.into())], "");
    assert_eq!(r.object().unwrap()["ok"], Value::Bool(true), "{r:?}");
}
#[test]
fn glb_export_edit_history_reopen_and_collision() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let input = samples::fixture("", "");
        load(&mut c, &input);
        let mut results = vec![];
        for (rev, key) in ["original", "edit", "undo", "redo"].into_iter().enumerate() {
            let path = format!("{key}.glb");
            if rev == 1 {
                let r=c.eval("move",&[("on",r#""m1",1"#.into()),("move_x","1".into())],r#","output":{"key":"edit","kind":"export","q":{"path":"edit.glb","verify":"mesh-v1"}}"#);
                let obj = r.object().unwrap();
                assert_eq!(obj["scene"].text().unwrap(), "committed", "{r:?}");
                assert_eq!(obj["changed"], parse("3"));
                published(&obj["output"]);
            } else {
                if rev > 1 {
                    let r = c.call(
                        "tx",
                        &format!(
                            r#"{{"key":"tx{rev}","action":"{key}","head":"t{}"}}"#,
                            rev - 1
                        ),
                    );
                    assert_eq!(r.object().unwrap()["ok"], Value::Bool(true), "{r:?}");
                }
                published(c.call("output", &output(key, &path, rev)));
            }
            let bytes = fs::read(c.dir.join(&path)).unwrap();
            let mut next = Client::new(bin, pipe);
            load(&mut next, &bytes);
            published(next.call("output", &output("reopen", "copy.glb", 0)));
            assert_eq!(bytes, fs::read(next.dir.join("copy.glb")).unwrap());
            next.files(&["copy.glb", "in.glb"]);
            next.finish();
            results.push(bytes);
        }
        assert_ne!(results[0], results[1]);
        assert_eq!(results[0], results[2]);
        assert_eq!(results[1], results[3]);
        let before = c.transcript.len();
        c.call("inspect", "{}");
        let r = c
            .call("output", &output("collision", "in.glb", 3))
            .object()
            .unwrap();
        assert_eq!(r["ok"], Value::Bool(false));
        assert_eq!(r["code"].text().unwrap(), "already_exists");
        assert_eq!(r["scene"].text().unwrap(), "unchanged");
        assert_eq!(r["staged_readback"].text().unwrap(), "passed");
        assert_eq!(r["readback"].text().unwrap(), "not_requested");
        reject(
            c.call("output", &output("stale", "missing.glb", 0)),
            "stale_rev",
            1,
            "aborted",
        );
        c.call("inspect", "{}");
        assert_eq!(c.transcript[before], *c.transcript.last().unwrap());
        assert_eq!(input, fs::read(c.dir.join("in.glb")).unwrap());
        c.files(&["edit.glb", "in.glb", "original.glb", "redo.glb", "undo.glb"]);
        (c.finish(), results)
    })
}

#[test]
fn glb_invalid_load_is_atomic_and_never_publishes() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fs::write(c.dir.join("keep.glb"), b"original").unwrap();
        c.call("inspect", "{}");
        for (i, (code, bytes)) in samples::invalid().into_iter().enumerate() {
            fs::write(c.dir.join("bad.glb"), &bytes).unwrap();
            let child = format!(
                r#","output":{{"key":"out{i}","kind":"export","q":{{"path":"{}","verify":"mesh-v1"}}}}"#,
                if i % 2 == 0 { "keep.glb" } else { "new.glb" }
            );
            let r = c.eval(
                &format!("bad{i}"),
                &[
                    ("load", r#""bad.glb","mesh""#.into()),
                    ("move_x", "1".into()),
                ],
                &child,
            );
            reject(r, code, 1, "aborted");
            assert!(
                r.object().unwrap()["detail"]
                    .text()
                    .unwrap()
                    .contains("GLB")
            );
            c.call("inspect", "{}");
            assert_eq!(c.transcript[0], *c.transcript.last().unwrap());
            assert_eq!(fs::read(c.dir.join("bad.glb")).unwrap(), bytes);
            assert_eq!(fs::read(c.dir.join("keep.glb")).unwrap(), b"original");
            c.files(&["bad.glb", "keep.glb"]);
        }
        c.finish()
    })
}

#[test]
fn glb_export_refuses_unrepresentable_colors_before_staging() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let mut bytes=b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\nproperty uchar green\nproperty uchar blue\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n".to_vec();
        for point in [[0_f32, 0., 0.], [1., 0., 0.], [0., 1., 0.]] {
            bytes.extend(point.into_iter().flat_map(f32::to_le_bytes));
            bytes.extend([255, 0, 0]);
        }
        bytes.push(3);
        bytes.extend([0_i32, 1, 2].into_iter().flat_map(i32::to_le_bytes));
        fs::write(c.dir.join("rgb.ply"), &bytes).unwrap();
        fs::write(c.dir.join("keep.glb"), b"keep").unwrap();
        let r = c.eval("load", &[("load", r#""rgb.ply","mesh""#.into())], "");
        assert_eq!(r.object().unwrap()["ok"], Value::Bool(true), "{r:?}");
        let snapshot = c.transcript.len();
        c.call("inspect", "{}");
        for (key, path) in [("missing", "new.glb"), ("exists", "keep.glb")] {
            let r = c.call("output", &output(key, path, 0)).object().unwrap();
            assert_eq!(r["ok"], Value::Bool(false));
            assert_eq!(r["code"].text().unwrap(), "unsupported");
            assert_eq!(r["changed"], parse("0"));
            assert_eq!(r["scene"].text().unwrap(), "unchanged");
            for field in ["staged_readback", "readback"] {
                assert_eq!(r[field].text().unwrap(), "not_requested")
            }
            c.call("inspect", "{}");
            assert_eq!(c.transcript[snapshot], *c.transcript.last().unwrap());
            assert_eq!(fs::read(c.dir.join("keep.glb")).unwrap(), b"keep");
            c.files(&["keep.glb", "rgb.ply"]);
        }
        let proof = c.call("output", &output("proof", "proof.ply", 0));
        published(proof);
        assert_eq!(fs::read(c.dir.join("proof.ply")).unwrap(), bytes);
        c.finish()
    })
}
