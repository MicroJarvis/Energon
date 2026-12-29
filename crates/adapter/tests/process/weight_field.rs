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

#[test]
fn geodesic_short_edges_keep_direct_gradients_after_reimport_and_relabel() {
    compare_routes(|bin, pipe| {
        let mut receipts = Vec::new();
        // Rebuild at x = 0, h, 2h. The positive side keeps both faces
        // nondegenerate and moves away from vertex 3. Both paths to 1
        // stay direct, with d = 1-x and f = hypot(1+x, 1).
        let h = 2f64.powi(-16);
        for k in [53, 54, 60] {
            let mut reference = None;
            for reverse in [false, true] {
                let samples = [0, 1, 2].map(|step| {
                    let mut c = Client::new(bin, pipe);
                    let x = f64::from(step) * h;
                    let gap = 2f64.powi(-k);
                    let (obj, rows) = if reverse {
                        (
                            format!(
                                "v -{gap} 0 0\nv -1 1 0\nv {x} 0 0\nv 1 0 0\nf 2 1 3\nf 2 3 4\n"
                            ),
                            "[3],[1],[2,0]",
                        )
                    } else {
                        (
                            format!(
                                "v 1 0 0\nv {x} 0 0\nv -1 1 0\nv -{gap} 0 0\nf 1 3 2\nf 2 3 4\n"
                            ),
                            "[0],[2],[1,3]",
                        )
                    };
                    fs::write(c.dir.join("probe.obj"), obj).unwrap();
                    let report = c.eval(
                        "probe",
                        &[
                            ("load", r#""probe.obj","mesh""#.into()),
                            ("weight.field", format!(r#""geodesic",2,{rows}"#)),
                        ],
                        "",
                    );
                    let field = read(report, 0);
                    assert_eq!(field["validated"], Value::Bool(true));
                    let probes = field["samples"].array().unwrap();
                    for probe in probes {
                        assert_eq!(
                            probe.object().unwrap()["distance_gradient"],
                            parse("[-1.0,0.0,0.0]")
                        );
                    }
                    let s = probes[0].object().unwrap();
                    let number = |v: &Value| v.number().unwrap().parse::<f64>().unwrap();
                    let values = [
                        number(&s["distance_m"]),
                        number(&s["w"]),
                        number(&s["gradient"].array().unwrap()[0]),
                    ];
                    receipts.extend(c.finish());
                    values
                });
                assert_eq!(samples, *reference.get_or_insert(samples));
                let [a, b, c] = samples;
                assert_eq!(a[0], 1.);
                assert!((a[1] - 0.058657865101413784).abs() < 1e-14);
                assert!((a[2] - 0.3091654793800107).abs() < 1e-14);
                let fd = |i: usize| (-3. * a[i] + 4. * b[i] - c[i]) / (2. * h);
                assert_eq!(fd(0), -1.);
                assert!((fd(1) - a[2]).abs() < 1e-9);
            }
        }
        receipts
    });
}

// Resolve all row references again after reversing vertices, swapping
// sources, reversing face order and rotating corners.
fn remapped_probe(
    c: &mut Client,
    vertices: &[[f64; 3]],
    faces: &[[usize; 3]],
    controls: &[usize],
    fixed: &[usize],
    row: usize,
    reverse: bool,
) -> [f64; 4] {
    use std::fmt::Write as _;
    let id = |i: usize| if reverse { vertices.len() - 1 - i } else { i };
    let mut obj = String::new();
    for i in 0..vertices.len() {
        let [x, y, z] = vertices[id(i)];
        writeln!(obj, "v {x} {y} {z}").unwrap();
    }
    for i in 0..faces.len() {
        let mut face = faces[if reverse { faces.len() - 1 - i } else { i }];
        if reverse {
            face.rotate_left(1);
        }
        let [a, b, d] = face.map(|v| id(v) + 1);
        writeln!(obj, "f {a} {b} {d}").unwrap();
    }
    fs::write(c.dir.join("probe.obj"), obj).unwrap();
    let map = |rows: &[usize]| {
        let mut indices = rows.iter().copied().map(id).collect::<Vec<_>>();
        if reverse {
            indices.reverse();
        }
        format!("{indices:?}").replace(' ', "")
    };
    let report = c.eval(
        "probe",
        &[
            ("load", r#""probe.obj","mesh""#.into()),
            (
                "weight.field",
                format!(
                    r#""geodesic",2,{},{},[{}]"#,
                    map(controls),
                    map(fixed),
                    id(row)
                ),
            ),
        ],
        "",
    );
    let field = read(report, 0);
    assert_eq!(field["validated"], Value::Bool(true));
    let s = field["samples"].array().unwrap()[0].object().unwrap();
    let number = |v: &Value| v.number().unwrap().parse::<f64>().unwrap();
    [
        number(&s["distance_m"]),
        number(&s["distance_gradient"].array().unwrap()[0]),
        number(&s["w"]),
        number(&s["gradient"].array().unwrap()[0]),
    ]
}

#[test]
fn geodesic_competing_prefixes_and_long_short_edge_chains() {
    compare_routes(|bin, pipe| {
        let mut receipts = Vec::new();
        let mut probe = |vertices: &[[f64; 3]],
                         faces: &[[usize; 3]],
                         controls: &[usize],
                         fixed: &[usize],
                         row| {
            let [first, second] = [false, true].map(|reverse| {
                let mut c = Client::new(bin, pipe);
                let sample = remapped_probe(&mut c, vertices, faces, controls, fixed, row, reverse);
                receipts.extend(c.finish());
                sample
            });
            assert_eq!(first, second);
            first
        };
        let g = 2f64.powi(-54);
        let points = [
            [1., 2f64.powi(-30), 0.],
            [-g, 0., 0.],
            [-2.5 * g, 0., 0.],
            [-3.5 * g, 0., 0.],
            [-1., 0., 5. * 2f64.powi(-27)],
            [0., 0., 1.],
        ];
        let faces = [[0, 1, 2], [2, 1, 4], [2, 4, 3], [3, 4, 5]];
        let [d, dx, w, wx] = probe(&points[..5], &faces[..3], &[0, 4], &[], 3);
        assert_eq!((d, dx), (1f64.next_up(), -1.));
        assert!((w - 0.1875).abs() < 1e-15 && (wx - 0.625).abs() < 1e-15);
        let [d, dx, w, wx] = probe(&points, &faces, &[5], &[0, 4], 3);
        assert_eq!((d, dx), (1., -3.5 * g));
        assert!((w - 0.03515625).abs() < 1e-15 && (wx + 0.05859375).abs() < 1e-15);

        for k in [53, 54, 60, 100, 149] {
            let mut fan = vec![[1., 0., 0.]];
            fan.extend((0..10).map(|i| [-(i as f64) * 2f64.powi(-k), 0., 0.]));
            fan.push([0., 1., 0.]);
            let triangles = (0..10).map(|i| [i, 11, i + 1]).collect::<Vec<_>>();
            let [d, dx, w, wx] = probe(&fan, &triangles, &[0], &[11], 10);
            assert_eq!((d, dx), (1. + 9. * 2f64.powi(-k), -1.));
            assert!((w - 0.03515625).abs() < 1e-15 && (wx - 0.17578125).abs() < 2e-15);
        }
        receipts
    });
}
