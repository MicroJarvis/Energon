//! Independent COW drafts per input. Use example.json only as an oracle
//! after staging, never to supply an operation, selection or measurement.
use super::{Fields, Reader, Value, context, expressions, num, text};
use crate::{
    condition::{Draft, Evidence, Reading},
    plan::{self, Argument as A, Code, Error, Prepared, Step},
    registry::{Metric, Op},
};
use energon_domain::{
    GaussianColumns, Gaussians, Mesh, MeshColumns, Object, Scene,
    selection::{
        Attribute, Comparison, Domain, FrozenSelection, Predicate, SelectionIndex, Target, Write,
    },
};

fn numbers(v: &Value) -> Vec<f64> {
    v.array()
        .unwrap()
        .iter()
        .map(|n| n.number().unwrap().parse().unwrap())
        .collect()
}

fn vertices(fields: &Fields) -> Vec<[f32; 3]> {
    fields["vertices"]
        .array()
        .unwrap()
        .iter()
        .map(|v| {
            let p = numbers(v);
            std::array::from_fn(|i| p[i] as f32)
        })
        .collect()
}

struct Translation<'a> {
    mesh: Mesh,
    writes: &'a mut Vec<usize>,
}

impl Draft for Translation<'_> {
    fn apply(&mut self, index: usize, step: &Step) -> Result<(), Code> {
        match (step.command.op, &step.args[..]) {
            (Op::On, _) => Ok(()),
            (Op::MoveX, [A::Metres(dx)]) => {
                let rows = self.mesh.vertices().clone();
                for row in rows.iter().unwrap() {
                    let mut p = self.mesh.position(row).unwrap();
                    p[0] += *dx as f32;
                    self.mesh.set_position(row, p).unwrap();
                }
                self.writes.push(index);
                Ok(())
            }
            _ => Err(Code::Unsupported),
        }
    }

    fn measure(&self, metric: &Metric) -> Result<Evidence, Code> {
        assert_eq!(metric.name, "vertices");
        Ok(Evidence::Exact(Reading::Count(
            self.mesh.vertices().iter().unwrap().count() as u64,
        )))
    }
}

fn translation(input: Result<Prepared, Error>, pre: &Fields, oracle: &Fields) -> Result<(), Error> {
    let mut cols = MeshColumns::default();
    for p in vertices(pre) {
        for (column, v) in cols.positions.iter_mut().zip(p) {
            column.extend_from_slice(&[v]).unwrap();
        }
    }
    let entry = Mesh::new(cols).unwrap();
    let mut writes = vec![];
    let result = input.and_then(|p| {
        p.stage(Translation {
            mesh: entry.clone(),
            writes: &mut writes,
        })
    });
    let visible = result.as_ref().map_or(&entry, |s| &s.draft.mesh);
    let positions = visible
        .vertices()
        .iter()
        .unwrap()
        .map(|i| visible.position(i).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(positions, vertices(oracle));
    let outcome = result.map(|_| ());
    assert_eq!(
        writes,
        numbers(&oracle["writes"])
            .into_iter()
            .map(|v| v as usize)
            .collect::<Vec<_>>()
    );
    outcome
}

struct Deletion<'a> {
    gs: Gaussians,
    total: u64,
    index: SelectionIndex<'a>,
    preview: Option<(&'a str, FrozenSelection)>,
    selected: Option<FrozenSelection>,
}

impl Draft for Deletion<'_> {
    fn apply(&mut self, _: usize, step: &Step) -> Result<(), Code> {
        match (step.command.op, &step.args[..]) {
            (Op::On, _) => self.selected = None,
            (Op::Use, [A::Selection(id)]) => {
                let (handle, frozen) = self.preview.as_ref().ok_or(Code::StaleSelection)?;
                assert_eq!(id, handle);
                self.selected = Some(frozen.clone());
            }
            (
                Op::Select,
                [
                    _,
                    A::Predicate {
                        field,
                        cmp: plan::Comparison::Lt,
                        value,
                    },
                ],
            ) if field == "opacity" => {
                let predicate = Predicate::Compare(Attribute::Opacity, Comparison::Lt, *value);
                self.selected = Some(self.index.preview(&predicate).unwrap());
            }
            (Op::Delete, []) => {
                let frozen = self.selected.take().ok_or(Code::BadArgs)?;
                if frozen.members().is_empty() {
                    return Err(Code::EmptySelection);
                }
                let Target::Members(rows) =
                    self.index.resolve(&frozen, Write::RequireNonEmpty).unwrap()
                else {
                    unreachable!()
                };
                for row in rows.iter() {
                    assert!(self.gs.delete(row).unwrap());
                }
            }
            _ => return Err(Code::Unsupported),
        }
        Ok(())
    }

    fn measure(&self, metric: &Metric) -> Result<Evidence, Code> {
        Ok(Evidence::Exact(match metric.name {
            "fraction" => Reading::Ratio {
                numerator: self.selected.as_ref().ok_or(Code::BadArgs)?.members().len() as u64,
                denominator: self.total,
            },
            "changed" => {
                Reading::Count(self.total - self.gs.active().iter().unwrap().count() as u64)
            }
            _ => return Err(Code::Unsupported),
        }))
    }
}

