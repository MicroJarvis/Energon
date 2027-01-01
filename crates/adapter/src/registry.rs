//! M0 planning capabilities. A signature is positional and exact.
//! The registry describes accepted plans, not installed execution backends.
pub const VERSION: &str = "1.4";
pub const MAX_STEPS: usize = 64;
/// Decimal places after removing trailing zeroes, for ratios in [0, 1].
pub const RATIO_PLACES: u32 = 18;
pub const TOOLS: [&str; 4] = ["inspect", "eval", "tx", "output"];
pub const MESH_HEALTH: &str = "mesh.health";
pub const MESH_WALL: &str = "mesh.wall";
pub const MESH_DISTANCE: &str = "mesh.distance";
pub const CAPABILITIES: [&str; 20] = [
    "eval.output",
    "gs.floaters",
    "gs.crop_world_box",
    "gs.soft_clip",
    MESH_HEALTH,
    MESH_WALL,
    MESH_DISTANCE,
    "mesh.clip_box",
    "obj-bundle-v1",
    "mesh.repair",
    "history",
    "mesh.orient",
    "mesh.split_nonmanifold",
    "mesh.remesh",
    "mesh.simplify",
    "mesh.fill_holes",
    "weight.field",
    "mesh.arap",
    "deform.rbf",
    "deform.ffd",
];

/// Read-only inspection topics do not add operations to the edit grammar.
pub fn inspect_topic(name: &str) -> bool {
    matches!(
        name,
        "ops"
            | "render"
            | "errors"
            | "history"
            | "receipt"
            | MESH_HEALTH
            | MESH_WALL
            | MESH_DISTANCE
    ) || topic(name).next().is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Scene,
    Object,
    Selection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Mesh,
    Gaussian,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Mesh,
    Gaussian,
    Mixed,
}

