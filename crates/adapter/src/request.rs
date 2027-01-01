//! Closed non-eval argument shapes used by A4. These checks neither
//! authorize a history change nor perform rendering or file access.
use crate::json::{Object, Reader, Result as Check, Value, closed, field, finite};
use crate::plan::{Code::*, Error, Prepared, compile_eval, id};
use crate::registry::{Kind, MESH_DISTANCE, MESH_HEALTH, MESH_WALL, inspect_topic};
use crate::snapshot::Context;
use std::{collections::BTreeMap, path::Path};

#[derive(Debug, PartialEq)]
pub enum View {
    Preset(String),
    Camera { id: String, rev: u64 },
}

#[derive(Debug, PartialEq)]
pub enum Output {
    Render {
        views: Vec<View>,
        mode: String,
        tile: u64,
    },
    Export {
        path: String,
        verify: String,
        overwrite: bool,
        package_version: Option<u32>,
        package_revision: Option<u64>,
        max_distance_m: Option<f64>,
    },
}

/// The single changed object is implicit. Clients cannot pin an input
/// revision here or select an unrelated export target.
#[derive(Debug, PartialEq)]
pub struct PostCommit {
    pub key: String,
    pub path: String,
    pub verify: String,
    pub package_version: Option<u32>,
    pub package_revision: Option<u64>,
    pub max_distance_m: Option<f64>,
}

impl PostCommit {
    pub(crate) fn validate_target(&self, plan: &crate::plan::Plan) -> Check<()> {
        use crate::plan::Argument as A;
        let kind = match plan.steps()[0].args.as_slice() {
            [A::Text(_), A::Asset(kind), ..] => *kind,
            [A::Object(name), _] if name.starts_with('m') => Kind::Mesh,
            [A::Object(_), _] => Kind::Gaussian,
            _ => return Err(BadArgs),
        };
        profile(&self.verify, &[kind])
    }
}

fn profile(verify: &str, kinds: &[Kind]) -> Check<()> {
    match (verify, kinds) {
        ("mesh-v1" | "obj-bundle-v1", [Kind::Mesh]) | ("gs-v1" | "gs-spz-v1", [Kind::Gaussian]) => {
            Ok(())
        }
        ("dual-asset-v1", [Kind::Mesh, Kind::Gaussian] | [Kind::Gaussian, Kind::Mesh]) => Ok(()),
        _ => Err(BadArgs),
    }
}

#[derive(Debug, PartialEq)]
struct ExportSpec {
    path: String,
    verify: String,
    overwrite: bool,
    package_version: Option<u32>,
    package_revision: Option<u64>,
    max_distance_m: Option<f64>,
}

fn export(q: &Object, allow_overwrite: bool) -> Check<ExportSpec> {
    if allow_overwrite {
        closed(
            q,
            &[
                "path",
                "verify",
                "overwrite",
                "package_version",
                "package_revision",
                "max_distance_m",
            ],
        )?;
    } else {
        closed(
            q,
            &[
                "path",
                "verify",
                "package_version",
                "package_revision",
                "max_distance_m",
            ],
        )?;
    }
    let path = field(q, "path")?.text()?;
    if Path::new(path).file_name().is_none() || path.ends_with('/') || path.ends_with("/.") {
        return Err(BadArgs);
    }
    let overwrite = match q.get("overwrite") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err(BadArgs),
    };
    let package_version = q
        .get("package_version")
        .map(Value::positive)
        .transpose()?
        .map(|value| u32::try_from(value).map_err(|_| BadArgs))
        .transpose()?;
    let package_revision = q.get("package_revision").map(Value::positive).transpose()?;
    let max_distance_m = q
        .get("max_distance_m")
        .map(|value| value.number().and_then(finite))
        .transpose()?;
    Ok(ExportSpec {
        path: path.into(),
        verify: field(q, "verify")?.text()?.into(),
        overwrite,
        package_version,
        package_revision,
        max_distance_m,
    })
}

pub(crate) fn post_commit(value: &Value) -> Check<PostCommit> {
    let obj = value.object()?;
    closed(obj, &["key", "kind", "q"])?;
    let key = field(obj, "key")?.text()?.to_owned();
    match field(obj, "kind")?.text()? {
        "export" => (),
        "render" => return Err(Unsupported),
        _ => return Err(BadArgs),
    }
    let spec = export(field(obj, "q")?.object()?, false)?;
    if spec.verify == "dual-asset-v1" {
        return Err(BadArgs);
    }
    Ok(PostCommit {
        key,
        path: spec.path,
        verify: spec.verify,
        package_version: spec.package_version,
        package_revision: spec.package_revision,
        max_distance_m: spec.max_distance_m,
    })
}

#[derive(Debug, PartialEq)]
pub enum Request {
    Inspect {
        topic: Option<String>,
        id: Option<String>,
        reference: Option<String>,
    },
    Eval {
        key: String,
        batch: Prepared,
    },
    Tx {
        key: String,
        redo: bool,
        head: String,
    },
    Output {
        key: String,
        at: BTreeMap<String, u64>,
        scene_rev: Option<u64>,
        query: Output,
    },
}

pub fn preflight(tool: &str, args: &str, context: &Context) -> Result<Request, Error> {
    compile(tool, args, Some(context))
}

/// Without live metadata only structural checks run, so receipt lookup
/// can precede validation of stale pins and selection handles.
pub(crate) fn compile(tool: &str, args: &str, context: Option<&Context>) -> Result<Request, Error> {
    if tool == "eval" {
        let (key, batch) = compile_eval(args, context)?;
        return Ok(Request::Eval { key, batch });
    }
    other(tool, args, context).map_err(|code| Error {
        code,
        first_error_step: 1,
    })
}

