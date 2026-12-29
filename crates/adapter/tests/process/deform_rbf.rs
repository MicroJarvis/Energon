use super::{
    Client, STRIDE, Value, compare_routes, fixture, fs, json::Object, output, parse, reject,
};

const MESH: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 1 1 0\nf 1 2 3\nf 2 4 3\n";
const EDIT: &str = r#""positions","euclidean",1,[[0,"125mm",0,0]],[3],[0,1,3]"#;
const ZERO: &str = r#""positions","euclidean",2,[[0,0,0,0]],[3],[0,1,3]"#;

fn start(bin: &str, pipe: bool) -> Client {
    let mut c = Client::new(bin, pipe);
    let core = c.call("inspect", "{}").object().unwrap();
    assert!(
        core["capabilities"]
            .array()
            .unwrap()
            .contains(&parse(r#""deform.rbf""#))
    );
    let help = c
        .call("inspect", r#"{"topic":"deform.rbf"}"#)
        .object()
        .unwrap();
    assert_eq!(help["args"].array().unwrap().len(), 6);
    fs::write(c.dir.join("m.obj"), MESH).unwrap();
    fixture(&c.dir.join("s.ply"));
    let m = ("load", r#""m.obj","mesh""#.into());
    let g = ("load", r#""s.ply","gs","world""#.into());
    let loaded = c.eval("load", &[m.clone(), m, g], "");
    assert_eq!(loaded.object().unwrap()["ok"], Value::Bool(true));
    c
}

fn report(v: &Value, i: usize) -> &Object {
    let r = v.object().unwrap();
    assert_eq!(r["ok"], Value::Bool(true), "{v:?}");
    r["measurements"].array().unwrap()[i].object().unwrap()["deform_rbf"]
        .object()
        .unwrap()
}

fn sample(r: &Object, i: usize) -> &Object {
    r["samples"].array().unwrap()[i].object().unwrap()
}

fn rbf(args: &str) -> (&'static str, String) {
    ("deform.rbf", args.into())
}
fn on(id: &str, rev: u32) -> (&'static str, String) {
    ("on", format!(r#""{id}",{rev}"#))
}

#[test]
fn atomic_errors_and_guards_do_not_publish() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let before = c.transcript.len();
        c.call("inspect", "{}");
        c.call("inspect", r#"{"topic":"history"}"#);
        for (i, (args, code)) in [
            (
                r#""positions","euclidean",0,[[0,1,0,0]],[],[]"#,
                "invalid_radius",
            ),
            (
                r#""positions","geodesic",-1,[[0,1,0,0]],[],[]"#,
                "invalid_radius",
            ),
            (r#""positions","euclidean",1,[],[],[]"#, "empty_selection"),
            (
                r#""positions","euclidean",1,[[0,1,0,0],[0,0,0,0]],[],[]"#,
                "constraint_conflict",
            ),
            (
                r#""positions","euclidean",1,[[0,1,0,0]],[0],[]"#,
                "constraint_conflict",
            ),
            (
                r#""positions","euclidean",1e10,[[0,1,0,0],[1,0,1,0]],[],[]"#,
                "ill_conditioned",
            ),
            (
                r#""positions","euclidean",1,[[0,1e100,0,0]],[],[]"#,
                "non_finite",
            ),
            (
                r#""positions","euclidean",2,[[0,10,0,0]],[],[]"#,
                "foldover",
            ),
            (
                r#""positions","euclidean",1,[[0,1,0,0]],[],[4]"#,
                "bad_args",
            ),
            (r#""positions","geodesic",1,[[9,1,0,0]],[],[]"#, "bad_args"),
        ]
        .into_iter()
        .enumerate()
        {
            let failure = c.eval(
                &format!("bad{i}"),
                &[on("m1", 1), ("move_x", "1".into()), rbf(args)],
                "",
            );
            reject(failure, code, 3, "rolled_back");
            assert!(!failure.object().unwrap().contains_key("measurements"));
        }
        for (i, bad) in [
            r#""appearance","euclidean",1,[[0,1,0,0]],[],[]"#,
            r#""positions","other",1,[],[],[]"#,
            r#""positions","geodesic",1e400,[],[],[]"#,
            r#""positions","euclidean",1,[[0,1e400,0,0]],[],[]"#,
            r#""positions","euclidean",1,[[0,1,0]],[],[]"#,
            r#""positions","euclidean",1,[[0.5,1,0,0]],[],[]"#,
            r#""positions","euclidean",1,[[0,1,"1s",0]],[],[]"#,
        ]
        .into_iter()
        .enumerate()
        {
            reject(
                c.eval(&format!("syntax{i}"), &[on("m1", 1), rbf(bad)], ""),
                "bad_args",
                2,
                "aborted",
            );
        }
        reject(
            c.eval("pin", &[on("m1", 2), rbf(EDIT)], ""),
            "stale_rev",
            1,
            "aborted",
        );
        reject(
            c.eval(
                "wide",
                &[on("m1", 1), ("select", r#""vertex",[0]"#.into()), rbf(EDIT)],
                "",
            ),
            "bad_args",
            3,
            "aborted",
        );
        reject(
            c.eval(
                "guard",
                &[
                    on("m1", 1),
                    ("assert", r#""deviation_max","<=",1"#.into()),
                    rbf(EDIT),
                ],
                "",
            ),
            "indeterminate",
            3,
            "aborted",
        );
        reject(
            c.eval(
                "binding",
                &[
                    on("g1", 1),
                    rbf(r#""positions","geodesic",1,[[0,1,0,0]],[],[]"#),
                ],
                "",
            ),
            "missing_binding",
            2,
            "aborted",
        );
        let flipped = c.eval(
            "flipped",
            &[
                on("m1", 1),
                rbf(r#""positions","euclidean",1,[[0,2,0,0]],[],[]"#),
            ],
            "",
        );
        reject(flipped, "foldover", 2, "rolled_back");
        assert_eq!(flipped.object().unwrap()["face"], parse("0"));
        let mixed = [
            on("m1", 1),
            rbf(EDIT),
            on("g1", 1),
            rbf(r#""positions","euclidean",1,[[0,0,0.01,0]],[],[]"#),
            ("assert", r#""changed","==",0"#.into()),
        ];
        let aborted = c.eval("abort", &mixed, "");
        reject(aborted, "assert_failed", 5, "rolled_back");
        assert!(!aborted.object().unwrap().contains_key("measurements"));
        c.call("inspect", "{}");
        c.call("inspect", r#"{"topic":"history"}"#);
        assert_eq!(
            &c.transcript[before..before + 2],
            &c.transcript[c.transcript.len() - 2..]
        );
        let result = c.eval(
            "check",
            &[on("m1", 1), rbf(ZERO), on("g1", 1), rbf(ZERO)],
            "",
        );
        for i in 0..2 {
            assert_eq!(
                sample(report(result, i), 0)["position_m"],
                parse("[0.0,0.0,0.0]")
            );
        }
        assert_eq!(
            result.object().unwrap()["scene"].text().unwrap(),
            "unchanged"
        );
        c.finish()
    });
}

#[test]
fn mixed_draft_replay_undo_redo_and_attribute_readback() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let edited = rbf(r#""positions","euclidean",0.0005,[[0,0,0.125,-0.25]],[1],[0,1,2]"#);
        let ops = [
            on("m1", 1),
            ("move_x", "1".into()),
            on("g1", 1),
            edited,
            on("m1", 1),
            rbf(EDIT),
            on("m2", 1),
            rbf(ZERO),
            on("g1", 1),
            rbf(ZERO),
            on("m1", 1),
            rbf(ZERO),
        ];
        let pos = c.transcript.len();
        let v = c.eval("edit", &ops, "");
        assert_eq!(sample(report(v, 0), 0)["v_m"], parse("[0.0,0.125,-0.25]"));
        let first = report(v, 1);
        assert_eq!(sample(first, 0)["position_m"], parse("[1.0,0.0,0.0]"));
        assert_eq!(sample(first, 0)["u_m"], parse("[0.125,0.0,0.0]"));
        for j in [1, 2] {
            for k in ["u_m", "v_m"] {
                assert_eq!(sample(first, j)[k], parse("[0.0,0.0,0.0]"));
            }
            for k in ["j_u", "j_v"] {
                assert_eq!(
                    sample(first, j)[k],
                    parse("[[0.0,0.0,0.0],[0.0,0.0,0.0],[0.0,0.0,0.0]]")
                );
            }
        }
        assert_eq!(
            sample(report(v, 2), 0)["position_m"],
            parse("[0.0,0.0,0.0]")
        );
        assert_eq!(
            sample(report(v, 3), 0)["position_m"],
            parse("[0.0,0.125,-0.25]")
        );
        assert_eq!(
            sample(report(v, 4), 0)["position_m"],
            parse("[1.125,0.0,0.0]")
        );
        assert_eq!(
            v.object().unwrap()["revisions"],
            parse(r#"{"m1":2,"g1":2}"#)
        );
        c.eval("edit", &ops, "");
        c.receipt("edit");
        assert_eq!(c.transcript[pos], c.transcript[pos + 1]);
        assert_eq!(c.transcript[pos], c.transcript[pos + 2]);
        reject(
            c.eval("edit", &[on("m1", 1), rbf(EDIT)], ""),
            "key_conflict",
            1,
            "aborted",
        );
        for (head, action, x) in [(1, "undo", "0.0"), (2, "redo", "1.125")] {
            c.call(
                "tx",
                &format!(r#"{{"key":"{action}","action":"{action}","head":"t{head}"}}"#),
            );
            let check = c.eval(
                &format!("check{head}"),
                &[on("m1", head + 2), rbf(ZERO)],
                "",
            );
            assert_eq!(
                sample(report(check, 0), 0)["position_m"],
                parse(&format!("[{x},0.0,0.0]"))
            );
        }
        let save = c.call("output", &output("out", "after.ply", 3, 4));
        assert_eq!(save.object().unwrap()["readback"].text().unwrap(), "passed");
        let mut bytes = fixture(&c.dir.join("expected.ply"));
        bytes[4..8].copy_from_slice(&0.125f32.to_le_bytes());
        bytes[8..12].copy_from_slice(&(-0.25f32).to_le_bytes());
        let actual = fs::read(c.dir.join("after.ply")).unwrap();
        assert_eq!(bytes.len(), 40 * STRIDE);
        assert_eq!(&actual[actual.len() - bytes.len()..], bytes);
        c.finish()
    });
}

#[test]
fn masks_crops_normalization_and_product_witnesses() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        reject(
            c.eval(
                "deleted",
                &[
                    on("g1", 1),
                    ("select", r#""splat",[0]"#.into()),
                    ("delete", "".into()),
                    rbf(EDIT),
                ],
                "",
            ),
            "bad_args",
            4,
            "rolled_back",
        );
        let v = c.eval(
            "mask",
            &[
                on("g1", 1),
                ("crop_world_box", "[-1,-1,-1],[1,1,1]".into()),
                on("m1", 1),
                rbf(r#""positions","euclidean",2,[[0,0.01,0,-0.0],[0,"10mm",-0,0]],[3],[1,3]"#),
                on("g1", 1),
                rbf(ZERO),
            ],
            "",
        );
        assert_eq!(report(v, 1)["active"], parse("36"));
        let w = report(v, 0);
        assert_eq!(w["controls"], parse("1"));
        let fixed = sample(w, 1);
        assert_eq!(fixed["v_m"], parse("[0.0,0.0,0.0]"));
        assert_ne!(fixed["u_m"], fixed["v_m"]);
        let middle = sample(w, 0);
        let number = |v: &Value| v.number().unwrap().parse::<f64>().unwrap();
        let x = |v: &Value| number(&v.array().unwrap()[0]);
        let d = |k: &str| x(&middle[k].array().unwrap()[0]);
        assert_eq!(d("j_u"), -0.00625);
        assert_eq!(
            d("j_v"),
            d("j_u") * number(&middle["w"]) + x(&middle["u_m"]) * x(&middle["gradient"])
        );
        c.finish()
    });
}

#[test]
fn rbf_uses_the_private_topology_after_each_mesh_edit() {
    compare_routes(|bin, pipe| {
        let mut grid = String::new();
        for y in 0..7 {
            for x in 0..7 {
                grid.push_str(&format!("v {x} {y} 0\n"));
            }
        }
        for y in 0..6 {
            for x in 0..6 {
                let a = 7 * y + x + 1;
                grid.push_str(&format!(
                    "f {a} {} {}\nf {a} {} {}\n",
                    a + 1,
                    a + 8,
                    a + 8,
                    a + 7
                ));
            }
        }
        let mut all = vec![];
        let damaged = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 0\nf 1 2 3\nf 1 2 3\n";
        for (source, ops, row, expected) in [
            (
                "v -1 0 0\nv 1 0 0\nv 1 2 0\nf 1 2 3\n",
                vec![("mesh.clip_box", "[0,-1,-1],[2,3,1]")],
                3,
                "4",
            ),
            (grid.as_str(), vec![("mesh.simplify", "64")], 0, "45"),
            (damaged, vec![("mesh.repair", "")], 0, "3"),
            (
                "v 0 0 0\nv 2 0 0\nv 0 2 0\nv 0 0 -1\nf 1 2 4\nf 2 3 4\nf 3 1 4\n",
                vec![
                    ("select", r#""vertex","x>-2m""#),
                    ("mesh.fill_holes", ""),
                    ("assert", r#""faces","==",4"#),
                ],
                0,
                "4",
            ),
        ] {
            let mut c = Client::new(bin, pipe);
            fs::write(c.dir.join("draft.obj"), source).unwrap();
            let mut batch = vec![("load", r#""draft.obj","mesh""#.into())];
            batch.extend(ops.into_iter().map(|(op, args)| (op, args.to_owned())));
            batch.push(rbf(&format!(
                r#""positions","geodesic",2,[[{row},0,0,0.01]],[],[{row}]"#
            )));
            let result = c.eval("edit", &batch, "");
            let r = report(result, 0);
            assert_eq!(r["active"], parse(expected));
            assert_eq!(sample(r, 0)["v_m"], parse("[0.0,0.0,0.01]"));
            all.extend(c.finish());
        }
        all
    });
}

#[test]
fn extreme_radii_are_valid_and_limits_are_closed() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let probes = vec!["0"; 257].join(",");
        let controls = vec!["[0,0,0,0]"; 513].join(",");
        for (i, args) in [
            format!("1,[[0,0,0,0]],[],[{probes}]"),
            format!("1,[{controls}],[],[]"),
        ]
        .iter()
        .enumerate()
        {
            let step = rbf(&format!(r#""positions","euclidean",{args}"#));
            reject(
                c.eval(&format!("limit{i}"), &[on("m1", 1), step], ""),
                "resource_limit",
                2,
                "aborted",
            );
        }
        for (i, radius) in ["1e-200", "3.4028234663852886e38"].into_iter().enumerate() {
            let step = rbf(&format!(
                r#""positions","euclidean",{radius},[[0,0,0,0.01]],[],[0,1]"#
            ));
            let v = c.eval(&format!("edit{i}"), &[on("m1", i as u32 + 1), step], "");
            let detail = report(v, 0);
            assert_eq!(sample(detail, 0)["u_m"], parse("[0.0,0.0,0.01]"));
            assert_eq!(detail["changed"], parse(if i == 0 { "1" } else { "4" }));
        }
        c.finish()
    });
}

#[test]
fn subsequent_crop_reads_moved_splats_across_on() {
    compare_routes(|bin, pipe| {
        let mut c = start(bin, pipe);
        let move_first = rbf(r#""positions","euclidean",0.0005,[[0,0,2,0]],[],[]"#);
        let batch = [
            on("g1", 1),
            move_first,
            on("m1", 1),
            rbf(ZERO),
            on("g1", 1),
            ("crop_world_box", "[-1,-1,-1],[40,1,1]".into()),
            rbf(r#""positions","euclidean",1,[[1,0,0,0]],[],[]"#),
        ];
        let v = c.eval("crop", &batch, "");
        assert_eq!(report(v, 2)["active"], parse("39"));
        reject(
            c.eval("gone", &[on("g1", 2), rbf(ZERO)], ""),
            "bad_args",
            2,
            "aborted",
        );
        c.finish()
    });
}

#[test]
fn cancellation_at_row_one_rolls_back_only_nonpositive_determinants() {
    compare_routes(|bin, pipe| {
        let mut transcript = vec![];
        // Single-control probes whose exact det(I+J_v) is -2^-56,
        // -1/1024, -2^-48 and +2^-56, respectively.
        for (radius, x, delta, positive) in [
            (
                0.010986328125,
                0.00091552734375,
                "0.009573624972876851,0.001012579629400787,0.00037344739033362713",
                false,
            ),
            (1., 0.25, "-70400626,964787977,-929587459", false),
            (
                0.000152587890625,
                0.00003814697265625,
                "0.27899260621329947,-0.0567405914335688,-0.05150571167308082",
                false,
            ),
            (
                0.010986328125,
                0.00091552734375,
                "0.009573624972876851,0.001012579629400787,0.00037344739033362697",
                true,
            ),
        ] {
            let mut c = Client::new(bin, pipe);
            let y = x * 2.;
            fs::write(
                c.dir.join("d.obj"),
                format!("v 0 0 0\nv {x} {y} {y}\nv 1 0 0\nf 1 2 3\n"),
            )
            .unwrap();
            c.eval("load", &[("load", r#""d.obj","mesh""#.into())], "");
            let before = c.transcript.len();
            c.call("inspect", "{}");
            c.call("inspect", r#"{"topic":"history"}"#);
            let ops = [
                on("m1", 1),
                rbf(&format!(
                    r#""positions","euclidean",{radius},[[0,{delta}]],[],[1]"#
                )),
            ];
            let v = c.eval("det", &ops, "");
            if positive {
                assert_eq!(report(v, 0)["changed"], parse("2"));
                assert_eq!(v.object().unwrap()["scene"].text().unwrap(), "committed");
            } else {
                reject(v, "foldover", 2, "rolled_back");
                assert_eq!(v.object().unwrap()["row"], parse("1"));
                assert!(!v.object().unwrap().contains_key("measurements"));
                c.eval("det", &ops, "");
                assert_eq!(c.transcript[before + 2], c.transcript[before + 3]);
                c.call("inspect", "{}");
                c.call("inspect", r#"{"topic":"history"}"#);
                assert_eq!(
                    &c.transcript[before..before + 2],
                    &c.transcript[before + 4..]
                );
            }
            transcript.extend(c.finish());
        }
        transcript
    });
}

#[test]
fn nonfinite_zero_and_extreme_jacobians_are_checked_before_position_writeback() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        // The first row is half a support radius from the control at row
        // one. The sole nonzero derivative is exactly -delta for delta=1.
        fs::write(
            c.dir.join("half.obj"),
            "v 0.234375 0 0\nv 0 0 0\nv 0 1 0\nf 1 2 3\n",
        )
        .unwrap();
        c.eval("load", &[("load", r#""half.obj","mesh""#.into())], "");
        for (i, (delta, probes, error)) in [
            ("1", "", "foldover"),
            ("1e150", "", "foldover"),
            ("1e308", "", "foldover"),
            ("1e308", "0", "foldover"),
            ("-1e150", "", "non_finite"), // positive det, but outside f32
            ("1e-150", "0", ""),
            ("-1e-150", "0", ""),
        ]
        .into_iter()
        .enumerate()
        {
            let args =
                format!(r#""positions","euclidean",0.46875,[[1,{delta},0,0]],[],[{probes}]"#);
            let v = c.eval(&format!("scale{i}"), &[on("m1", 1), rbf(&args)], "");
            if error.is_empty() {
                assert_eq!(report(v, 0)["changed"], parse("0"));
                assert_eq!(v.object().unwrap()["scene"].text().unwrap(), "unchanged");
            } else {
                reject(v, error, 2, "aborted"); // No row has been staged yet.
                assert_eq!(v.object().unwrap()["row"], parse("0"));
            }
        }
        c.finish()
    });
}

#[test]
fn control_derivative_overflow_is_a_row_error_with_or_without_probes() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fs::write(
            c.dir.join("c.obj"),
            "v 0 0 0\nv 0.125 0 0\nv 0 1 0\nv 0.0625 0 0\nv -0.0625 0 0\nf 1 2 3\n",
        )
        .unwrap();
        let load = ("load", r#""c.obj","mesh""#.to_owned());
        c.eval("load", &[load.clone(), load], "");
        let before = c.transcript.len();
        c.call("inspect", "{}");
        c.call("inspect", r#"{"topic":"history"}"#);
        for (i, (controls, probes, code, row)) in [
            ("[0,0,0,0],[1,-4e307,0,0]", "", "foldover", "0"),
            ("[0,0,0,0],[1,-4e307,0,0]", "0", "foldover", "0"),
            ("[1,-4e307,0,0],[0,0,0,0]", "1,0", "foldover", "0"),
            ("[1,-4e307,0,0]", "", "foldover", "0"),
            ("[0,0,0,0],[1,-2e307,0,0]", "", "foldover", "0"),
            ("[0,0,0,0],[1,2e307,0,0]", "3,1", "non_finite", "1"),
            ("[2,1e100,0,0]", "2", "non_finite", "2"),
            // The midpoint overflows before the probed control's derivative.
            ("[3,1.79e308,0,0],[4,1.79e308,0,0]", "3", "non_finite", "0"),
            // Just above f32::MAX, even though a cast would round down.
            ("[2,3.402823466385289e38,0,0]", "", "non_finite", "2"),
        ]
        .into_iter()
        .enumerate()
        {
            let key = format!("overflow{i}");
            let args = format!(r#""positions","euclidean",0.25,[{controls}],[],[{probes}]"#);
            let ops = [
                on("m2", 1),
                ("move_x", "0.5".into()),
                on("m1", 1),
                rbf(&args),
            ];
            let index = c.transcript.len();
            let v = c.eval(&key, &ops, "");
            reject(v, code, 4, "rolled_back");
            assert_eq!(v.object().unwrap()["row"], parse(row));
            assert!(!v.object().unwrap().contains_key("measurements"));
            c.eval(&key, &ops, "");
            c.receipt(&key);
            assert_eq!(c.transcript[index], c.transcript[index + 1]);
            assert_eq!(c.transcript[index], c.transcript[index + 2]);
        }
        c.call("inspect", "{}");
        c.call("inspect", r#"{"topic":"history"}"#);
        assert_eq!(
            &c.transcript[before..before + 2],
            &c.transcript[c.transcript.len() - 2..]
        );
        c.finish()
    });
}
