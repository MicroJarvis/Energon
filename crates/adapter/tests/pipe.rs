use energon_adapter::{
    condition::{Draft, Evidence, Reading},
    plan::{self, Argument, Code, Code::*, Error, Prepared, Step},
    registry::{Domain, Kind, Metric, Op},
    request,
    snapshot::{Context, Object, Screen, Selection},
};

const M: &str = r#"{"op":"on","args":["m1",4]}"#;
const G: &str = r#"{"op":"on","args":["g1",7]}"#;
const USE: &str = r#"{"op":"use","args":["s1"]}"#;
const DEL: &str = r#"{"op":"delete","args":[]}"#;
const MOVE: &str = r#"{"args":["1m"],"op":"move_x"}"#;
const PUBLISH: &str = r#"{"op":"publish_file","args":[]}"#;

fn scene() -> Context {
    Context {
        objects: [
            (
                "m1".into(),
                Object {
                    kind: Kind::Mesh,
                    rev: 4,
                    units_known: true,
                },
            ),
            (
                "g1".into(),
                Object {
                    kind: Kind::Gaussian,
                    rev: 7,
                    units_known: true,
                },
            ),
        ]
        .into(),
        selections: [(
            "s1".into(),
            Selection {
                session: "u1".into(),
                object: "g1".into(),
                rev: 7,
                domain: Domain::Splat,
                empty: false,
                screen: Some(Screen {
                    camera: "c1".into(),
                    view_rev: 2,
                    occluders: [("m1".into(), 4)].into(),
                }),
            },
        )]
        .into(),
        session: "u1".into(),
        views: [("c1".into(), 2)].into(),
        ..Context::default()
    }
}

fn error(code: Code, first_error_step: usize) -> Error {
    Error {
        code,
        first_error_step,
    }
}

fn pair(json: &str, pipe: &str, ctx: &Context) -> Result<Prepared, Error> {
    assert_eq!(plan::parse_pipe(pipe), plan::parse(json), "{pipe}");
    let from_json = plan::preflight(json, ctx);
    let from_pipe = plan::preflight_pipe(pipe, ctx);
    assert_eq!(from_pipe, from_json, "{pipe}");
    if let Ok(p) = &from_pipe {
        assert_eq!(p.plan.check(ctx).unwrap(), p.reads);
    }
    from_pipe
}

