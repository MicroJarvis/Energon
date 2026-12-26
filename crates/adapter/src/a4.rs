//! Read the frozen plan itself. Only the fixture wrapper is removed, never
//! an op field. A negative execution vector can be a valid D1 plan.
mod changes;

use crate::{
    json::{Object as Fields, Reader, Value},
    plan::{self, Code, Error},
    registry::{Domain, Kind, TOOLS},
    request,
    snapshot::{Context, Object, Screen, Selection},
};

fn text<'a>(obj: &'a Fields, key: &str) -> &'a str {
    obj[key].text().unwrap()
}
fn num(obj: &Fields, key: &str) -> u64 {
    obj[key].number().unwrap().parse().unwrap()
}

// The frozen inputs use printable strings only. Preserve all number tokens.
fn literal(v: &Value) -> String {
    match v {
        Value::Number(n) => n.clone(),
        Value::String(s) => format!("{s:?}"),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Array(a) => format!("[{}]", a.iter().map(literal).collect::<Vec<_>>().join(",")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{k:?}:{}", literal(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

fn context(case: &Fields) -> Context {
    let before = case["before"].object().unwrap();
    let pre = case["pre"].object().unwrap();
    let mut ctx = Context {
        session: text(before, "session").into(),
        expired: pre.get("expired") == Some(&Value::Bool(true)),
        budget: pre
            .get("reserve")
            .map(|_| (num(pre, "reserve"), num(pre, "budget"))),
        ..Context::default()
    };
    ctx.views
        .insert(text(before, "camera").into(), num(before, "view_rev"));
    let rev = before["rev"].object().unwrap();
    for (name, kind) in [("m1", Kind::Mesh), ("g1", Kind::Gaussian)] {
        ctx.objects.insert(
            name.into(),
            Object {
                kind,
                rev: num(rev, name),
                units_known: true,
            },
        );
    }
    let root = pre.get("root").map(|r| r.object().unwrap()).unwrap_or(pre);
    if let Some(sel) = root.get("selection") {
        let s = sel.object().unwrap();
        let members = s["members"].array().unwrap();
        let domain = match text(s, "domain") {
            "vertex" => Domain::Vertex,
            "splat" => Domain::Splat,
            _ => panic!("unknown A4 domain"),
        };
        ctx.selections.insert(
            text(s, "id").into(),
            Selection {
                session: text(s, "session").into(),
                object: text(s, "object").into(),
                rev: num(s, "rev"),
                domain,
                empty: if pre.contains_key("asset") {
                    members[0] == members[1]
                } else {
                    members.is_empty()
                },
                screen: (text(s, "space") == "screen").then(|| Screen {
                    camera: text(s, "camera").into(),
                    view_rev: num(s, "view_rev"),
                    occluders: [("g1".into(), num(s, "occluder_rev"))].into(),
                }),
            },
        );
    }
    ctx
}

fn call(args: &Fields, ctx: &Context) -> Result<request::Request, Error> {
    let json = args
        .iter()
        .filter(|(k, _)| *k != "tool")
        .map(|(k, v)| format!("{k:?}:{}", literal(v)))
        .collect::<Vec<_>>()
        .join(",");
    request::preflight(text(args, "tool"), &format!("{{{json}}}"), ctx)
}

// Only PV1 has frozen DSL text (including the empty string). For the
// remaining eval cases spell the input operations as positional calls.
fn expressions(req: &Fields) -> (String, String) {
    if let Some(Value::String(dsl)) = req.get("dsl") {
        return (literal(&req["json"]), dsl.clone());
    }
    let p = &req["p"];
    let pipe = p
        .array()
        .unwrap()
        .iter()
        .map(|v| {
            let op = v.object().unwrap();
            let args = op["args"]
                .array()
                .unwrap()
                .iter()
                .map(literal)
                .collect::<Vec<_>>();
            format!("{}({})", text(op, "op"), args.join(","))
        })
        .collect::<Vec<_>>()
        .join(" | ");
    (literal(p), pipe)
}

#[test]
fn frozen_plan_all_nine_groups() {
    let mut r = Reader(include_str!("../../../benchmarks/m0/protocol/plan.json"));
    let plan = r.value(0).unwrap();
    r.end().unwrap();
    let root = plan.object().unwrap();
    let tools = root["tools"]
        .array()
        .unwrap()
        .iter()
        .map(|t| text(t.object().unwrap(), "name"))
        .collect::<Vec<_>>();
    assert_eq!(tools, TOOLS);
    let mut groups = [0; 9];
    let mut refused = 0;
    for case in root["cases"].array().unwrap() {
        let c = case.object().unwrap();
        let name = text(c, "id");
        let group = name.as_bytes()[2] - b'0';
        groups[usize::from(group - 1)] += 1;
        let req = c["request"].object().unwrap();
        if group == 9 {
            // Cost observations are not engine requests. Only check the
            // registry boundary, never synthesize a token-budget verdict.
            for tool in req["extra_tools"].array().unwrap() {
                let extra = text(tool.object().unwrap(), "name");
                assert!(!TOOLS.contains(&extra));
                assert_eq!(
                    request::preflight(extra, r#"{"key":"x"}"#, &Context::default())
                        .unwrap_err()
                        .code,
                    Code::Unsupported
                );
            }
            assert!(req.contains_key("attempts"));
            continue;
        }
        let ctx = context(c);
        if group == 5 {
            for tx in req["calls"].array().unwrap() {
                assert!(matches!(
                    call(tx.object().unwrap(), &ctx),
                    Ok(request::Request::Tx { .. })
                ));
            }
            continue;
        }
        if group == 7 || group == 8 {
            assert!(
                matches!(call(req, &ctx), Ok(request::Request::Output { .. })),
                "{name}"
            );
            continue;
        }
        let (p, pipe) = expressions(req);
        assert_eq!(plan::parse(&p), plan::parse_pipe(&pipe), "{name}");
        let result = plan::preflight(&p, &ctx);
        assert_eq!(result, plan::preflight_pipe(&pipe, &ctx), "{name}");
        let key = literal(&req["key"]);
        assert_eq!(
            request::preflight("eval", &format!(r#"{{"key":{key},"p":{p}}}"#), &ctx),
            request::preflight("eval", &format!(r#"{{"p":{pipe:?},"key":{key}}}"#), &ctx),
            "{name}"
        );
        let expected = c["expected"].object().unwrap();
        match name {
            "PV1.unknown_argument"
            | "PV1.unit"
            | "PV1.empty"
            | "PV1.steps65"
            | "PV2.stale"
            | "PV2.expired"
            | "PV2.empty"
            | "PV3.stale"
            | "PV3.camera"
            | "PV3.occluder"
            | "PV4.irreversible"
            | "PV4.budget"
            | "PV6.thin"
            | "PV6.crossing" => {
                let err = result.expect_err(name);
                let e = expected["error"].object().unwrap();
                assert_eq!(err.code.as_str(), text(e, "code"), "{name}");
                assert_eq!(err.first_error_step as u64, num(e, "step"), "{name}");
                refused += 1;
            }
            _ => {
                let ready = result.expect(name);
                assert_eq!(ready.plan.check(&ctx).unwrap(), ready.reads);
                if let Some(retry) = req.get("retry") {
                    let (json, dsl) = expressions(retry.object().unwrap());
                    let next = plan::parse(&json).unwrap();
                    assert_eq!(next, plan::parse_pipe(&dsl).unwrap());
                    assert_eq!(ready.plan == next, name == "PV2.boundary_retry");
                }
                if name == "PV4.race" {
                    let mut changed = ctx.clone();
                    let change = c["pre"].object().unwrap()["concurrent"].object().unwrap();
                    changed.objects.get_mut(text(change, "object")).unwrap().rev += 1;
                    let err = ready.plan.check(&changed).unwrap_err();
                    let e = expected["error"].object().unwrap();
                    assert_eq!(err.code.as_str(), text(e, "code"));
                    assert_eq!(err.first_error_step as u64, num(e, "step"));
                }
            }
        }
    }
    assert_eq!(groups, [6, 6, 10, 6, 5, 9, 4, 5, 6]);
    assert_eq!(refused, 14);
}
