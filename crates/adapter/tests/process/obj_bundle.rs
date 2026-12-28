use super::{Client, Value, compare_routes, fs, reject};

const OBJ: &str = "mtllib lib.mtl\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\n\
    vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nvn 0 0 1\n\
    usemtl a\nf 1/1/1 2/2/1 3/3/1\nusemtl b\nf 1/4/1 3/3/1 4/4/1\n";
const MTL: &str = "newmtl a\nKd 1 0 0\nmap_Kd a.png\nnewmtl b\nKd 0 1 0\nmap_Kd b.png\n";
const LOAD: &str = r#""src/in.obj","mesh","obj-bundle-v1""#;
const SAVE: &str =
    r#"{"key":"out","kind":"export","at":{"m1":1},"q":{"path":"bundle","verify":"obj-bundle-v1"}}"#;
const CHILD: &str =
    r#","output":{"key":"child","kind":"export","q":{"path":"child","verify":"obj-bundle-v1"}}"#;

fn write_source(c: &Client) {
    let src = c.dir.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("in.obj"), OBJ).unwrap();
    fs::write(src.join("lib.mtl"), MTL).unwrap();
    fs::write(src.join("a.png"), [0, 255, 128]).unwrap();
    fs::write(src.join("b.png"), [3, 2, 1]).unwrap();
}

#[test]
fn export_move_and_reload_in_a_fresh_process_with_identical_output() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        write_source(&c);
        let help = c.call("inspect", r#"{"topic":"export"}"#).object().unwrap();
        assert!(help.contains_key("obj-bundle-v1"));
        assert_eq!(
            c.eval("load", &[("load", LOAD.into())], "")
                .object()
                .unwrap()["ok"],
            Value::Bool(true)
        );
        let out = c.call("output", SAVE).object().unwrap();
        for (field, state) in [
            ("file", "published"),
            ("staged_readback", "passed"),
            ("readback", "passed"),
        ] {
            assert_eq!(out[field].text().unwrap(), state);
        }
        c.files(&["bundle", "src"]);
        let mut fresh = Client::new(bin, pipe);
        let moved = fresh.dir.join("moved");
        fs::rename(c.dir.join("bundle"), &moved).unwrap();
        let first = c.finish(); // Drop also removes the entire original root.
        assert_eq!(
            fs::read_to_string(moved.join("model.obj")).unwrap(),
            OBJ.replace("lib.mtl", "materials.mtl")
        );
        assert_eq!(
            fs::read_to_string(moved.join("materials.mtl")).unwrap(),
            MTL.replace("map_Kd ", "map_Kd textures/")
        );
        assert_eq!(
            fs::read(moved.join("textures/a.png")).unwrap(),
            [0, 255, 128]
        );
        assert_eq!(fs::read(moved.join("textures/b.png")).unwrap(), [3, 2, 1]);
        let ops = [
            ("load", LOAD.replace("src/in.obj", "moved/model.obj")),
            ("rename", r#""moved""#.into()),
        ];
        let result = fresh.eval("again", &ops, CHILD).object().unwrap();
        assert_eq!(
            result["output"].object().unwrap()["readback"]
                .text()
                .unwrap(),
            "passed"
        );
        fresh.files(&["child", "moved"]);
        for file in [
            "model.obj",
            "materials.mtl",
            "textures/a.png",
            "textures/b.png",
        ] {
            assert_eq!(
                fs::read(moved.join(file)).unwrap(),
                fs::read(fresh.dir.join("child").join(file)).unwrap()
            );
        }
        (first, fresh.finish())
    });
}

