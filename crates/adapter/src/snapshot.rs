//! Immutable session metadata supplied by the snapshot owner. No scene,
//! allocation, selection creation, or execution interface is required.
use crate::json::Result;
use crate::plan::{Argument as A, Code::*, Step, id};
use crate::registry::{Domain, Kind, Op, Scope};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Object {
    pub kind: Kind,
    pub rev: u64,
    pub units_known: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub camera: String,
    pub view_rev: u64,
    pub occluders: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub session: String,
    pub object: String,
    pub rev: u64,
    pub domain: Domain,
    pub empty: bool,
    pub screen: Option<Screen>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    pub session: String,
    pub expired: bool,
    pub objects: BTreeMap<String, Object>,
    pub selections: BTreeMap<String, Selection>,
    pub views: BTreeMap<String, u64>,
    /// Optional whole-batch estimate and available bytes, both supplied by B2.
    pub budget: Option<(u64, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dependency {
    Object,
    Selection,
    View,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    pub step: usize,
    pub dependency: Dependency,
    pub id: String,
    pub rev: u64,
}

impl Context {
    pub(crate) fn pinned(&self, name: &str, rev: u64) -> Result<Object> {
        id(name, "mg")?;
        let object = *self.objects.get(name).ok_or(StaleRev)?;
        if object.rev != rev || rev == 0 {
            return Err(StaleRev);
        }
        if kind(name) != object.kind {
            return Err(BadArgs);
        }
        Ok(object)
    }
}

fn kind(name: &str) -> Kind {
    if name.starts_with('m') {
        Kind::Mesh
    } else {
        Kind::Gaussian
    }
}

// Preflight and the executed branch must agree about when a write
// consumes the current selection proof.
pub(crate) fn consumes_selection(step: &Step) -> bool {
    !step.lists_boundaries()
        && matches!(
            step.command.op,
            Op::Arap
                | Op::MoveX
                | Op::DeformRbf
                | Op::DeformFfd
                | Op::MoveSelectionX
                | Op::Delete
                | Op::Rename
                | Op::ClipBox
                | Op::Remesh
                | Op::Repair
                | Op::Orient
                | Op::SplitNonManifold
                | Op::FillHoles
                | Op::FillById
                | Op::CropWorldBox
                | Op::SoftClip
                | Op::Simplify
                | Op::Tint
                | Op::Opacity
        )
}

#[derive(Default)]
pub(crate) struct State {
    pub reads: Vec<Read>,
    target: Option<Object>,
    name: Option<String>,
    // Some(empty) denotes an explicit selection. Unknown cardinality is
    // checked by the executor, never interpreted as the whole object.
    selection: Option<bool>,
    dirty: BTreeSet<String>,
    branch: Option<(usize, Option<bool>)>,
}

impl State {
    fn record(&mut self, step: usize, dependency: Dependency, name: &str, rev: u64) {
        self.reads.push(Read {
            step,
            dependency,
            id: name.to_owned(),
            rev,
        });
    }

    fn bind(&mut self, ctx: &Context, handle: &str, rebind: bool, step: usize) -> Result<bool> {
        let s = ctx.selections.get(handle).ok_or(StaleSelection)?;
        let object = self.target.ok_or(BadArgs)?;
        if s.session != ctx.session
            || self.name.as_ref() != Some(&s.object)
            || s.domain.kind() != object.kind
            || s.rev == 0
            || s.rev > object.rev
        {
            return Err(StaleSelection);
        }
        if let Some(screen) = &s.screen {
            id(&screen.camera, "c").map_err(|_| StaleView)?;
            if screen.view_rev == 0 || ctx.views.get(&screen.camera) != Some(&screen.view_rev) {
                return Err(StaleView);
            }
            self.record(step, Dependency::View, &screen.camera, screen.view_rev);
            for (name, &rev) in &screen.occluders {
                ctx.pinned(name, rev)?;
                if self.dirty.contains(name) {
                    return Err(StaleRev);
                }
                self.record(step, Dependency::Object, name, rev);
            }
        }
        if !rebind && (object.rev != s.rev || self.dirty.contains(&s.object)) {
            return Err(StaleSelection);
        }
        // D3 must still prove the ordered member mapping for rebind.
        self.record(step, Dependency::Selection, handle, s.rev);
        Ok(s.empty)
    }

    pub fn visit(&mut self, op: &Step, index: usize, ctx: Option<&Context>) -> Result<()> {
        if index == 1
            && let Some(c) = ctx
        {
            if c.expired {
                return Err(SessionExpired);
            }
            if c.budget
                .is_some_and(|(required, available)| required > available)
            {
                return Err(ResourceLimit);
            }
        }
        let command = op.command;
        if self.branch.is_some() && (command.scope == Scope::Scene || command.op == Op::When) {
            return Err(BadArgs);
        }
        if command.scope == Scope::Scene {
            self.selection = None;
            match &op.args[..] {
                [A::Object(name), A::Revision(rev)] => {
                    self.target = Some(match ctx {
                        Some(c) => c.pinned(name, *rev)?,
                        None => Object {
                            kind: kind(name),
                            rev: *rev,
                            units_known: true,
                        },
                    });
                    self.name = Some(name.clone());
                    self.record(index, Dependency::Object, name, *rev);
                }
                [A::Text(_), A::Asset(kind), ..] => {
                    // A fresh load has no entry ID. The importer verifies its
                    // source unit before any physical operation can execute.
                    self.name = None;
                    self.target = Some(Object {
                        kind: *kind,
                        rev: 0,
                        units_known: true,
                    });
                }
                _ => return Err(BadArgs),
            }
            return Ok(());
        }

        let target = self.target.ok_or(BadArgs)?;
        if !command.target.accepts(target.kind) {
            return Err(BadArgs);
        }
        let mut scope = command.scope;
        for arg in &op.args {
            match arg {
                A::Domain(domain) if domain.kind() != target.kind => return Err(BadArgs),
                A::Metric(metric) => {
                    if !metric.target.accepts(target.kind) {
                        return Err(BadArgs);
                    }
                    scope = metric.scope;
                }
                A::Metres(_) | A::Point(_) if !target.units_known => return Err(UnitUnknown),
                A::Predicate { field, .. }
                    if field != "opacity" && field != "row" && !target.units_known =>
                {
                    return Err(UnitUnknown);
                }
                A::Scope(s) => scope = *s,
                _ => (),
            }
        }
        if scope == Scope::Selection && self.selection.is_none() {
            return Err(BadArgs);
        }
        match (command.op, &op.args[..]) {
            (Op::Select | Op::Floaters, _) => self.selection = Some(false),
            (Op::Use | Op::Rebind, [A::Selection(handle)]) => {
                if self.name.is_none() {
                    return Err(StaleSelection);
                }
                self.selection = Some(match ctx {
                    Some(c) => self.bind(c, handle, command.op == Op::Rebind, index)?,
                    None => false,
                });
            }
            (Op::When, [.., A::Body(len)]) => self.branch = Some((index + len, self.selection)),
            (Op::Assert | Op::WeightField, _) => (),
            (Op::Measure, [A::Metric(metric)]) if metric.name == "deviation_max" => (),
            (Op::Measure, _) => return Err(Unsupported),
            (Op::FillById, _) if op.lists_boundaries() => (),
            _ if consumes_selection(op) => {
                // A whole-surface operation never silently widens a selection.
                if matches!(
                    command.op,
                    Op::Arap
                        | Op::ClipBox
                        | Op::SoftClip
                        | Op::DeformRbf
                        | Op::Repair
                        | Op::SplitNonManifold
                        | Op::FillById
                ) && self.selection.is_some()
                {
                    return Err(if self.selection == Some(true) {
                        EmptySelection
                    } else {
                        BadArgs
                    });
                }
                // An empty selection may deliberately be protected by a
                // guard. Check it at execution only if the branch runs.
                if self.branch.is_none()
                    && scope == Scope::Selection
                    && self.selection == Some(true)
                {
                    return Err(EmptySelection);
                }
                if let Some(name) = &self.name {
                    self.dirty.insert(name.clone());
                }
                // A write consumes the current proof. A later write must
                // establish its own selection on the new working version.
                self.selection = None;
            }
            _ => return Err(BadArgs),
        }
        if let Some((end, skipped)) = self.branch
            && index == end
        {
            // Require an explicit selection on both paths. An empty branch
            // outcome must never cause an unscoped edit.
            self.selection = skipped.zip(self.selection).map(|(a, b)| a && b);
            self.branch = None;
        }
        Ok(())
    }
}