fn splats(total: u64) -> Gaussians {
    // Physical row IDs and active mask only. No generated PLY is required.
    let mut cols = GaussianColumns::default();
    cols.opacity_logits
        .extend_from_slice(&vec![0.; total as usize])
        .unwrap();
    cols.centers = std::array::from_fn(|_| cols.opacity_logits.clone());
    cols.log_scales = cols.centers.clone();
    cols.sh_dc = cols.centers.clone();
    cols.rotations_wxyz = std::array::from_fn(|_| cols.opacity_logits.clone());
    cols.rotations_wxyz[0] = Default::default();
    cols.rotations_wxyz[0]
        .extend_from_slice(&vec![1.; total as usize])
        .unwrap();
    Gaussians::new(0, cols).unwrap()
}

fn deletion(
    input: Result<Prepared, Error>,
    pre: &Fields,
    oracle: &Fields,
    assets: &Fields,
) -> Result<(), Error> {
    let asset = assets[text(pre, "asset")].object().unwrap();
    let file = asset["files"].array().unwrap()[0].object().unwrap();
    let total = num(file, "vertices");
    let sel = pre["selection"].object().unwrap();
    let members = numbers(&sel["members"]);
    let entry = splats(total);
    let mut scene = Scene::default();
    let id = scene.insert(Object::Gaussians(entry.clone())).unwrap();
    let index = SelectionIndex::new(&scene, id, Domain::Gaussian).unwrap();
    let frozen = index
        .explicit(members[0] as u32..members[1] as u32)
        .unwrap();
    let result = input.and_then(|p| {
        p.stage(Deletion {
            gs: entry.clone(),
            index,
            total,
            selected: None,
            preview: Some((text(sel, "id"), frozen)),
        })
    });
    let visible = result.as_ref().map_or(&entry, |s| &s.draft.gs);
    let removed = numbers(&oracle["removed"]);
    let range = if removed.is_empty() {
        0..0
    } else {
        removed[0] as u32..removed[1] as u32
    };
    assert_eq!(
        visible.active().iter().unwrap().count() as u64,
        num(oracle, "retained")
    );
    assert!(
        visible
            .active()
            .iter()
            .unwrap()
            .eq((0..total as u32).filter(|i| !range.contains(i)))
    );
    result.map(|_| ())
}

struct Geometry<'a>(&'a Fields);

impl Draft for Geometry<'_> {
    fn apply(&mut self, _: usize, step: &Step) -> Result<(), Code> {
        match (step.command.op, &step.args[..]) {
            (Op::On, _) => Ok(()),
            (Op::Tint, [A::Metres(lo), A::Metres(hi), ..]) => {
                assert!(numbers(&self.0["x"]).iter().all(|x| x < lo || x > hi));
                Ok(())
            }
            _ => Err(Code::Unsupported),
        }
    }

    fn measure(&self, metric: &Metric) -> Result<Evidence, Code> {
        let m = self.0["metric"].object().unwrap();
        assert_eq!(metric.name, text(m, "method"));
        Ok(match text(m, "quality") {
            "bounded" => {
                assert_eq!(text(m, "unit"), "m");
                let b = numbers(&m["bounds"]);
                Evidence::Bounded {
                    lower: Reading::Metres(b[0]),
                    upper: Reading::Metres(b[1]),
                }
            }
            "sampled" => Evidence::Sampled,
            "unchecked" => Evidence::Unchecked,
            "undefined" => Evidence::Undefined,
            _ => panic!("unexpected evidence reached execution"),
        })
    }
}