#[test]
fn malformed_inputs_abort_and_missing_source_at_output_leaves_no_artifact() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        write_source(&c);
        let src = c.dir.join("src");
        let ops = [("load", LOAD.into()), ("rename", r#""edit""#.into())];
        for (i, (name, text, from, to, code)) in [
            ("lib.mtl", MTL, "a.png", "absent", "io_failed"),
            ("lib.mtl", MTL, "b.png", "other/a.png", "bad_args"),
            ("lib.mtl", MTL, "a.png", "../a.png", "bad_args"),
            ("lib.mtl", MTL, "a.png", "/a.png", "bad_args"),
            ("lib.mtl", MTL, "1 0 0", "NaN 0 0", "bad_args"),
            ("in.obj", OBJ, "usemtl a", "usemtl missing", "bad_args"),
            ("in.obj", OBJ, "1/1/1", "1/5/1", "bad_args"),
            ("in.obj", OBJ, "1/1/1", "1/1/2", "bad_args"),
            ("in.obj", OBJ, "vt 1 1", "vt inf 1", "bad_args"),
        ]
        .into_iter()
        .enumerate()
        {
            fs::write(src.join(name), text.replace(from, to)).unwrap();
            reject(c.eval(&format!("fail{i}"), &ops, CHILD), code, 1, "aborted");
            if i == 1 {
                assert_eq!(
                    c.transcript.last().unwrap().object().unwrap()["detail"]
                        .text()
                        .unwrap(),
                    "texture filename collision"
                );
            }
            c.files(&["src"]);
            fs::write(src.join(name), text).unwrap();
        }
        assert_eq!(
            c.eval("ok", &ops[..1], "").object().unwrap()["ok"],
            Value::Bool(true)
        );
        fs::remove_file(src.join("a.png")).unwrap();
        let r = c.call("output", SAVE).object().unwrap();
        assert_eq!(r["code"].text().unwrap(), "io_failed");
        assert_eq!(r["file"].text().unwrap(), "failed");
        c.files(&["src"]);
        c.finish()
    });
}

#[test]
fn m0_two_argument_load_remains_single_file_only() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        write_source(&c);
        let load = [("load", r#""src/in.obj","mesh""#.into())];
        reject(c.eval("plain", &load, ""), "bad_args", 1, "aborted");
        let bare = OBJ
            .replace("mtllib lib.mtl\n", "")
            .replace("usemtl a\n", "")
            .replace("usemtl b\n", "");
        fs::write(c.dir.join("src/in.obj"), &bare).unwrap();
        c.eval("again", &load, "");
        let r = c.call(
            "output",
            &SAVE
                .replace("obj-bundle-v1", "mesh-v1")
                .replace("bundle", "plain.obj"),
        );
        assert_eq!(r.object().unwrap()["readback"].text().unwrap(), "passed");
        assert_eq!(fs::read_to_string(c.dir.join("plain.obj")).unwrap(), bare);
        c.files(&["plain.obj", "src"]);
        c.finish()
    });
}

#[test]
fn mixed_load_keeps_bundle_with_its_own_handle_and_reports_the_failing_step() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        write_source(&c);
        fs::write(
            c.dir.join("plain.obj"),
            "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
        )
        .unwrap();
        let ops = [
            ("load", r#""plain.obj","mesh""#.into()),
            ("load", LOAD.into()),
        ];
        fs::remove_file(c.dir.join("src/b.png")).unwrap();
        reject(c.eval("missing", &ops, ""), "io_failed", 2, "aborted");
        fs::write(c.dir.join("src/b.png"), [22]).unwrap();
        assert_eq!(
            c.eval("both", &ops, "").object().unwrap()["ok"],
            Value::Bool(true)
        );
        reject(c.call("output", SAVE), "bad_args", 1, "aborted");
        c.files(&["plain.obj", "src"]);
        let output = SAVE.replace("m1", "m2").replace("\"out\"", "\"second\"");
        assert_eq!(
            c.call("output", &output).object().unwrap()["readback"]
                .text()
                .unwrap(),
            "passed"
        );
        assert_eq!(fs::read(c.dir.join("bundle/textures/b.png")).unwrap(), [22]);
        c.finish()
    });
}
