use super::{Client, Value, compare_routes, fs, parse, reject};

const WALL: &str = r#"{"topic":"mesh.wall","id":"m1"}"#;
const DISTANCE: &str = r#"{"topic":"mesh.distance","id":"m1"}"#;
const SAVE: &str =
    r#","output":{"key":"save","kind":"export","q":{"path":"old.obj","verify":"mesh-v1"}}"#;
const SPIKE: &str =
    "v 0 0 0\nv 0 1 0\nv 0 1 1\nv 0 0 1\nv 0 0.5 0.5\nf 1 2 5\nf 2 3 5\nf 3 4 5\nf 4 1 5\n";
const PLATE: &str = "v 0 0 0\nv 6 0 0\nv 6 6 0\nv 0 6 0\nv 0 0 1\nv 6 0 1\nv 6 6 1\nv 0 6 1\nf 1 3 2\nf 1 4 3\nf 5 6 7\nf 5 7 8\nf 1 2 6\nf 1 6 5\nf 2 3 7\nf 2 7 6\nf 3 4 8\nf 3 8 7\nf 4 1 5\nf 4 5 8\n";

fn at<'a>(mut value: &'a Value, path: &str) -> Option<&'a Value> {
    for key in path.split('.') {
        value = value.object().ok()?.get(key)?;
    }
    Some(value)
}