impl Target {
    pub(crate) fn accepts(self, kind: Kind) -> bool {
        matches!(
            (self, kind),
            (Self::Mixed, _) | (Self::Mesh, Kind::Mesh) | (Self::Gaussian, Kind::Gaussian)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Domain {
    Vertex,
    Edge,
    Face,
    Splat,
}

impl Domain {
    pub fn kind(self) -> Kind {
        if self == Self::Splat {
            Kind::Gaussian
        } else {
            Kind::Mesh
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parameter {
    ObjectId,
    /// Exact integer in 1..=u64::MAX.
    PositiveRevision,
    Path,
    AssetKind,
    WorldFrame,
    LoadProfile,
    RowBoundary,
    Displacements,
    PositionsOnly,
    RbfControls,
    DeformParams,
    CageSpace,
    FfdCage,
    WeightMode,
    Rows,
    Domain,
    Predicate,
    SelectionId,
    NonemptyName,
    SelectionLiteral,
    EditScope,
    /// Signed finite canonical metres or a string with a length unit.
    Distance,
    Point,
    /// Dimensionless finite scalar in 0..=f64::MAX.
    NonnegativeGain,
    /// Dimensionless exact decimal in [0, 1], up to RATIO_PLACES.
    NormalizedOpacity,
    PositiveU32,
    Metric,
    Comparator,
    MetricLimit,
    Body,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// Unsigned integer up to u64::MAX.
    Count,
    /// Dimensionless exact decimal in [0, 1], up to RATIO_PLACES.
    Ratio,
    NonnegativeLength,
    Boolean,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Metric {
    pub name: &'static str,
    pub target: Target,
    pub limit: Limit,
    pub scope: Scope,
    pub supported: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Command {
    pub op: Op,
    pub name: &'static str,
    pub scope: Scope,
    pub target: Target,
    pub topic: &'static str,
    pub reversible: bool,
    pub parameters: &'static [Parameter],
}

use Scope::*;
use Target::*;

macro_rules! commands {
    ($($op:ident, $name:literal, $scope:ident, $kind:ident, $topic:literal, $rev:literal, [$($p:ident),*];)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Op { $($op),* }

        pub static COMMANDS: &[Command] = &[$(
            Command {
                op: Op::$op,
                name: $name,
                scope: $scope,
                target: $kind,
                topic: $topic,
                reversible: $rev,
                parameters: &[$(Parameter::$p),*],
            }
        ),*];
    };
}

commands! {
    On, "on", Scene, Mixed, "core", true, [ObjectId, PositiveRevision];
    Load, "load", Scene, Mixed, "core", true, [Path, AssetKind];
    LoadWorld, "load", Scene, Mixed, "gs", true, [Path, AssetKind, LoadProfile];
    Floaters, "gs.floaters", Object, Gaussian, "gs", true, [RowBoundary, RowBoundary, NormalizedOpacity];
    Rename, "rename", Object, Mixed, "core", true, [NonemptyName];
    Select, "select", Object, Mixed, "select", true, [Domain, Predicate];
    Use, "use", Object, Mixed, "select", true, [SelectionId];
    Rebind, "rebind", Object, Mixed, "select", true, [SelectionId];
    Delete, "delete", Selection, Mixed, "select", true, [];
    MoveX, "move_x", Object, Mesh, "deform", true, [Distance];
    MoveSelectionX, "move_x", Selection, Mesh, "deform", true, [SelectionLiteral, Distance];
    Deform, "deform", Object, Mixed, "deform", true, [EditScope, DeformParams];
    DeformFfd, "deform.ffd", Object, Mixed, "deform.ffd", true, [EditScope, CageSpace, FfdCage, WeightMode, Distance, Rows, Rows];
    ClipBox, "mesh.clip_box", Object, Mesh, "mesh.clip_box", true, [Point, Point];
    FillHoles, "mesh.fill_holes", Selection, Mesh, "mesh.fill_holes", true, [];
    FillById, "mesh.fill_holes", Object, Mesh, "mesh.fill_holes", true, [NonemptyName];
    Orient, "mesh.orient", Object, Mesh, "mesh.orient", true, [];
    SplitNonManifold, "mesh.split_nonmanifold", Object, Mesh, "mesh.split_nonmanifold", true, [];
    Remesh, "mesh.remesh", Selection, Mesh, "mesh.remesh", true, [Distance];
    Repair, "mesh.repair", Object, Mesh, "mesh.repair", true, [];
    CropWorldBox, "crop_world_box", Object, Gaussian, "gs", true, [Point, Point];
    SoftClip, "gs.soft_clip", Object, Gaussian, "gs", true, [Point, Point, NonnegativeGain, NonnegativeGain];
    Simplify, "mesh.simplify", Object, Mesh, "mesh.simplify", true, [PositiveU32];
    Opacity, "gs.opacity", Object, Gaussian, "gs", true, [EditScope, NormalizedOpacity];
    Tint, "tint", Object, Gaussian, "gs", true, [Distance, Distance, NonnegativeGain, NonnegativeGain];
    Arap, "mesh.arap", Object, Mesh, "mesh.arap", true, [WeightMode, Distance, Rows, Rows, Displacements, RowBoundary];
    WeightField, "weight.field", Object, Mixed, "weight.field", true, [WeightMode, Distance, Rows, Rows, Rows];
    DeformRbf, "deform.rbf", Object, Mixed, "deform.rbf", true, [PositionsOnly, WeightMode, Distance, RbfControls, Rows, Rows];
    Measure, "measure", Object, Mesh, "metrics", true, [Metric];
    Assert, "assert", Object, Mixed, "metrics", true, [Metric, Comparator, MetricLimit];
    When, "when", Object, Mixed, "metrics", true, [Metric, Comparator, MetricLimit, Body];
    PublishFile, "publish_file", Scene, Mixed, "export", false, [];
}

pub fn topic(name: &str) -> impl Iterator<Item = &'static Command> + '_ {
    COMMANDS.iter().filter(move |c| c.topic == name)
}

pub fn lookup(name: &str, arity: usize) -> Option<&'static Command> {
    let name = if matches!(name, "!box" | "gs.crop_world_box") {
        "crop_world_box"
    } else {
        name
    };
    COMMANDS
        .iter()
        .find(|c| c.name == name && c.parameters.len() == arity)
}

macro_rules! metric {
    ($name:literal, $target:ident, $scope:ident, $limit:ident, $supported:literal) => {
        Metric {
            name: $name,
            target: $target,
            scope: $scope,
            limit: Limit::$limit,
            supported: $supported,
        }
    };
}

pub static METRICS: &[Metric] = &[
    metric!("vertices", Mesh, Object, Count, true),
    metric!("faces", Mesh, Object, Count, true),
    metric!("splats", Gaussian, Object, Count, true),
    metric!("invalid", Mixed, Object, Count, true),
    metric!("changed", Mixed, Object, Count, true),
    metric!("fraction", Mixed, Selection, Ratio, true),
    metric!("deleted_fraction", Mixed, Object, Ratio, true),
    metric!("deviation_max", Mesh, Object, NonnegativeLength, true),
    metric!("volume_loss", Mesh, Object, Ratio, true),
    metric!("wall_min_m", Mesh, Object, NonnegativeLength, true),
    metric!("hausdorff_max", Mesh, Object, NonnegativeLength, true),
    metric!("wall_min", Mesh, Object, NonnegativeLength, false),
    metric!("self_intersections", Mesh, Object, Count, false),
    metric!("roundtrip.ok", Mixed, Object, Boolean, false),
];