fn optional(obj: &Object, name: &str) -> Check<Option<String>> {
    obj.get(name)
        .map(|v| v.text().map(str::to_owned))
        .transpose()
}

fn other(tool: &str, args: &str, context: Option<&Context>) -> Check<Request> {
    let mut reader = Reader(args);
    let value = reader.value(0)?;
    reader.end()?;
    let obj = value.object()?;
    if context.is_some_and(|c| c.expired) {
        return Err(SessionExpired);
    }
    if tool == "inspect" {
        closed(obj, &["topic", "id", "q"])?;
        let name = optional(obj, "topic")?;
        if name.as_deref().is_some_and(|t| !inspect_topic(t)) {
            return Err(Unsupported);
        }
        let target = optional(obj, "id")?;
        let mut reference = None;
        if let Some(q) = obj.get("q") {
            if name.as_deref() == Some(MESH_DISTANCE) && target.is_some() {
                closed(q.object()?, &["reference"])?;
                reference = optional(q.object()?, "reference")?;
            } else {
                closed(q.object()?, &[])?;
            }
        }
        if matches!(
            name.as_deref(),
            Some(MESH_HEALTH | MESH_WALL | MESH_DISTANCE)
        ) {
            for mesh in target.iter().chain(&reference) {
                id(mesh, "m")?;
                if let Some(ctx) = context {
                    let object = ctx.objects.get(mesh).ok_or(StaleRev)?;
                    if object.kind != Kind::Mesh {
                        return Err(BadArgs);
                    }
                    if !object.units_known {
                        return Err(UnitUnknown);
                    }
                }
            }
        }
        return Ok(Request::Inspect {
            reference,
            topic: name,
            id: target,
        });
    }
    let key = field(obj, "key")?.text()?.to_owned();
    match tool {
        "tx" => {
            closed(obj, &["key", "action", "head"])?;
            let head = field(obj, "head")?.text()?;
            id(head, "t")?;
            let redo = match field(obj, "action")?.text()? {
                "undo" => false,
                "redo" => true,
                _ => return Err(BadArgs),
            };
            Ok(Request::Tx {
                key,
                redo,
                head: head.into(),
            })
        }
        "output" => {
            closed(obj, &["key", "kind", "at", "q", "scene_rev"])?;
            let scene_rev = obj
                .get("scene_rev")
                .map(|v| v.number()?.parse::<u64>().map_err(|_| BadArgs))
                .transpose()?;
            let mut at = BTreeMap::new();
            let mut kinds = vec![];
            for (name, v) in field(obj, "at")?.object()? {
                let rev = v.positive()?;
                id(name, "mg")?;
                if let Some(c) = context {
                    c.pinned(name, rev)?;
                }
                at.insert(name.clone(), rev);
                kinds.push(if name.starts_with('m') {
                    Kind::Mesh
                } else {
                    Kind::Gaussian
                });
            }
            if at.is_empty() {
                return Err(BadArgs);
            }
            let q = field(obj, "q")?.object()?;
            let query = match field(obj, "kind")?.text()? {
                "render" => render(q, &kinds, context)?,
                "export" => {
                    let spec = export(q, true)?;
                    profile(&spec.verify, &kinds)?;
                    if spec.verify == "dual-asset-v1"
                        && (spec.package_version.is_none() || spec.package_revision.is_none())
                    {
                        return Err(BadArgs);
                    }
                    Output::Export {
                        path: spec.path,
                        verify: spec.verify,
                        overwrite: spec.overwrite,
                        package_version: spec.package_version,
                        package_revision: spec.package_revision,
                        max_distance_m: spec.max_distance_m,
                    }
                }
                _ => return Err(BadArgs),
            };
            Ok(Request::Output {
                key,
                at,
                scene_rev,
                query,
            })
        }
        _ => Err(Unsupported),
    }
}

fn render(q: &Object, kinds: &[Kind], context: Option<&Context>) -> Check<Output> {
    closed(q, &["mode", "tile", "views"])?;
    let mode = field(q, "mode")?.text()?;
    let required = match mode {
        "flat" | "shaded" | "wire" | "hybrid" => Kind::Mesh,
        "color" => Kind::Gaussian,
        _ => return Err(BadArgs),
    };
    let mixed = matches!(mode, "flat" | "shaded" | "hybrid")
        && kinds.len() == 2
        && kinds.contains(&Kind::Mesh)
        && kinds.contains(&Kind::Gaussian);
    if !mixed && (mode == "hybrid" || kinds.len() != 1 || kinds[0] != required) {
        return Err(BadArgs);
    }
    let tile = q
        .get("tile")
        .map(Value::positive)
        .transpose()?
        .unwrap_or(384);
    if tile != 384 {
        return Err(Unsupported);
    }
    let mut views = vec![];
    let list = field(q, "views")?.array()?;
    if !(1..=4).contains(&list.len()) {
        return Err(BadArgs);
    }
    for view in list {
        views.push(match view {
            Value::String(s)
                if matches!(
                    s.as_str(),
                    "front" | "right" | "back" | "left" | "top" | "bottom" | "iso"
                ) =>
            {
                View::Preset(s.clone())
            }
            Value::Object(camera) => {
                closed(camera, &["id", "view_rev"])?;
                let name = field(camera, "id")?.text()?;
                id(name, "c")?;
                let rev = field(camera, "view_rev")?.positive()?;
                if context.is_some_and(|c| c.views.get(name) != Some(&rev)) {
                    return Err(StaleView);
                }
                View::Camera {
                    id: name.into(),
                    rev,
                }
            }
            _ => return Err(BadArgs),
        });
    }
    Ok(Output::Render {
        views,
        mode: mode.into(),
        tile,
    })
}