#[test]
fn samples_cannot_authorize_plate_edits_or_reuse_old_receipts() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        assert!(fs::write(c.dir.join("in.obj"), PLATE).is_ok());
        assert!(fs::write(c.dir.join("old.obj"), "untouched").is_ok());
        let load = ("load", r#""in.obj","mesh""#.into());
        let on = ("on", r#""m1",1"#.into());
        let edit = ("move_x", "1".into());
        let identity = ("assert", r#""deviation_max","<=","0mm""#.into());
        let r = c.eval("load", &[load, identity.clone()], "");
        assert_eq!(at(r, "scene"), Some(&parse(r#""unchanged""#)));
        let start = c.transcript.len();
        c.call("inspect", "{}");
        let r = c.call("inspect", WALL);
        assert_eq!(at(r, "quality"), Some(&parse(r#""sampled""#)));
        assert_eq!(at(r, "bounds"), Some(&Value::Null));
        assert_eq!(at(r, "value.hits"), Some(&parse("12")));
        assert_eq!(at(r, "value.minimum.distance_m"), Some(&parse("1")));
        assert_eq!(
            at(r, "value.minimum.source_m"),
            Some(&parse("[2.0,4.0,0.0]"))
        );
        let d = c.call("inspect", DISTANCE);
        assert_eq!(at(d, "value.symmetric.statistics.max_m"), Some(&parse("0")));
        for (key, args) in [
            ("wall", r#""wall_min_m",">=","1mm""#),
            ("distance", r#""hausdorff_max","<=","20m""#),
        ] {
            let ops = [on.clone(), edit.clone(), ("assert", args.into())];
            reject(c.eval(key, &ops, SAVE), "indeterminate", 3, "rolled_back");
            reject(c.receipt(key), "indeterminate", 3, "rolled_back");
        }
        // Only the independent global proof can decide this translation.
        reject(
            c.eval(
                "legacy",
                &[on.clone(), edit.clone(), identity.clone()],
                SAVE,
            ),
            "assert_failed",
            3,
            "rolled_back",
        );
        let when = (
            "when",
            r#""wall_min_m",">=",0,[{"op":"move_x","args":[2]}]"#.into(),
        );
        reject(
            c.eval("conditional", &[on.clone(), edit.clone(), when], ""),
            "indeterminate",
            3,
            "rolled_back",
        );
        reject(
            c.eval("early", &[on.clone(), identity, edit.clone()], ""),
            "indeterminate",
            3,
            "aborted",
        );
        reject(
            c.eval(
                "pv6",
                &[
                    on.clone(),
                    edit.clone(),
                    ("assert", r#""wall_min",">=",0"#.into()),
                ],
                "",
            ),
            "unsupported",
            3,
            "aborted",
        );
        assert_eq!(at(c.receipt("save"), "receipt"), Some(&Value::Null));
        assert_eq!(
            fs::read_to_string(c.dir.join("old.obj")).ok().as_deref(),
            Some("untouched")
        );
        c.call("inspect", "{}");
        c.call("inspect", WALL);
        let end = c.transcript.len();
        assert_eq!(c.transcript[start..start + 2], c.transcript[end - 2..]);
        let r = c.eval(
            "positive",
            &[
                on,
                edit,
                ("assert", r#""faces","==",12"#.into()),
                ("assert", r#""deviation_max","<=","20m""#.into()),
            ],
            "",
        );
        assert_eq!(at(r, "tx"), Some(&parse(r#""t1""#)));
        c.finish()
    });
}

#[test]
fn spike_favorable_samples_fail_and_preserve_redo() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        assert!(fs::write(c.dir.join("in.obj"), SPIKE).is_ok());
        c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
        let edit = |rev| {
            [
                ("on", format!(r#""m1",{rev}"#)),
                ("select", r#""vertex","y==0.5m""#.into()),
                ("move_x", r#""selection",3"#.into()),
            ]
        };
        let r = c.eval("spike", &edit(1), "");
        assert_eq!(at(r, "tx"), Some(&parse(r#""t1""#)));
        let measured = c.transcript.len();
        let r = c.call("inspect", DISTANCE);
        // The apex moved from x=0 to x=3. Every face centroid is at x=1.
        assert_eq!(at(r, "value.symmetric.statistics.max_m"), Some(&parse("1")));
        assert_eq!(at(r, "value.symmetric.samples"), Some(&parse("8")));
        let r = c.call("inspect", WALL);
        assert_eq!(at(r, "value.open"), Some(&parse("4")));
        assert_eq!(at(r, "value.minimum"), Some(&Value::Null));
        c.call("tx", r#"{"key":"back","action":"undo","head":"t1"}"#);
        let before = c.transcript.len();
        c.call("inspect", "{}");
        for (name, code) in [
            ("deviation_max", "assert_failed"),
            ("hausdorff_max", "indeterminate"),
        ] {
            let mut ops = edit(3).to_vec();
            ops.push(("assert", format!(r#""{name}","<=","1.5m""#)));
            reject(c.eval(name, &ops, SAVE), code, 4, "rolled_back");
        }
        c.call("inspect", "{}");
        assert_eq!(c.transcript[before], c.transcript[c.transcript.len() - 1]);
        assert!(!c.dir.join("old.obj").exists());
        let r = c.call("tx", r#"{"key":"forward","action":"redo","head":"t2"}"#);
        assert_eq!(at(r, "tx"), Some(&parse(r#""t3""#)));
        c.call("inspect", DISTANCE);
        assert_eq!(
            at(&c.transcript[measured], "value.symmetric"),
            at(&c.transcript[c.transcript.len() - 1], "value.symmetric")
        );
        c.finish()
    });
}

#[test]
fn two_live_meshes_are_pinned_together_and_invalid_references_fail() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        assert!(fs::write(c.dir.join("a.obj"), SPIKE).is_ok());
        assert!(fs::write(c.dir.join("b.obj"), SPIKE.replace("v 0 0.5", "v 3 0.5")).is_ok());
        c.eval(
            "pair",
            &[
                ("load", r#""a.obj","mesh""#.into()),
                ("load", r#""b.obj","mesh""#.into()),
                ("assert", r#""deviation_max","==",0"#.into()),
            ],
            "",
        );
        let r = c.call(
            "inspect",
            r#"{"topic":"mesh.distance","id":"m2","q":{"reference":"m1"}}"#,
        );
        assert_eq!(at(r, "value.reference"), Some(&parse(r#""m1@1""#)));
        assert_eq!(at(r, "value.target"), Some(&parse(r#""m2@1""#)));
        assert_eq!(at(r, "value.b_to_a.statistics.max_m"), Some(&parse("1")));
        assert_ne!(
            at(r, "value.a_to_b.statistics.max_m"),
            at(r, "value.b_to_a.statistics.max_m")
        );
        for (q, code) in [
            (r#""reference":"m3""#, "stale_rev"),
            (r#""reference":"g1""#, "bad_args"),
            (r#""quality":"bounded""#, "bad_args"),
        ] {
            reject(
                c.call(
                    "inspect",
                    &format!(r#"{{"topic":"mesh.distance","id":"m2","q":{{{q}}}}}"#),
                ),
                code,
                1,
                "aborted",
            );
        }
        c.finish()
    });
}

#[test]
fn uncovered_surfaces_fail_before_publication() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        assert!(fs::write(c.dir.join("in.obj"), "v 0 0 0\nv 1 0 0\nv 2 0 0\nf 1 2 3\n").is_ok());
        c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
        let r = c.call("inspect", DISTANCE);
        assert_eq!(at(r, "quality"), Some(&parse(r#""undefined""#)));
        assert_eq!(at(r, "value.symmetric.statistics"), Some(&Value::Null));
        for name in ["wall_min_m", "hausdorff_max", "deviation_max"] {
            let ops = [
                ("on", r#""m1",1"#.into()),
                ("move_x", "1".into()),
                ("assert", format!(r#""{name}","<=",100"#)),
            ];
            reject(
                c.eval(name, &ops, SAVE),
                "undefined_metric",
                3,
                "rolled_back",
            );
        }
        let wall = c.call("inspect", WALL);
        assert_eq!(at(wall, "value.degenerate"), Some(&parse("1")));
        assert_eq!(at(wall, "value.minimum"), Some(&Value::Null));
        assert_eq!(at(wall, "src"), Some(&parse(r#""m1@1""#)));
        assert!(!c.dir.join("old.obj").exists());
        c.finish()
    });
}

const HEALTH: &str = r#"{"topic":"mesh.health","id":"m1"}"#;

#[test]
fn closed_dent_full_hits_miss_a_real_subthreshold_wall() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let dent = PLATE
            .replace("f 1 3 2", "v 3 3 0.125\nf 1 3 2")
            .replace("f 5 6 7\nf 5 7 8", "f 5 6 9\nf 6 7 9\nf 7 8 9\nf 8 5 9");
        assert!(fs::write(c.dir.join("dent.obj"), dent).is_ok());
        c.eval("load", &[("load", r#""dent.obj","mesh""#.into())], "");
        let h = c.call("inspect", HEALTH);
        for key in [
            "boundary_edges",
            "inconsistent_winding_edges",
            "degenerate_faces",
            "non_manifold_vertices",
            "non_manifold_edges",
            "self_intersections.value",
        ] {
            assert_eq!(at(h, key), Some(&parse("0")));
        }
        let before = c.transcript.len();
        let w = c.call("inspect", WALL);
        assert_eq!(at(w, "quality"), Some(&parse(r#""sampled""#)));
        assert_eq!(at(w, "bounds"), Some(&Value::Null));
        for key in ["value.live", "value.rays", "value.hits"] {
            assert_eq!(at(w, key), Some(&parse("14")));
        }
        assert_eq!(at(w, "value.direction"), Some(&parse("[0.0,0.0,1.0]")));
        assert_eq!(
            at(w, "value.minimum.source_m"),
            Some(&parse("[2.0,4.0,0.0]"))
        );
        // h=1/8 + (7/24) max(|x-3|,|y-3|). At (13/4,25/8) the
        // vertical segment INSIDE faces 0 and 3 has length 19/96.
        let h = |x: f64, y: f64| 0.125 + (7. / 24.) * (x - 3.).abs().max((y - 3.).abs());
        assert!(h(3.25, 3.125) < 0.25 && h(2., 4.) > 0.25);
        assert_eq!(
            at(w, "value.minimum.distance_m"),
            Some(&parse(&(5_f64 / 12.).to_string()))
        );
        let ops = [
            ("on", r#""m1",1"#.into()),
            ("move_x", "1".into()),
            ("assert", r#""wall_min_m",">=","0.25m""#.into()),
        ];
        reject(
            c.eval("thin", &ops, SAVE),
            "indeterminate",
            3,
            "rolled_back",
        );
        c.call("inspect", WALL);
        assert_eq!(c.transcript[before], c.transcript[c.transcript.len() - 1]);
        assert!(!c.dir.join("old.obj").exists());
        c.finish()
    });
}

#[test]
fn translated_surface_bounds_are_shared_by_inspect_assert_and_when() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let tetra = "v 0 0 0\nv 0 3 0\nv 0 0 4\nv 1 0 0\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";
        assert!(fs::write(c.dir.join("tetra.obj"), tetra).is_ok());
        c.eval("load", &[("load", r#""tetra.obj","mesh""#.into())], "");
        let on = |rev| ("on", format!(r#""m1",{rev}"#));
        let edit = ("move_x", "1".into());
        let check = |cmp, limit| ("assert", format!(r#""deviation_max","{cmp}",{limit}"#));
        let when = |limit| {
            (
                "when",
                format!(
                    r#""deviation_max","<=",{limit},[{{"op":"assert","args":["faces","==",0]}}]"#
                ),
            )
        };
        for (i, t) in ["0", "0.2", "0.5", "0.9999999999999999"]
            .into_iter()
            .enumerate()
        {
            reject(
                c.eval(
                    &format!("draft{i}"),
                    &[on(1), edit.clone(), check("<=", t)],
                    SAVE,
                ),
                "assert_failed",
                3,
                "rolled_back",
            );
        }
        assert!(!c.dir.join("old.obj").exists());
        // A true branch runs the deliberately false face assertion.
        reject(
            c.eval("body", &[on(1), edit.clone(), when("1")], ""),
            "assert_failed",
            4,
            "rolled_back",
        );
        let r = c.eval(
            "commit",
            &[
                on(1),
                edit.clone(),
                when("0.5"),
                check("<=", "11"),
                check("==", "1"),
            ],
            "",
        );
        assert_eq!(at(r, "tx"), Some(&parse(r#""t1""#)));
        let before = c.transcript.len();
        let h = c.call("inspect", HEALTH);
        assert_eq!(at(h, "deviation_max.bounds"), Some(&parse("[1,1]")));
        assert_eq!(
            at(h, "deviation_max.witness"),
            Some(&parse(r#""axis_extrema_barycentric_l1_v1""#))
        );
        for (i, t) in ["0.2", "0.5"].into_iter().enumerate() {
            reject(
                c.eval(&format!("published{i}"), &[on(2), check("<=", t)], ""),
                "assert_failed",
                2,
                "aborted",
            );
        }
        reject(
            c.eval("publishedWhen", &[on(2), when("1")], ""),
            "assert_failed",
            3,
            "aborted",
        );
        let r = c.eval(
            "positive",
            &[on(2), when("0.2"), check("<=", "11"), check("==", "1")],
            "",
        );
        assert_eq!(at(r, "scene"), Some(&parse(r#""unchanged""#)));
        reject(
            c.eval(
                "invalidate",
                &[on(2), edit.clone(), check("<=", "2"), on(2), edit],
                SAVE,
            ),
            "indeterminate",
            5,
            "rolled_back",
        );
        c.call("inspect", HEALTH);
        assert_eq!(c.transcript[before], c.transcript[c.transcript.len() - 1]);
        c.finish()
    });
}

#[test]
fn moving_an_interior_vertex_does_not_prove_surface_separation() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let fan =
            "v 0 0 0\nv 4 0 0\nv 4 4 0\nv 0 4 0\nv 2 2 0\nf 1 2 5\nf 2 3 5\nf 3 4 5\nf 4 1 5\n";
        assert!(fs::write(c.dir.join("fan.obj"), fan).is_ok());
        c.eval("load", &[("load", r#""fan.obj","mesh""#.into())], "");
        let mut ops = vec![
            ("on", r#""m1",1"#.into()),
            ("select", r#""vertex","y==2m""#.into()),
            ("move_x", r#""selection",1"#.into()),
        ];
        for (key, op) in [
            ("zero", ("assert", r#""deviation_max","<=",0"#.into())),
            (
                "cross",
                (
                    "when",
                    r#""deviation_max","<=",0.5,[{"op":"move_x","args":[2]}]"#.into(),
                ),
            ),
        ] {
            ops.push(op);
            reject(c.eval(key, &ops, SAVE), "indeterminate", 4, "rolled_back");
            ops.pop();
        }
        ops.push(("assert", r#""deviation_max","<=",1"#.into()));
        assert_eq!(
            at(c.eval("positive", &ops, ""), "tx"),
            Some(&parse(r#""t1""#))
        );
        let h = c.call("inspect", HEALTH);
        assert_eq!(at(h, "deviation_max.bounds"), Some(&parse("[0,1]")));
        c.finish()
    });
}

#[test]
fn shared_edge_exit_and_tangent_keep_geometric_witnesses() -> Result<(), String> {
    fn close(value: Option<&Value>, expected: f64) {
        let actual = value
            .and_then(|v| v.number().ok())
            .and_then(|s| s.parse::<f64>().ok());
        assert!(
            actual.is_some_and(|v| (v - expected).abs() <= 8. * f64::EPSILON * expected.abs()),
            "{actual:?} vs {expected}"
        );
    }
    let norm = 17_f64.sqrt();
    for (obj, rows, distance, direction, from, to) in [
        // Interpolating z on the cavity edge at y=3 gives 35/68.
        (
            include_str!("wall/lost.obj"),
            [0, 4],
            35. / 68.,
            [0., 0., 1.],
            [8., 3., 0.],
            [8., 3., 35. / 68.],
        ),
        // The z=1/4 contact is tangential. Face 4 has z=5/12 at
        // its centroid and points inward along (-1,0,-4).
        (
            include_str!("wall/edge.obj"),
            [4, 0],
            5. * norm / 48.,
            [-1. / norm, 0., -4. / norm],
            [22. / 3., 10. / 3., 5. / 12.],
            [347. / 48., 10. / 3., 0.],
        ),
    ] {
        for (reverse, renumber, rotate, scale) in [
            (false, false, 0, 1.),
            (true, false, 0, 1.),
            (false, true, 0, 1.),
            (false, false, 1, 1.),
            (true, true, 2, 0.125),
            (true, true, 1, 1024.),
        ] {
            let mut vertices = vec![];
            let mut faces = vec![];
            for line in obj.lines() {
                if let Some(v) = line.strip_prefix("v ") {
                    let xyz = v
                        .split_whitespace()
                        .map(|s| {
                            s.parse::<f64>()
                                .map(|x| {
                                    if x == 0. && renumber {
                                        "-0.0".to_string()
                                    } else {
                                        (x * scale).to_string()
                                    }
                                })
                                .map_err(|e| e.to_string())
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    vertices.push(format!("v {}\n", xyz.join(" ")));
                } else if let Some(f) = line.strip_prefix("f ") {
                    let mut ids = f
                        .split_whitespace()
                        .map(|s| {
                            s.parse::<usize>()
                                .map(|i| if renumber { 9 - i } else { i })
                                .map_err(|e| e.to_string())
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    ids.rotate_left(rotate);
                    faces.push(format!("f {} {} {}\n", ids[0], ids[1], ids[2]));
                }
            }
            if reverse {
                faces.reverse();
            }
            if renumber {
                vertices.reverse();
            }
            let input = vertices.concat() + &faces.concat();
            if !(reverse || renumber) && rotate == 0 {
                assert_eq!(input, obj);
            }
            compare_routes(|bin, pipe| {
                let mut c = Client::new(bin, pipe);
                assert!(fs::write(c.dir.join("in.obj"), &input).is_ok());
                c.eval("load", &[("load", r#""in.obj","mesh""#.into())], "");
                let w = c.call("inspect", WALL);
                assert_eq!(at(w, "quality"), Some(&parse(r#""sampled""#)));
                assert_eq!(at(w, "bounds"), Some(&Value::Null));
                for key in ["value.live", "value.hits", "value.rays"] {
                    assert_eq!(at(w, key), Some(&parse("8")));
                }
                for key in [
                    "value.misses",
                    "value.ambiguous",
                    "value.degenerate",
                    "value.open",
                    "value.unoriented",
                ] {
                    assert_eq!(at(w, key), Some(&parse("0")));
                }
                for (key, row) in ["value.minimum.source_face", "value.minimum.target_face"]
                    .into_iter()
                    .zip(rows)
                {
                    let physical = if reverse { 7 - row } else { row };
                    assert_eq!(at(w, key), Some(&parse(&physical.to_string())));
                }
                close(at(w, "value.minimum.distance_m"), distance * scale);
                for (key, xyz, factor) in [
                    ("value.direction", direction, 1.),
                    ("value.minimum.source_m", from, scale),
                    ("value.minimum.target_m", to, scale),
                ] {
                    let coords = at(w, key).and_then(|v| v.array().ok()).unwrap_or_default();
                    assert_eq!(coords.len(), 3);
                    for (v, x) in coords.iter().zip(xyz) {
                        close(Some(v), x * factor);
                    }
                }
                c.finish()
            });
        }
    }
    Ok(())
}