#[test]
fn pv1_pv2_pv6_stage_both_expressions() {
    let plan = Reader(include_str!("../../../../benchmarks/m0/protocol/plan.json"))
        .value(0)
        .unwrap();
    let run = Reader(include_str!(
        "../../../../benchmarks/m0/protocol/example.json"
    ))
    .value(0)
    .unwrap();
    let manifest = Reader(include_str!("../../../../benchmarks/m0/manifest.json"))
        .value(0)
        .unwrap();
    let assets = manifest.object().unwrap()["cases"].object().unwrap();
    let records = run.object().unwrap()["records"].array().unwrap();
    let mut count = 0;
    for case in plan.object().unwrap()["cases"].array().unwrap() {
        let c = case.object().unwrap();
        let name = text(c, "id");
        let group = &name[..3];
        if !matches!(group, "PV1" | "PV2" | "PV6") {
            continue;
        }
        let record = records
            .iter()
            .map(|v| v.object().unwrap())
            .find(|r| text(r, "id") == name)
            .unwrap();
        let oracle = record["evidence"].object().unwrap();
        let ctx = context(c);
        let pre = c["pre"].object().unwrap();
        let (json, pipe) = expressions(c["request"].object().unwrap());
        // PV2 retries belong to the receipt layer. Stage the initial request only.
        let expected = if group == "PV2" {
            oracle["receipts"].array().unwrap()[0].object().unwrap()
        } else {
            c["expected"].object().unwrap()
        };
        for (kind, input) in [
            ("json", plan::preflight(&json, &ctx)),
            ("dsl", plan::preflight_pipe(&pipe, &ctx)),
        ] {
            let outcome = match group {
                "PV1" => translation(input, pre, oracle[kind].object().unwrap()),
                "PV2" => deletion(input, pre, oracle, assets),
                "PV6" => input.and_then(|p| p.stage(Geometry(pre))).map(|_| ()),
                _ => unreachable!(),
            };
            if let Some(error) = expected.get("error") {
                let error = error.object().unwrap();
                let got = outcome.expect_err(name);
                assert_eq!(got.code.as_str(), text(error, "code"), "{kind} {name}");
                assert_eq!(
                    got.first_error_step as u64,
                    num(error, "step"),
                    "{kind} {name}"
                );
            } else {
                outcome.expect(name);
            }
            count += 1;
        }
    }
    assert_eq!(count, 42);
}

// Additional §03 path. Select by activated opacity on a small domain asset,
// guard the write, and read the actual changed count after the deletion.
#[test]
fn opacity_selection_and_guarded_delete() {
    use crate::{registry::Kind, snapshot};
    let mut ctx = snapshot::Context::default();
    ctx.objects.insert(
        "g1".into(),
        snapshot::Object {
            kind: Kind::Gaussian,
            rev: 7,
            units_known: true,
        },
    );
    let json = r#"[{"op":"on","args":["g1",7]},
        {"op":"select","args":["splat","opacity<0.05"]},
        {"op":"when","args":["fraction",">",0,[{"op":"assert","args":["fraction","<=",0.05]},{"op":"delete","args":[]}]]},
        {"op":"assert","args":["changed","==",1]}]"#;
    let pipe = r#"g1@7 | select("splat","opacity<0.05")
        | when("fraction",">",0,[{"args":["fraction","<=",5e-2],"op":"assert"},{"op":"delete","args":[]}])
        | assert("changed","==",1)"#;
    let a = plan::preflight(json, &ctx).unwrap();
    let b = plan::preflight_pipe(pipe, &ctx).unwrap();
    assert_eq!(a, b);
    for p in [a, b] {
        for n in [19, 20, 21] {
            let mut gs = splats(n);
            gs.set_opacity_logit(7, energon_domain::logit(0.04).unwrap() as f32)
                .unwrap();
            let mut scene = Scene::default();
            let id = scene.insert(Object::Gaussians(gs.clone())).unwrap();
            let index = SelectionIndex::new(&scene, id, Domain::Gaussian).unwrap();
            let result = p.stage(Deletion {
                gs,
                index,
                total: n,
                selected: None,
                preview: None,
            });
            if n < 20 {
                assert_eq!(
                    result.err(),
                    Some(Error {
                        code: Code::AssertFailed,
                        first_error_step: 4
                    })
                );
            } else {
                let staged = result.unwrap();
                assert!(staged.skipped.is_empty());
                assert!(
                    staged
                        .draft
                        .gs
                        .active()
                        .iter()
                        .unwrap()
                        .eq((0..n as u32).filter(|&i| i != 7))
                );
            }
        }
    }
}
