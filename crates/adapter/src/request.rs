//! Closed non-eval argument shapes used by A4. These checks neither
//! authorize a history change nor perform rendering or file access.
use crate::json::{Object, Reader, Result as Check, Value, closed, field};
use crate::plan::{Code::*, Error, Prepared, eval, id};
use crate::registry::{Kind, topic};
use crate::snapshot::Context;
use std::collections::BTreeMap;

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
    },
}

#[derive(Debug, PartialEq)]
pub enum Request {
    Inspect {
        topic: Option<String>,
        id: Option<String>,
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
        query: Output,
    },
}

pub fn preflight(tool: &str, args: &str, context: &Context) -> Result<Request, Error> {
    if tool == "eval" {
        let (key, batch) = eval(args, context)?;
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

fn other(tool: &str, args: &str, context: &Context) -> Check<Request> {
    let mut reader = Reader(args);
    let value = reader.value(0)?;
    reader.end()?;
    let obj = value.object()?;
    if context.expired {
        return Err(SessionExpired);
    }
    if tool == "inspect" {
        closed(obj, &["topic", "id", "q"])?;
        let name = optional(obj, "topic")?;
        if let Some(t) = &name
            && topic(t).next().is_none()
            && !matches!(t.as_str(), "render" | "errors" | "receipt")
        {
            return Err(Unsupported);
        }
        if let Some(q) = obj.get("q") {
            closed(q.object()?, &[])?;
        }
        return Ok(Request::Inspect {
            topic: name,
            id: optional(obj, "id")?,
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
            closed(obj, &["key", "kind", "at", "q"])?;
            let mut at = BTreeMap::new();
            let mut kinds = vec![];
            for (name, v) in field(obj, "at")?.object()? {
                let rev = v.positive()?;
                let object = context.pinned(name, rev)?;
                at.insert(name.clone(), rev);
                kinds.push(object.kind);
            }
            if at.is_empty() {
                return Err(BadArgs);
            }
            let q = field(obj, "q")?.object()?;
            let query = match field(obj, "kind")?.text()? {
                "render" => render(q, &kinds, context)?,
                "export" => {
                    closed(q, &["path", "verify"])?;
                    let path = field(q, "path")?.text()?;
                    let verify = field(q, "verify")?.text()?;
                    if !matches!(
                        (verify, &kinds[..]),
                        ("mesh-v1", [Kind::Mesh]) | ("gs-v1", [Kind::Gaussian])
                    ) {
                        return Err(BadArgs);
                    }
                    Output::Export {
                        path: path.into(),
                        verify: verify.into(),
                    }
                }
                _ => return Err(BadArgs),
            };
            Ok(Request::Output { key, at, query })
        }
        _ => Err(Unsupported),
    }
}

fn render(q: &Object, kinds: &[Kind], context: &Context) -> Check<Output> {
    closed(q, &["mode", "tile", "views"])?;
    let mode = field(q, "mode")?.text()?;
    let required = match mode {
        "flat" | "shaded" | "wire" => Kind::Mesh,
        "color" => Kind::Gaussian,
        _ => return Err(BadArgs),
    };
    if kinds.iter().any(|k| *k != required) {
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
                if context.views.get(name) != Some(&rev) {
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
