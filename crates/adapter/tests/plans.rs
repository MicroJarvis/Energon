use energon_adapter::{
    plan::{self, Argument, Builder, Code::*, Error, preflight},
    registry::{self, Domain, Kind, Scope, Target},
    request,
    snapshot::{Context, Dependency, Object, Screen, Selection},
};

const M: &str = r#"{"op":"on","args":["m1",4]}"#;
const G: &str = r#"{"op":"on","args":["g1",7]}"#;
const MOVE: &str = r#"{"op":"move_x","args":["1m"]}"#;
const USE: &str = r#"{"op":"use","args":["s1"]}"#;
const DEL: &str = r#"{"op":"delete","args":[]}"#;
const PUBLISH: &str = r#"{"op":"publish_file","args":[]}"#;
const CHECK: &str = r#"{"op":"assert","args":["vertices","==",4]}"#;

fn scene() -> Context {
    Context {
        session: "u1".into(),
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
                screen: None,
            },
        )]
        .into(),
        views: [("c1".into(), 2)].into(),
        ..Context::default()
    }
}

fn batch(items: &[&str]) -> String {
    format!("[{}]", items.join(","))
}
fn when(body: &str) -> String {
    format!(r#"{{"op":"when","args":["vertices",">",0,{body}]}}"#)
}
fn reject(p: &str, code: plan::Code, step: usize) {
    assert_eq!(
        preflight(p, &scene()).unwrap_err(),
        Error {
            code,
            first_error_step: step
        },
        "{p}"
    );
}

#[test]
fn registry_is_discoverable_and_unambiguous() {
    for c in registry::COMMANDS {
        assert!(std::ptr::eq(
            c,
            registry::lookup(c.name, c.parameters.len()).unwrap()
        ));
        assert!(registry::topic(c.topic).any(|item| item == c));
    }
    assert_eq!(
        registry::lookup("delete", 0).unwrap().scope,
        Scope::Selection
    );
    assert_eq!(registry::lookup("on", 2).unwrap().target, Target::Mixed);
    assert!(!registry::lookup("publish_file", 0).unwrap().reversible);
    assert_eq!(registry::topic("unregistered").count(), 0);
}

#[test]
fn both_frontends_share_normalization_and_validation() {
    let ctx = scene();
    let p = format!(r#"[{M},{{"args":["100cm"],"op":"move_x"}},{CHECK}]"#);
    let direct = preflight(&p, &ctx).unwrap();
    let built = Builder::new(&ctx)
        .push("on", r#"["m1",4]"#)
        .unwrap()
        .push("move_x", "[1]")
        .unwrap()
        .push("assert", r#"["vertices","==",4]"#)
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(direct, built);
    assert_eq!(direct.plan, plan::parse(&p).unwrap());
    assert_eq!(direct.reads, direct.plan.check(&ctx).unwrap());
    let err = Builder::new(&ctx)
        .push("on", r#"["m1",4]"#)
        .unwrap()
        .push("move_x", r#"["1parsec"]"#)
        .err()
        .unwrap();
    assert_eq!(
        err,
        Error {
            code: BadArgs,
            first_error_step: 2
        }
    );
}

#[test]
fn eval_envelope_and_unicode_are_closed() {
    let ctx = scene();
    assert_eq!(
        plan::eval(r#"{"key":"a","p":"g1@7"}"#, &ctx).unwrap().1,
        preflight(&batch(&[G]), &ctx).unwrap()
    );
    let p = format!(r#"[{M},{{"op":"rename","args":["\uD83D\uDE80|椅子\n\""]}}]"#);
    let (key, ready) =
        plan::eval(&format!(r#"{{"strict":true,"p":{p},"key":"k"}}"#), &ctx).unwrap();
    assert_eq!(key, "k");
    assert_eq!(
        ready.plan.steps()[1].args,
        [Argument::Text("🚀|椅子\n\"".into())]
    );
    for input in [
        r#"{"key":"a","p":[]}"#,
        r#"{"key":"","p":[]}"#,
        r#"{"key":"a"}"#,
        r#"{"p":[{"op":"on","args":["g1",7]}]}"#,
        r#"{"key":"a","p":"g1@0"}"#,
        r#"{"key":"a","p":[{"op":"on","args":["g1",7]}],"strict":false}"#,
        r#"{"key":"a","p":[{"op":"on","args":["g1",7]}],"output":{}}"#,
        r#"{"key":"a","p":[{"op":"on","args":["g1",7]}],"\u006bey":"b"}"#,
    ] {
        assert_eq!(
            plan::eval(input, &ctx).unwrap_err(),
            Error {
                code: BadArgs,
                first_error_step: 1
            }
        );
    }
}

fn long_body(first: &str) -> String {
    let mut children = [MOVE; 63];
    children[0] = first;
    batch(&children)
}

fn tint_key_orders(body: &str) {
    let args = format!(r#"["vertices",">",0,{body}]"#);
    for op in [
        format!(r#"{{"op":"tint","args":{args}}}"#),
        format!(r#"{{"args":{args},"op":"tint"}}"#),
    ] {
        reject(&batch(&[M, &op]), BadArgs, 2);
    }
}

#[test]
fn tint_never_compiles_a_conditional_body() {
    tint_key_orders(&batch(&[PUBLISH]));
    tint_key_orders(&long_body(PUBLISH));
}

#[test]
fn tint_never_counts_array_elements_as_steps() {
    tint_key_orders(&long_body(MOVE));
}

#[test]
fn closed_step_precedes_child_failures() {
    let args = format!(r#"["vertices",">",0,{}]"#, long_body(PUBLISH));
    for key in [
        r#""extra":1"#,
        r#""op":"when""#,
        r#""\u006fp":"when""#,
        r#""args":[]"#,
        r#""arg\u0073":[]"#,
    ] {
        for op in [
            format!(r#"{{{key},"op":"when","args":{args}}}"#),
            format!(r#"{{"op":"when","args":{args},{key}}}"#),
            format!(r#"{{"args":{args},{key},"op":"when"}}"#),
        ] {
            reject(&batch(&[M, &op]), BadArgs, 2);
        }
    }
    reject(&format!(r#"[{M},{{"args":{args}}}]"#), BadArgs, 2);
}

fn invalid_envelope(json: &str) {
    assert_eq!(
        plan::eval(json, &scene()).unwrap_err(),
        Error {
            code: BadArgs,
            first_error_step: 1
        },
        "{json}"
    );
}

#[test]
fn strict_precedes_batch_failures_in_both_orders() {
    let p = batch(&[M, PUBLISH]);
    invalid_envelope(&format!(r#"{{"strict":false,"key":"k","p":{p}}}"#));
    invalid_envelope(&format!(r#"{{"key":"k","p":{p},"strict":false}}"#));
}

#[test]
fn complete_eval_envelope_precedes_batch_failures() {
    for p in [
        batch(&[M, PUBLISH]),
        batch(&[G, MOVE]),
        batch(&[M, &when(&long_body(PUBLISH))]),
    ] {
        invalid_envelope(&format!(r#"{{"p":{p}}}"#));
        invalid_envelope(&format!(r#"{{"p":{p},"key":""}}"#));
        invalid_envelope(&format!(r#"{{"p":{p},"key":false}}"#));
        invalid_envelope(&format!(r#"{{"p":{p},"key":"k"}} trailing"#));
        for field in [
            r#""unknown":null"#,
            r#""key":"k""#,
            r#""\u006bey":"k""#,
            r#""p":[]"#,
            r#""\u0070":[]"#,
            r#""stric\u0074":true"#,
        ] {
            invalid_envelope(&format!(r#"{{"key":"k","strict":true,"p":{p},{field}}}"#));
        }
    }
}

#[test]
fn reordered_valid_envelopes_preserve_guard_and_child_positions() {
    let ctx = scene();
    let rename = r#"{"args":["椅子 ] [ } \" \\ "],"op":"rename"}"#;
    let body = batch(&[rename, MOVE]);
    let reversed = format!(r#"{{"args":["vertices",">",0,{body}],"op":"when"}}"#);
    let p = batch(&[M, &reversed]);
    let front = format!(r#"{{"p":{p},"strict":true,"key":"k"}}"#);
    let back = format!(r#"{{"key":"k","p":{}}}"#, batch(&[M, &when(&body)]));
    let ready = plan::eval(&front, &ctx).unwrap();
    assert_eq!(ready, plan::eval(&back, &ctx).unwrap());
    assert_eq!(ready.1.plan.steps().len(), 4);
    for (p, code, step) in [
        (String::from("[]"), BadArgs, 1),
        (batch(&[M, &when(&long_body(MOVE))]), BadArgs, 65),
        (batch(&[M, &when(&long_body(PUBLISH))]), NonAtomic, 3),
        (batch(&[M, &when(&batch(&[MOVE, PUBLISH]))]), NonAtomic, 4),
        (
            batch(&[M, &when(&batch(&[MOVE, r#"{"op":"move_x","args":[NaN]}"#]))]),
            BadArgs,
            4,
        ),
        (
            batch(&[M, &when(&batch(&[MOVE, &when(&body)]))]),
            BadArgs,
            4,
        ),
    ] {
        let json = format!(r#"{{"p":{p},"key":"k"}}"#);
        assert_eq!(
            plan::eval(&json, &ctx).unwrap_err(),
            Error {
                code,
                first_error_step: step
            }
        );
    }
    let full = batch(&[M, &when(&batch(&[MOVE; 62]))]);
    assert_eq!(
        plan::eval(&format!(r#"{{"p":{full},"key":"k"}}"#), &ctx)
            .unwrap()
            .1
            .plan
            .steps()
            .len(),
        64
    );
}

#[test]
fn deep_input_does_not_recurse_through_deferred_arrays() {
    let deep = format!("{}0{}", "[".repeat(10_000), "]".repeat(10_000));
    let p = format!(r#"[{M},{{"args":[{deep}],"op":"move_x"}}]"#);
    reject(&p, BadArgs, 2);
    let json = format!(r#"{{"p":{p},"key":"k"}}"#);
    assert_eq!(
        plan::eval(&json, &scene()).unwrap_err(),
        Error {
            code: BadArgs,
            first_error_step: 2
        }
    );
    invalid_envelope(&format!(r#"{{"p":{p},"strict":false,"key":"k"}}"#));

    // Reach the depth guard in the strict child parser too. V1 allows
    // steps inside when but forbids a second when inside that body.
    let prefix = r#"{"args":["vertices",">",0,["#.repeat(10_000);
    let suffix = r#"]],"op":"when"}"#.repeat(10_000);
    let malicious = format!("[{M},{prefix}{MOVE}{suffix}]");
    reject(&malicious, BadArgs, 3);
}

#[test]
fn syntax_duplicates_unknown_fields_and_numbers_are_local() {
    for op in [
        r#"{"op":"typo","args":[]}"#,
        r#"{"op":"move_x","args":[1],"other":0}"#,
        r#"{"op":"move_x","args":[1],"\u006fp":"move_x"}"#,
        r#"{"op":"move_x","args":[1],"args":[2]}"#,
        r#"{"op":"move_x","args":{"distance":"1m"}}"#,
        r#"{"op":"move_x","args":[{"x":1,"x":2}]}"#,
        r#"{"op":"move_x","args":[1],}"#,
        r#"{"op":5,"args":[]}"#,
        r#"{"op":"rename","args":["\uD800"]}"#,
        r#"{"op":"rename","args":["\uDFFF"]}"#,
        r#"{"op":"rename","args":["\q"]}"#,
        r#"{"op":"rename","args":["\u+123"]}"#,
        r#"{"op":"assert","args":["vertices","==",3.0]}"#,
        r#"{"op":"assert","args":["vertices","=",3]}"#,
        r#"{"op":"rename"}"#,
        "null",
        "[]",
        "{",
        "",
    ] {
        reject(&batch(&[M, MOVE, op]), BadArgs, 3);
    }
    for arg in [
        "null",
        "true",
        "NaN",
        "-Infinity",
        "1e999",
        "1e-9999",
        "0x1",
        "1.",
        "01",
        "+1",
        ".1",
        "1e",
        "--2",
        "1,",
        "1,2",
        "1,2,3",
        "\"1e308km\"",
        "\"1parsec\"",
        "\"1\"",
        "\"NaNm\"",
        "\" 1m\"",
    ] {
        reject(
            &format!(r#"[{M},{{"op":"move_x","args":[{arg}]}}]"#),
            BadArgs,
            2,
        );
    }
    for p in ["", "{}", "[]", "[1]", "[ ]x", "\u{FEFF}[]", "[\u{b}]"] {
        reject(p, BadArgs, 1);
    }
    let deep = format!("{}0{}", "[".repeat(1000), "]".repeat(1000));
    reject(
        &format!(r#"[{M},{{"op":"move_x","args":[{deep}]}}]"#),
        BadArgs,
        2,
    );
}

#[test]
fn first_error_moves_with_prefix_and_no_prefix_is_issued() {
    let ctx = scene();
    let before = ctx.clone();
    let mut issued = 0;
    for count in [0, 1, 5, 61] {
        let mut items = vec![M];
        items.extend(vec![MOVE; count]);
        items.extend([PUBLISH, "{"]);
        reject(&batch(&items), NonAtomic, count + 2);
        items.reverse();
        reject(&batch(&items), BadArgs, 1);
    }
    let mut items = vec![M];
    items.extend(vec![MOVE; 62]);
    items.push(PUBLISH);
    let result = preflight(&batch(&items), &ctx).inspect(|p| issued += p.plan.steps().len());
    assert_eq!(
        result.unwrap_err(),
        Error {
            code: NonAtomic,
            first_error_step: 64
        }
    );
    assert_eq!(issued, 0);
    assert_eq!(ctx, before);
    let stale = r#"{"op":"on","args":["m1",3]}"#;
    reject(&batch(&[M, MOVE, stale, PUBLISH]), StaleRev, 3);
    reject(&batch(&[M, MOVE, PUBLISH, stale]), NonAtomic, 3);
}

#[test]
fn count_includes_guard_and_each_child() {
    let ctx = scene();
    let mut items = vec![M];
    items.extend(vec![MOVE; 63]);
    assert_eq!(
        preflight(&batch(&items), &ctx).unwrap().plan.steps().len(),
        64
    );
    items.push(MOVE);
    reject(&batch(&items), BadArgs, 65);
    let full = when(&batch(&[MOVE; 62]));
    assert_eq!(
        preflight(&batch(&[M, &full]), &ctx)
            .unwrap()
            .plan
            .steps()
            .len(),
        64
    );
    reject(&batch(&[M, &full, CHECK]), BadArgs, 65);
    reject(&batch(&[M, &when(&batch(&[MOVE; 63]))]), BadArgs, 65);
    reject(&batch(&[M, &when("[]")]), BadArgs, 2);
    reject(
        &batch(&[M, &when(&batch(&[MOVE, MOVE])), PUBLISH]),
        NonAtomic,
        5,
    );
}

#[test]
fn conditional_checks_even_unexecuted_operations() {
    let conditional = when(&batch(&[MOVE, PUBLISH]));
    reject(&batch(&[M, MOVE, &conditional]), NonAtomic, 5);
    let unknown = r#"{"op":"move_x","args":[1],"extra":{}}"#;
    let duplicate = r#"{"op":"move_x","args":[1],"args":[2]}"#;
    let invalid = r#"{"op":"move_x","args":[NaN]}"#;
    for child in [
        M,
        G,
        unknown,
        duplicate,
        invalid,
        &when(&batch(&[MOVE])),
        r#"{"op":"load","args":["x","mesh"]}"#,
    ] {
        reject(&batch(&[M, &when(&batch(&[CHECK, child]))]), BadArgs, 4);
    }
    reject(
        &batch(&[M, &when(&batch(&[PUBLISH, duplicate]))]),
        NonAtomic,
        3,
    );
    reject(
        &batch(&[M, &when(&batch(&[PUBLISH, invalid]))]),
        NonAtomic,
        3,
    );
    let sel = r#"{"op":"select","args":["vertex","x>0m"]}"#;
    reject(&batch(&[M, &when(&batch(&[sel])), DEL]), BadArgs, 4);
    reject(&batch(&[M, sel, &when(&batch(&[DEL])), DEL]), BadArgs, 5);
}

#[test]
fn target_domains_and_selection_lifecycle() {
    let ctx = scene();
    let select = r#"{"op":"select","args":["splat","opacity<0.05"]}"#;
    let fraction = r#"{"op":"assert","args":["fraction","<=",0.05]}"#;
    let valid = batch(&[
        G,
        select,
        fraction,
        DEL,
        r#"{"op":"assert","args":["invalid","==",0]}"#,
    ]);
    assert!(preflight(&valid, &ctx).is_ok());
    reject(&batch(&[MOVE]), BadArgs, 1);
    reject(&batch(&[G, MOVE]), BadArgs, 2);
    reject(&batch(&[M, select]), BadArgs, 2);
    reject(&batch(&[M, USE]), StaleSelection, 2);
    reject(&batch(&[G, CHECK]), BadArgs, 2);
    reject(&batch(&[G, fraction]), BadArgs, 2);
    reject(&batch(&[G, USE, G, DEL]), BadArgs, 4);
    reject(&batch(&[G, USE, DEL, DEL]), BadArgs, 4);
    reject(&batch(&[G, USE, DEL, M, G, USE]), StaleSelection, 6);
    let load = r#"{"op":"load","args":["chair.ply","gs"]}"#;
    let ready = preflight(&batch(&[M, load, select, DEL]), &ctx).unwrap();
    assert_eq!(ready.reads.len(), 1);
    reject(&batch(&[G, USE, load, DEL]), BadArgs, 4);
    reject(&batch(&[load, USE]), StaleSelection, 2);
    for args in [
        r#""mesh","opacity<1""#,
        r#""splat","opacity<1.1""#,
        r#""splat","x>1""#,
        r#""splat","eval()""#,
        r#""splat","opacity<1 || shell()""#,
    ] {
        reject(
            &format!(r#"[{G},{{"op":"select","args":[{args}]}}]"#),
            BadArgs,
            2,
        );
    }
}

#[test]
fn pins_reject_invalid_or_stale_references() {
    for args in [
        r#""m0",4"#,
        r#""m01",4"#,
        r#""m+1",4"#,
        r#""x1",4"#,
        r#""m1",0"#,
        r#""m1",-1"#,
        r#""g1",7e0"#,
        r#""g1",true"#,
        r#""g1",18446744073709551616"#,
    ] {
        reject(
            &format!(r#"[{G},{{"op":"on","args":[{args}]}}]"#),
            BadArgs,
            2,
        );
    }
    reject(r#"[{"op":"on","args":["m2",4]}]"#, StaleRev, 1);
    reject(
        &batch(&[G, r#"{"op":"use","args":["s7"]}"#]),
        StaleSelection,
        2,
    );
    reject(&batch(&[G, r#"{"op":"use","args":["g1"]}"#]), BadArgs, 2);
    let mut ctx = scene();
    ctx.objects.get_mut("m1").unwrap().rev = u64::MAX;
    let max = r#"[{"op":"on","args":["m1",18446744073709551615]}]"#;
    assert_eq!(preflight(max, &ctx).unwrap().reads[0].rev, u64::MAX);
    for field in 0..4 {
        let mut ctx = scene();
        let s = ctx.selections.get_mut("s1").unwrap();
        match field {
            0 => s.domain = Domain::Face,
            1 => s.session = "other".into(),
            2 => s.rev = 6,
            _ => s.rev = 8,
        }
        assert_eq!(
            preflight(&batch(&[G, USE]), &ctx).unwrap_err().code,
            StaleSelection
        );
    }
}

#[test]
fn ordered_read_set_includes_visibility_and_repeated_pins() {
    let mut ctx = scene();
    ctx.selections.get_mut("s1").unwrap().screen = Some(Screen {
        camera: "c1".into(),
        view_rev: 2,
        occluders: [("m1".into(), 4)].into(),
    });
    let p = preflight(&batch(&[G, USE, M, G]), &ctx).unwrap();
    assert_eq!(
        p.reads
            .iter()
            .map(|r| (r.step, r.id.as_str(), r.rev))
            .collect::<Vec<_>>(),
        [
            (1, "g1", 7),
            (2, "c1", 2),
            (2, "m1", 4),
            (2, "s1", 7),
            (3, "m1", 4),
            (4, "g1", 7)
        ]
    );
    assert_eq!(p.reads[1].dependency, Dependency::View);
    assert_eq!(p.reads[3].dependency, Dependency::Selection);
    ctx.objects.get_mut("m1").unwrap().rev += 1;
    assert_eq!(
        p.plan.check(&ctx).unwrap_err(),
        Error {
            code: StaleRev,
            first_error_step: 2
        }
    );
    ctx.views.clear();
    assert_eq!(
        p.plan.check(&ctx).unwrap_err(),
        Error {
            code: StaleView,
            first_error_step: 2
        }
    );
    assert_eq!(preflight(&batch(&[G]), &ctx).unwrap().reads.len(), 1);
}

#[test]
fn numeric_bounds_and_unrounded_ratios() {
    let mut ctx = scene();
    let ratio = |x: &str| format!(r#"[{G},{USE},{{"op":"assert","args":["fraction","<=",{x}]}}]"#);
    let ready = preflight(&ratio("5e-2"), &ctx).unwrap();
    assert_eq!(
        ready.plan.steps()[2].args[2],
        Argument::Ratio {
            numerator: 5,
            denominator: 100
        }
    );
    assert_eq!(ready, preflight(&ratio("0.0500"), &ctx).unwrap());
    for good in ["0", "1", "1e-18", "0.999999999999999999"] {
        preflight(&ratio(good), &ctx).unwrap();
    }
    for bad in ["1.000000000000000001", "-0.01", "1e-19", "\"5%\""] {
        reject(&ratio(bad), BadArgs, 3);
    }
    for op in [
        r#"{"op":"mesh.simplify","args":[4294967296]}"#,
        r#"{"op":"mesh.simplify","args":[0]}"#,
        r#"{"op":"assert","args":["deviation_max","<=","-1mm"]}"#,
        r#"{"op":"assert","args":["vertices","==",18446744073709551616]}"#,
    ] {
        reject(&batch(&[M, op]), BadArgs, 2);
    }
    for op in [
        r#"{"op":"gs.opacity","args":["selection",0.1]}"#,
        r#"{"op":"gs.opacity","args":["scene",1]}"#,
        r#"{"op":"gs.opacity","args":["whole",1.1]}"#,
        r#"{"op":"tint","args":[3,2,0.1,1]}"#,
        r#"{"op":"tint","args":[2,3,-1,0]}"#,
    ] {
        reject(&batch(&[G, op]), BadArgs, 2);
    }
    reject(
        &batch(&[G, r#"{"op":"assert","args":["unknown","==",0]}"#]),
        Unsupported,
        2,
    );
    ctx.objects.get_mut("m1").unwrap().units_known = false;
    assert_eq!(
        preflight(&batch(&[M, MOVE]), &ctx).unwrap_err().code,
        UnitUnknown
    );
}

#[test]
fn closed_tx_output_and_inspect_requests() {
    let ctx = scene();
    for (tool, args) in [
        (
            "tx",
            r#"{"key":"k","head":"t9","action":"redo","extra":true}"#,
        ),
        ("tx", r#"{"key":"k","head":"s9","action":"undo"}"#),
        ("tx", r#"{"key":"k","head":"t9","action":"edit"}"#),
        ("inspect", r#"{"q":{"extra":1}}"#),
        (
            "output",
            r#"{"key":"k","kind":"export","at":{"m1":4},"q":{"path":"a","verify":"gs-v1"}}"#,
        ),
        (
            "output",
            r#"{"key":"k","kind":"export","at":{"m1":4},"q":{"path":"a","verify":"mesh-v1","overwrite":"yes"}}"#,
        ),
        (
            "output",
            r#"{"key":"k","kind":"render","at":{"m1":4,"m1":4},"q":{"views":["front"],"mode":"flat"}}"#,
        ),
        (
            "output",
            r#"{"key":"k","kind":"render","at":{"m1":4,"extra":1},"q":{"views":["front"],"mode":"flat"}}"#,
        ),
        (
            "output",
            r#"{"key":"k","kind":"render","at":{"m1":4},"q":{"views":[{"id":"c1","view_rev":2,"x":0}],"mode":"flat"}}"#,
        ),
        (
            "output",
            r#"{"key":"k","kind":"render","at":{"m1":4},"q":{"views":["front","front","front","front","front"],"mode":"flat"}}"#,
        ),
    ] {
        assert_eq!(
            request::preflight(tool, args, &ctx).unwrap_err(),
            Error {
                code: BadArgs,
                first_error_step: 1
            }
        );
    }
    let q = r#"{"key":"k","kind":"render","at":{"m1":4},"q":{"views":[{"id":"c1","view_rev":2}],"mode":"flat"}}"#;
    request::preflight("output", q, &ctx).unwrap();
    request::preflight(
        "output",
        r#"{"key":"k","kind":"export","at":{"m1":4},"q":{"path":"a","verify":"mesh-v1","overwrite":true}}"#,
        &ctx,
    )
    .unwrap();
    request::preflight(
        "output",
        r#"{"key":"k","kind":"export","at":{"m1":4},"q":{"path":"a","verify":"mesh-v1","overwrite":false}}"#,
        &ctx,
    )
    .unwrap();
    assert_eq!(
        request::preflight("output", &q.replace(":2", ":3"), &ctx)
            .unwrap_err()
            .code,
        StaleView
    );
    request::preflight("inspect", r#"{"topic":"core"}"#, &ctx).unwrap();
}

#[test]
fn dual_asset_output_accepts_two_pinned_assets_and_version_metadata() {
    let ctx = scene();
    let request = request::preflight(
        "output",
        r#"{"key":"bundle","kind":"export","scene_rev":9,"at":{"m1":4,"g1":7},"q":{"path":"published","verify":"dual-asset-v1","package_version":2,"package_revision":7,"max_distance_m":1.5}}"#,
        &ctx,
    )
    .unwrap();
    assert!(matches!(
        request,
        request::Request::Output {
            query: request::Output::Export {
                verify,
                package_version: Some(2),
                package_revision: Some(7),
                max_distance_m: Some(value),
                ..
            },
            ..
        } if verify == "dual-asset-v1" && value == 1.5
    ));
    assert_eq!(
        request::preflight(
            "output",
            r#"{"key":"bundle","kind":"export","at":{"m1":4,"g1":7},"q":{"path":"published","verify":"dual-asset-v1","package_version":2}}"#,
            &ctx,
        )
        .unwrap_err()
        .code,
        BadArgs
    );
}

#[test]
fn mesh_health_requires_a_live_mesh_in_known_units() {
    let mut ctx = scene();
    let args = r#"{"topic":"mesh.health","id":"m1"}"#;
    request::preflight("inspect", args, &ctx).unwrap();
    for (target, code) in [("m2", StaleRev), ("g1", BadArgs), ("m1@4", BadArgs)] {
        assert_eq!(
            request::preflight("inspect", &args.replace("m1", target), &ctx)
                .unwrap_err()
                .code,
            code
        );
    }
    ctx.objects.get_mut("m1").unwrap().units_known = false;
    assert_eq!(
        request::preflight("inspect", args, &ctx).unwrap_err().code,
        UnitUnknown
    );
}

#[test]
fn guarded_empty_selection_and_fresh_selection_are_runtime_checks() {
    let mut ctx = scene();
    ctx.selections.get_mut("s1").unwrap().empty = true;
    let guard = format!(r#"{{"op":"when","args":["fraction",">",0,[{DEL}]]}}"#);
    let p = batch(&[G, USE, &guard]);
    let ready = preflight(&p, &ctx).unwrap();
    assert_eq!(ready.plan.steps()[2].args[3], Argument::Body(1));
    assert_eq!(ready.plan.steps().len(), 4);
    let err = preflight(&batch(&[G, USE, DEL]), &ctx).unwrap_err();
    assert_eq!(
        err,
        Error {
            code: EmptySelection,
            first_error_step: 3
        }
    );
    let unknown = r#"{"op":"select","args":["splat","opacity<0"]}"#;
    preflight(&batch(&[G, unknown, DEL]), &ctx).unwrap();
}

#[test]
fn switched_target_and_local_working_versions_do_not_reuse_handles() {
    let ctx = scene();
    let opacity = r#"{"op":"gs.opacity","args":["selection",1]}"#;
    let rebind = r#"{"op":"rebind","args":["s1"]}"#;
    reject(&batch(&[G, USE, opacity, USE]), StaleSelection, 4);
    preflight(&batch(&[G, USE, opacity, rebind, DEL]), &ctx).unwrap();
    let mut other = ctx.clone();
    other.objects.get_mut("m1").unwrap().kind = Kind::Gaussian;
    assert_eq!(
        preflight(&batch(&[G, USE, M]), &other).unwrap_err(),
        Error {
            code: BadArgs,
            first_error_step: 3
        }
    );
    let mut ctx = scene();
    ctx.selections.get_mut("s1").unwrap().screen = Some(Screen {
        camera: "c1".into(),
        view_rev: 2,
        occluders: [("m1".into(), 4)].into(),
    });
    assert_eq!(
        preflight(&batch(&[M, MOVE, G, USE]), &ctx).unwrap_err(),
        Error {
            code: StaleRev,
            first_error_step: 4
        }
    );
}

#[test]
fn supported_limits_and_reversed_key_order() {
    let ctx = scene();
    let simplify = r#"{"op":"mesh.simplify","args":[4294967295]}"#;
    let deviation = r#"{"op":"assert","args":["deviation_max","<=","0.2mm"]}"#;
    let guard = format!(r#"{{"args":["vertices",">",0,[{simplify},{deviation}]],"op":"when"}}"#);
    let ready = preflight(&batch(&[M, &guard]), &ctx).unwrap();
    assert_eq!(ready.plan.steps()[3].args[2], Argument::Metres(0.0002));
    let mut ctx = scene();
    ctx.budget = Some((1024, 1024));
    let p = batch(&[M, MOVE]);
    let plan = preflight(&p, &ctx).unwrap().plan;
    ctx.budget = Some((1025, 1024));
    assert_eq!(
        plan.check(&ctx).unwrap_err(),
        Error {
            code: ResourceLimit,
            first_error_step: 1
        }
    );
    let mut children = vec![PUBLISH];
    children.extend([MOVE; 62]);
    reject(&batch(&[M, &when(&batch(&children))]), NonAtomic, 3);
    let malformed = r#"{"op":"when","args":["missing","==",0,[{"op":"move_x","args":[NaN]}]]}"#;
    reject(&batch(&[M, malformed]), Unsupported, 2);
}

#[test]
fn mesh_clip_never_widens_a_selection_or_assumes_units() {
    let mut ctx = scene();
    let clip = r#"{"op":"mesh.clip_box","args":[[-1,-2,-2],[1,2,2]]}"#;
    reject(&batch(&[G, clip]), BadArgs, 2);
    let selection = ctx.selections.get_mut("s1").unwrap();
    selection.object = "m1".into();
    selection.domain = Domain::Face;
    selection.rev = 4;
    for (empty, code) in [(true, EmptySelection), (false, BadArgs)] {
        ctx.selections.get_mut("s1").unwrap().empty = empty;
        let err = preflight(&batch(&[M, USE, clip]), &ctx).unwrap_err();
        assert_eq!(
            err,
            Error {
                code,
                first_error_step: 3
            }
        );
    }
    ctx.objects.get_mut("m1").unwrap().units_known = false;
    assert_eq!(
        preflight(&batch(&[M, clip]), &ctx).unwrap_err().code,
        UnitUnknown
    );
}