#[test]
fn full_clean_preview_and_screen_dependencies() {
    let ctx = scene();
    let select = r#"{"op":"select","args":["splat","opacity<0.05"]}"#;
    let fraction = r#"{"op":"assert","args":["fraction","<=",0.05]}"#;
    let invalid = r#"{"op":"assert","args":["invalid","==",0]}"#;
    let json = format!("[{G},{select},{fraction},{DEL},{invalid}]");
    let pipe = r#"g1@7 | select("splat","opacity<0.05") | assert("fraction","<=",0.05) | delete() | assert("invalid","==",0)"#;
    let clean = pair(&json, pipe, &ctx).unwrap();
    let request = request::preflight(
        "eval",
        &format!(r#"{{"p":{pipe:?},"strict":true,"key":"clean-7"}}"#),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        request,
        request::Request::Eval {
            key: "clean-7".into(),
            batch: clean
        }
    );
    pair(
        &format!("[{G},{select}]"),
        r#"g1@7|select("splat","opacity < 5e-2")"#,
        &ctx,
    )
    .unwrap();
    let json = format!("[{M},{G},{USE},{fraction},{DEL},{M}]");
    let pipe = " m1 @ 4\n|on ( \"g1\", 7 )| use(\"s1\") \t|assert(\"fraction\",\"<=\",5e-2)|delete( )|m1@4";
    let p = pair(&json, pipe, &ctx).unwrap();
    assert_eq!(
        p.reads
            .iter()
            .map(|r| (r.step, r.id.as_str(), r.rev))
            .collect::<Vec<_>>(),
        [
            (1, "m1", 4),
            (2, "g1", 7),
            (3, "c1", 2),
            (3, "m1", 4),
            (3, "s1", 7),
            (6, "m1", 4)
        ]
    );
    let mut stale = ctx;
    stale.views.clear();
    assert_eq!(pair(&json, pipe, &stale), Err(error(StaleView, 3)));
}

#[test]
fn strings_and_delimiters_survive_both_decoding_layers() {
    let json = r#"[{"op":"load","args":["椅|;,(]\\\".ply","mesh"]},{"op":"rename","args":["🚀;|)\n\t\"\\"]}]"#;
    let pipe = r#"load("椅|;,(]\\\".ply","mesh") | rename("\uD83D\uDE80;|)\n\t\"\\")"#;
    let ctx = scene();
    let p = pair(json, pipe, &ctx).unwrap();
    assert_eq!(
        plan::eval(&format!(r#"{{"key":"k","p":{pipe:?}}}"#), &ctx)
            .unwrap()
            .1,
        p
    );
    assert_eq!(
        p.plan.steps()[1].args,
        [Argument::Text("🚀;|)\n\t\"\\".into())]
    );
    let body = r#"[{"args":["] ) | ; \"["],"op":"rename"}]"#;
    pair(
        &format!(r#"[{M},{{"args":["vertices",">",0,{body}],"op":"when"}}]"#),
        &format!(r#"m1@4|when("vertices",">",0,{body})"#),
        &ctx,
    )
    .unwrap();
}

#[test]
fn closed_envelope_and_step_before_semantics() {
    for field in [
        r#""strict":false"#,
        r#""extra":1"#,
        r#""\u0070":[]"#,
        r#""key":"again""#,
    ] {
        for json in [
            format!(r#"{{"key":"k","p":"m1@4|publish_file()",{field}}}"#),
            format!(r#"{{{field},"p":"m1@4|publish_file()","key":"k"}}"#),
        ] {
            assert_eq!(plan::eval(&json, &scene()), Err(error(BadArgs, 1)));
        }
    }
    for pipe in [
        "m1@4|publish_file() suffix",
        r#"m1@4|assert("missing","==",0;)"#,
        r#"m1@4|when("vertices",">",0,[{"args":[],"op":"publish_file"}])!"#,
        "m1@4|g1@8 trailing",
    ] {
        assert_eq!(plan::preflight_pipe(pipe, &scene()), Err(error(BadArgs, 2)));
    }
    assert_eq!(
        plan::parse_pipe("m1@4|publish_file()|bad("),
        Err(error(NonAtomic, 2))
    );
}

#[test]
fn invalid_tokens_and_deep_input() {
    for pipe in [
        "",
        " \r\n",
        "|m1@4",
        "m1@4;move_x(1)",
        "m1@4 |",
        "m1@4||move_x(1)",
        "m1@4 move_x(1)",
        "on(m1,4)",
        "m0@4",
        "m01@4",
        "m1@0",
        "m1@-1",
        "m1@+1",
        "m1@4.0",
        "m1@4e0",
        "m1@04",
        "m1@18446744073709551616",
        "m1@4@5",
        "@4",
        "🚀@7",
        "m1@4|rename('x')",
        "m1@4|rename(\"x\n\")",
        r#"m1@4|rename("\uD800")"#,
        r#"m1@4|rename("\uDC00")"#,
        r#"m1@4|rename("\q")"#,
        r#"m1@4|rename("\u0000")"#,
        r#"m1@4|rename("x"|"y")"#,
        r#"m1@4|rename("x|)"#,
        r#"m1@4|rename("a",)"#,
        "m1@4|move_x((1))",
        "m1@4|move_x(1))",
        "m1@4|move_x(1|2)",
        "m1@4|move_x(1);",
        "m1@4|delete",
        "m1@4|unknown()",
        "m1@4|$(cmd)()",
        "m1@4|move_x(1+2)",
        r#"m1@4|when("vertices",">",0,[move_x(1)])"#,
        r#"m1@4|when("vertices",">",0,["move_x(1)"])"#,
    ] {
        assert_eq!(plan::parse_pipe(pipe).unwrap_err().code, BadArgs, "{pipe}");
    }
    let prefix = r#"{"args":["vertices",">",0,["#.repeat(10_000);
    let suffix = r#"]],"op":"when"}"#.repeat(10_000);
    let deep = format!(r#"m1@4|when("vertices",">",0,[{prefix}{MOVE}{suffix}])"#);
    assert_eq!(plan::parse_pipe(&deep), Err(error(BadArgs, 3)));
    let text = r#"m1@4|rename("椅子|;🚀\uD83D\uDE80\"\\")|move_x(1)"#;
    for (i, _) in text.char_indices() {
        let _ = plan::parse_pipe(&text[..i]);
    }
}

fn guard(body: &str) -> (String, String) {
    (
        format!(r#"[{M},{{"args":["vertices","<",0,[{body}]],"op":"when"}}]"#),
        format!(r#"m1@4|when("vertices","<",0,[{body}])"#),
    )
}

#[test]
fn every_branch_is_checked_before_any_write() {
    for (child, code) in [
        (M, BadArgs),
        (r#"{"op":"load","args":["x","mesh"]}"#, BadArgs),
        (
            r#"{"op":"when","args":["vertices",">",0,[{"op":"move_x","args":[1]}]]}"#,
            BadArgs,
        ),
        (r#"{"op":"assert","args":["missing","==",0]}"#, Unsupported),
        (
            r#"{"op":"assert","args":["vertices","==",0],"\u006fp":"assert"}"#,
            BadArgs,
        ),
        (r#"{"op":"move_x","args":[NaN]}"#, BadArgs),
        (r#"{"op":"typo","args":[]}"#, BadArgs),
        (PUBLISH, NonAtomic),
    ] {
        let (json, pipe) = guard(&format!("{MOVE},{child}"));
        assert_eq!(pair(&json, &pipe, &scene()), Err(error(code, 4)));
    }
    let (json, pipe) = guard("");
    assert_eq!(pair(&json, &pipe, &scene()), Err(error(BadArgs, 2)));
    for count in [64, 65] {
        let (json, pipe) = guard(&vec![MOVE; count - 2].join(","));
        for (j, p) in [
            (json, pipe),
            (
                format!("[{M}{}]", format!(",{MOVE}").repeat(count - 1)),
                format!("m1@4{}", "|move_x(1)".repeat(count - 1)),
            ),
        ] {
            let result = pair(&j, &p, &scene());
            if count == 64 {
                assert_eq!(result.unwrap().plan.steps().len(), 64);
            } else {
                assert_eq!(result, Err(error(BadArgs, 65)));
            }
        }
    }
    let (json, pipe) = guard(&format!("{PUBLISH}{}", format!(",{MOVE}").repeat(64)));
    assert_eq!(pair(&json, &pipe, &scene()), Err(error(NonAtomic, 3)));
}

#[test]
fn typed_tolerances_are_closed_and_never_implicitly_relaxed() {
    let ctx = scene();
    for (metric, token) in [
        ("volume_loss", "1.000000000000000001"),
        ("volume_loss", "-0.1"),
        ("volume_loss", "1e-19"),
        ("volume_loss", r#""5%""#),
        ("vertices", "18446744073709551616"),
        ("vertices", "1.0"),
        ("deviation_max", r#""-1mm""#),
        ("deviation_max", r#""1parsec""#),
        ("deviation_max", r#""1e308km""#),
        ("deviation_max", r#""1e309mm""#),
        ("deviation_max", r#""1e-325km""#),
        ("deviation_max", r#""2e-321mm""#),
        ("deviation_max", r#""5e-324in""#),
        ("deviation_max", r#""01ft""#),
        ("deviation_max", r#""1e+mm""#),
        ("deviation_max", r#""9 mm""#),
        ("deviation_max", "1e309"),
        ("deviation_max", "1e-999"),
        ("deviation_max", "NaN"),
        ("deviation_max", "Infinity"),
        ("deviation_max", "null"),
        ("deviation_max", "true"),
        ("deviation_max", "0,0.1"),
    ] {
        let args = format!(r#""{metric}","<=",{token}"#);
        for (op, tail) in [("assert", String::new()), ("when", format!(",[{MOVE}]"))] {
            let json = format!(r#"[{M},{{"op":"{op}","args":[{args}{tail}]}}]"#);
            let pipe = format!("m1@4|{op}({args}{tail})");
            assert_eq!(pair(&json, &pipe, &ctx), Err(error(BadArgs, 2)));
        }
    }
    for (metric, limit) in [
        ("volume_loss", "0"),
        ("volume_loss", "1"),
        ("volume_loss", "1e-18"),
        ("vertices", "18446744073709551615"),
        ("deviation_max", r#""0.2mm""#),
    ] {
        let args = format!(r#""{metric}","<=",{limit}"#);
        pair(
            &format!(r#"[{M},{{"op":"assert","args":[{args}]}}]"#),
            &format!("m1@4|assert({args})"),
            &ctx,
        )
        .unwrap();
    }
    for (metric, code) in [
        (r#""missing""#, Unsupported),
        (r#""wall_min""#, Unsupported),
        ("null", BadArgs),
        (r#""""#, BadArgs),
    ] {
        let args = format!(r#"{metric},"==",0"#);
        for (op, tail) in [("assert", String::new()), ("when", format!(",[{MOVE}]"))] {
            assert_eq!(
                pair(
                    &format!(r#"[{M},{{"op":"{op}","args":[{args}{tail}]}}]"#),
                    &format!("m1@4|{op}({args}{tail})"),
                    &ctx
                ),
                Err(error(code, 2))
            );
        }
    }
}

#[test]
fn equivalent_lengths_preserve_guard_writes_and_first_error() {
    struct Offset(f64);
    impl Draft for Offset {
        fn apply(&mut self, _: usize, step: &Step) -> Result<(), Code> {
            match (step.command.op, &step.args[..]) {
                (Op::On, _) => (),
                (Op::MoveX, [Argument::Metres(dx)]) => self.0 += dx,
                _ => return Err(Unsupported),
            }
            Ok(())
        }

        fn measure(&self, metric: &Metric) -> Result<Evidence, Code> {
            assert_eq!(metric.name, "deviation_max");
            Ok(Evidence::Exact(Reading::Metres(self.0)))
        }
    }

    let ctx = scene();
    let limit = 0.009_f64;
    let above = limit.next_up();
    for (op, tail) in [("assert", String::new()), ("when", format!(",[{MOVE}]"))] {
        let json = format!(r#"[{M},{{"op":"{op}","args":["deviation_max","<=","0.009m"{tail}]}}]"#);
        for length in ["9mm", "9.00E-3m", "90e-2cm", "9e+3µm", "0.000009km"] {
            let pipe = format!(r#"m1@4|{op}("deviation_max","<=","{length}"{tail})"#);
            for ready in [
                pair(&json, &pipe, &ctx).unwrap(),
                plan::preflight(&json, &ctx).unwrap(),
            ] {
                let at_limit = ready.stage(Offset(limit)).unwrap();
                assert!(at_limit.skipped.is_empty());
                let over_limit = ready.stage(Offset(above));
                if op == "when" {
                    assert_eq!(at_limit.draft.0, limit + 1.);
                    let skipped = over_limit.unwrap();
                    assert_eq!(skipped.skipped, [3]);
                    assert_eq!(skipped.draft.0, above);
                } else {
                    assert_eq!(over_limit.err(), Some(error(AssertFailed, 2)));
                }
            }
        }
    }
}

#[test]
fn equivalent_lengths_share_distance_predicate_and_tint_bounds() {
    let ctx = scene();
    let json = format!(
        r#"[{M},{{"op":"select","args":["vertex","x>=-0.3048m"]}},
            {{"op":"move_x","args":["selection",0.009]}},
            {G},{{"op":"tint","args":[0.009,0.009,1,1]}}]"#
    );
    let pipe = r#"m1@4|select("vertex","x>=-1.2E1inches")|move_x("selection","9000um")
                   |g1@7|tint("9mm","0.009m",1,1)"#;
    pair(&json, pipe, &ctx).unwrap();

    for (length, metres) in [
        ("1foot", "0.3048"),
        ("-3.0e+0ft", "-0.9144"),
        (
            "12.0000000000000010000000000000000000000000in",
            "0.3048000000000000254",
        ),
        ("1.7976931348623157e305km", "1.7976931348623157e308"),
        ("3e-321mm", "5e-324"),
        ("-0e9999999999999999999999feet", "-0"),
        // Halfway between 1 and its successor, then just above the tie.
        (
            "1.00000000000000011102230246251565404236316680908203125e3mm",
            "1",
        ),
        (
            "1.00000000000000011102230246251565404236316680908203126e3mm",
            "1.0000000000000002",
        ),
    ] {
        let json = format!(r#"[{M},{{"op":"move_x","args":[{metres}]}}]"#);
        let pipe = format!(r#"m1@4|move_x("{length}")"#);
        pair(&json, &pipe, &ctx).unwrap();
    }
}

// The draft exposes a changing count. Assertions inside and after the branch
// must observe the same working state, with no second execution of the body.
#[derive(Debug, Default, PartialEq)]
struct Changes {
    selected: Option<u64>,
    deleted: u64,
    writes: Vec<usize>,
}

impl Draft for Changes {
    fn apply(&mut self, index: usize, step: &Step) -> Result<(), Code> {
        match step.command.op {
            Op::On => self.selected = None,
            Op::Use => self.selected = Some(1),
            Op::Delete => {
                self.deleted += self.selected.take().ok_or(BadArgs)?;
                self.writes.push(index);
            }
            _ => return Err(Unsupported),
        }
        Ok(())
    }

    fn measure(&self, metric: &Metric) -> Result<Evidence, Code> {
        Ok(Evidence::Exact(match metric.name {
            "fraction" => Reading::Ratio {
                numerator: self.selected.ok_or(BadArgs)?,
                denominator: 20,
            },
            "changed" => Reading::Count(self.deleted),
            _ => return Err(Unsupported),
        }))
    }
}

#[test]
fn true_false_unknown_and_failed_assertions_keep_flat_positions() {
    let ctx = scene();
    for (cmp, inside, after, expected) in [
        ("<=", 1, 1, Ok((vec![4], vec![]))),
        ("<", 1, 0, Ok((vec![], vec![4, 5]))),
        ("<=", 0, 1, Err(error(AssertFailed, 5))),
        ("<", 1, 1, Err(error(AssertFailed, 6))),
    ] {
        let body = format!(r#"[{DEL},{{"op":"assert","args":["changed","==",{inside}]}}]"#);
        let args = format!(r#""fraction","{cmp}",0.05,{body}"#);
        let json = format!(
            r#"[{G},{USE},{{"op":"when","args":[{args}]}},{{"op":"assert","args":["changed","==",{after}]}}]"#
        );
        let pipe = format!(r#"g1@7|use("s1")|when({args})|assert("changed","==",{after})"#);
        for ready in [
            pair(&json, &pipe, &ctx).unwrap(),
            plan::preflight(&json, &ctx).unwrap(),
        ] {
            let actual = ready
                .stage(Changes::default())
                .map(|s| (s.draft.writes, s.skipped));
            assert_eq!(actual, expected);
        }
    }
    for (op, tail) in [("assert", String::new()), ("when", format!(",[{DEL}]"))] {
        let args = format!(r#""invalid","==",0{tail}"#);
        let json = format!(r#"[{G},{USE},{{"op":"{op}","args":[{args}]}}]"#);
        let pipe = format!(r#"g1@7|use("s1")|{op}({args})"#);
        let ready = pair(&json, &pipe, &ctx).unwrap();
        assert_eq!(
            ready.stage(Changes::default()).err(),
            Some(error(Unsupported, 3))
        );
    }
}

#[test]
fn empty_preview_can_skip_but_never_widens() {
    let mut ctx = scene();
    ctx.selections.get_mut("s1").unwrap().empty = true;
    let args = format!(r#""fraction",">",0,[{DEL}]"#);
    let json = format!(r#"[{G},{USE},{{"op":"when","args":[{args}]}}]"#);
    let pipe = format!(r#"g1@7|use("s1")|when({args})"#);
    struct Empty;
    impl Draft for Empty {
        fn apply(&mut self, _: usize, step: &Step) -> Result<(), Code> {
            match step.command.op {
                Op::On | Op::Use => Ok(()),
                Op::Delete => Err(EmptySelection),
                _ => Err(Unsupported),
            }
        }
        fn measure(&self, _: &Metric) -> Result<Evidence, Code> {
            Ok(Evidence::Exact(Reading::Ratio {
                numerator: 0,
                denominator: 1,
            }))
        }
    }
    let ready = pair(&json, &pipe, &ctx).unwrap();
    assert_eq!(ready.stage(Empty).unwrap().skipped, [4]);
    let ready = pair(&json.replace('>', "=="), &pipe.replace('>', "=="), &ctx).unwrap();
    assert_eq!(ready.stage(Empty).err(), Some(error(EmptySelection, 4)));
}

#[test]
fn dotted_commands_and_conditional_reads_follow_the_registry() {
    let ctx = scene();
    let body = format!(r#"[{USE},{{"op":"gs.opacity","args":["selection",0.1]}}]"#);
    let json = format!(
        r#"[{G},{{"op":"when","args":["splats","<",0,{body}]}},{M},{{"op":"mesh.simplify","args":[100]}},{{"op":"assert","args":["deviation_max","<=","1mm"]}}]"#
    );
    let pipe = format!(
        r#"g1@7|when("splats","<",0,{body})|m1@4|mesh.simplify(100)|assert("deviation_max","<=",0.001)"#
    );
    let p = pair(&json, &pipe, &ctx).unwrap();
    assert_eq!(
        p.reads.iter().map(|r| r.step).collect::<Vec<_>>(),
        [1, 3, 3, 3, 5]
    );
    let mut stale = ctx;
    stale.selections.clear();
    assert_eq!(pair(&json, &pipe, &stale), Err(error(StaleSelection, 3)));
    let mut unknown_units = scene();
    unknown_units.objects.get_mut("m1").unwrap().units_known = false;
    assert_eq!(
        pair(&json, &pipe, &unknown_units),
        Err(error(UnitUnknown, 7))
    );
}

#[test]
fn sampled_methods_reject_mislabeled_cached_readings() -> Result<(), Error> {
    struct Cached;
    impl Draft for Cached {
        fn apply(&mut self, _: usize, _: &Step) -> Result<(), Code> {
            Ok(())
        }
        fn measure(&self, _: &Metric) -> Result<Evidence, Code> {
            Ok(Evidence::Exact(Reading::Metres(1.)))
        }
    }
    let ctx = scene();
    for name in ["wall_min_m", "hausdorff_max"] {
        let json = format!(r#"[{M},{{"op":"assert","args":["{name}","==","1m"]}}]"#);
        let pipe = format!(r#"m1@4|assert("{name}","==","1m")"#);
        let ready = pair(&json, &pipe, &ctx)?;
        assert_eq!(ready.stage(Cached).err(), Some(error(Indeterminate, 2)));
    }
    Ok(())
}
