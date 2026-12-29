//! Canonical IR and shared compiler for JSON and pipeline front ends.
mod pipe;
pub use pipe::{parse_pipe, preflight_pipe};

use crate::json::{Reader, Result as Check, Value, field, finite};
use crate::registry::{
    self, Command, Domain, Kind, Limit, MAX_STEPS, METRICS, Metric, Parameter, Scope,
};
use crate::snapshot::{Context, Read, State};
use Code::*;
use energon_domain::LengthUnit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    Storage(energon_domain::StorageError),
    BadArgs,
    AssertFailed,
    Indeterminate,
    UndefinedMetric,
    Unsupported,
    NonAtomic,
    StaleRev,
    StaleSelection,
    StaleView,
    EmptySelection,
    ResourceLimit,
    SessionExpired,
    UnitUnknown,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Storage(e) => e.code(),
            BadArgs => "bad_args",
            AssertFailed => "assert_failed",
            Indeterminate => "indeterminate",
            UndefinedMetric => "undefined_metric",
            Unsupported => "unsupported",
            NonAtomic => "non_atomic",
            StaleRev => "stale_rev",
            StaleSelection => "stale_selection",
            StaleView => "stale_view",
            EmptySelection => "empty_selection",
            ResourceLimit => "resource_limit",
            SessionExpired => "session_expired",
            UnitUnknown => "unit_unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    pub code: Code,
    pub first_error_step: usize,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} at step {}",
            self.code.as_str(),
            self.first_error_step
        )
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Comparison {
    fn parse(s: &str) -> Check<Self> {
        Ok(match s {
            "==" => Self::Eq,
            "!=" => Self::Ne,
            "<" => Self::Lt,
            "<=" => Self::Le,
            ">" => Self::Gt,
            ">=" => Self::Ge,
            _ => return Err(BadArgs),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Argument {
    Object(String),
    Revision(u64),
    Text(String),
    Asset(Kind),
    Domain(Domain),
    Predicate {
        field: String,
        cmp: Comparison,
        value: f64,
    },
    Selection(String),
    Rows(Vec<u32>),
    RbfControls(Vec<(u32, [f64; 3])>),
    Ffd(Box<energon_domain::deform::ffd::Lattice>),
    WeightMode(energon_domain::weight_field::Mode),
    Scope(Scope),
    Metres(f64),
    Point([f64; 3]),
    Displacements(Vec<[f64; 3]>),
    Scalar(f64),
    Count(u64),
    Metric(&'static Metric),
    Compare(Comparison),
    Boolean(bool),
    /// Exact, normalized decimal ratio for integer cross multiplication.
    Ratio {
        numerator: u64,
        denominator: u64,
    },
    /// Number of immediately following steps guarded by this when.
    Body(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub command: &'static Command,
    pub args: Vec<Argument>,
}

impl Step {
    pub(crate) fn lists_boundaries(&self) -> bool {
        self.command.op == registry::Op::FillById
            && matches!(&self.args[..], [Argument::Text(id)] if id == "list")
    }
}

/// Flattened in protocol order, including when and its body. Index + 1 is
/// the diagnostic step. Only the compiler can construct a Plan.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan(Vec<Step>);

impl Plan {
    pub fn steps(&self) -> &[Step] {
        &self.0
    }

    /// Repeat against a pinned snapshot, e.g. after the B4 key lookup.
    pub fn check(&self, context: &Context) -> Result<Vec<Read>, Error> {
        let mut state = State::default();
        for (index, step) in self.0.iter().enumerate() {
            state
                .visit(step, index + 1, Some(context))
                .map_err(|code| Error {
                    code,
                    first_error_step: index + 1,
                })?;
        }
        Ok(state.reads)
    }
}

#[derive(Debug, PartialEq)]
pub struct Prepared {
    pub plan: Plan,
    pub reads: Vec<Read>,
    pub output: Option<crate::request::PostCommit>,
}

pub(crate) fn id(s: &str, prefixes: &str) -> Check<()> {
    let mut chars = s.chars();
    let prefix = chars.next().ok_or(BadArgs)?;
    let digits = chars.as_str();
    if !prefixes.contains(prefix)
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || digits.parse::<u64>().is_err()
    {
        return Err(BadArgs);
    }
    Ok(())
}

fn metres(value: &Value) -> Check<f64> {
    if let Value::Number(n) = value {
        return finite(n);
    }
    explicit_metres(value.text()?)
}

fn explicit_metres(s: &str) -> Check<f64> {
    let mut reader = Reader(s);
    // Reader checks syntax and source range. Scale the original decimal
    // token so only the final conversion to metres rounds the plan value.
    let token = reader.number()?;
    let unit = LengthUnit::from_str_strict(reader.0).map_err(|_| BadArgs)?;
    let (factor, shift): (u32, i128) = match unit {
        LengthUnit::Meter => return finite(token),
        LengthUnit::Centimeter => (1, -2),
        LengthUnit::Millimeter => (1, -3),
        LengthUnit::Micrometer => (1, -6),
        LengthUnit::Kilometer => (1, 3),
        LengthUnit::Inch => (254, -4),
        LengthUnit::Foot => (3048, -4),
    };
    let (mantissa, exp) = token.split_once(['e', 'E']).unwrap_or((token, "0"));
    // Zero permits arbitrarily large exponents and retains its sign.
    if !mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
        return finite(mantissa);
    }
    let exp = i128::from(exp.parse::<i64>().map_err(|_| BadArgs)?) + shift;
    if factor == 1 {
        return finite(&format!("{mantissa}e{exp}"));
    }

    // Inches and feet also need an exact integer product. Keep every
    // digit, including those beyond the precision of any fixed-size int.
    let (sign, magnitude) = mantissa
        .strip_prefix('-')
        .map_or(("", mantissa), |n| ("-", n));
    let places = magnitude.split_once('.').map_or(0, |(_, f)| f.len());
    let mut digits = magnitude.replace('.', "").into_bytes();
    let mut carry = 0;
    for d in digits.iter_mut().rev() {
        let product = u32::from(*d - b'0') * factor + carry;
        *d = b'0' + (product % 10) as u8;
        carry = product / 10;
    }
    let digits = std::str::from_utf8(&digits).map_err(|_| BadArgs)?;
    finite(&format!("{sign}{carry}{digits}e{}", exp - places as i128))
}

// Limit decimal precision explicitly instead of rounding a threshold across
// a boundary. The product of either component with a u64 count fits u128.
fn ratio(s: &str) -> Check<Argument> {
    let n = finite(s)?;
    if !(0.0..=1.0).contains(&n) {
        return Err(BadArgs);
    }
    if n == 0. {
        return Ok(Argument::Ratio {
            numerator: 0,
            denominator: 1,
        });
    }
    let (mantissa, exp) = s.split_once(['e', 'E']).unwrap_or((s, "0"));
    let exp = exp.parse::<i64>().map_err(|_| BadArgs)?;
    let decimals = mantissa.split_once('.').map_or(0, |(_, f)| f.len());
    let digits = mantissa.replace('.', "");
    let trimmed = digits.trim_end_matches('0');
    let places = decimals as i128 - i128::from(exp) - (digits.len() - trimmed.len()) as i128;
    if !(0..=i128::from(registry::RATIO_PLACES)).contains(&places) {
        return Err(BadArgs);
    }
    let denominator = 10_u64.pow(places as u32);
    let numerator = trimmed.parse::<u64>().map_err(|_| BadArgs)?;
    if numerator > denominator {
        return Err(BadArgs);
    }
    Ok(Argument::Ratio {
        numerator,
        denominator,
    })
}

// M0 whitelist. Do not forward unchecked expressions to the executor.
fn predicate(domain: Domain, s: &str) -> Check<Argument> {
    let pos = s.find(['<', '>', '=', '!']).ok_or(BadArgs)?;
    let field = s[..pos].trim();
    let rest = &s[pos..];
    let op = ["==", "!=", "<=", ">=", "<", ">"]
        .into_iter()
        .find(|s| rest.starts_with(s))
        .ok_or(BadArgs)?;
    let literal = rest[op.len()..].trim();
    let value = match field {
        "opacity" if domain == Domain::Splat => {
            let mut r = Reader(literal);
            let n = r.number()?;
            r.end()?;
            ratio(n)?;
            finite(n)?
        }
        "row" if domain == Domain::Face => {
            literal.parse::<u32>().map(f64::from).map_err(|_| BadArgs)?
        }
        "x" | "y" | "z" => explicit_metres(literal)?,
        _ => return Err(BadArgs),
    };
    Ok(Argument::Predicate {
        field: field.to_owned(),
        cmp: Comparison::parse(op)?,
        value,
    })
}

fn point(v: &Value) -> Check<[f64; 3]> {
    let [x, y, z] = v.array()? else {
        return Err(BadArgs);
    };
    Ok([metres(x)?, metres(y)?, metres(z)?])
}

fn parameter(p: Parameter, v: &Value, prior: &[Argument]) -> Check<Argument> {
    use Argument as A;
    use Parameter::*;
    let rows = |values: &[Value]| -> Check<A> {
        Ok(A::Rows(
            values
                .iter()
                .map(|v| v.number()?.parse::<u32>().map_err(|_| BadArgs))
                .collect::<Check<_>>()?,
        ))
    };
    Ok(match p {
        Displacements => A::Displacements(
            v.array()?
                .iter()
                .map(|point| {
                    let [x, y, z] = point.array()? else {
                        return Err(BadArgs);
                    };
                    Ok([metres(x)?, metres(y)?, metres(z)?].map(|x| if x == 0. { 0. } else { x }))
                })
                .collect::<Check<_>>()?,
        ),
        DeformParams => return Err(BadArgs), // Expanded by decode before scalar validation.
        CageSpace if matches!(v.text()?, "local" | "world") => A::Text(v.text()?.into()),
        CageSpace => return Err(BadArgs),
        FfdCage => {
            let [shape, min, max, offsets] = v.array()? else {
                return Err(BadArgs);
            };
            let [x, y, z] = shape.array()? else {
                return Err(BadArgs);
            };
            let count = |n: &Value| n.number()?.parse::<usize>().map_err(|_| BadArgs);
            let lattice = energon_domain::deform::ffd::Lattice::new(
                [count(x)?, count(y)?, count(z)?],
                point(min)?,
                point(max)?,
                offsets.array()?.iter().map(point).collect::<Check<_>>()?,
            )
            .map_err(|_| BadArgs)?;
            A::Ffd(Box::new(lattice))
        }
        WeightMode => A::WeightMode(match v.text()? {
            "euclidean" => energon_domain::weight_field::Mode::Euclidean,
            "geodesic" => energon_domain::weight_field::Mode::Geodesic,
            _ => return Err(BadArgs),
        }),
        Rows => rows(v.array()?)?,
        PositionsOnly if v.text()? == "positions" => A::Text("positions".into()),
        PositionsOnly => return Err(BadArgs),
        RbfControls => {
            let values = v.array()?;
            if values.len() > energon_domain::rbf::MAX_CONTROLS {
                return Err(ResourceLimit);
            }
            let mut controls = Vec::with_capacity(values.len());
            for value in values {
                let [row, x, y, z] = value.array()? else {
                    return Err(BadArgs);
                };
                let row = row.number()?.parse::<u32>().map_err(|_| BadArgs)?;
                let delta =
                    [metres(x)?, metres(y)?, metres(z)?].map(|v| if v == 0. { 0. } else { v });
                controls.push((row, delta));
            }
            controls.sort_unstable_by_key(|(row, delta)| (*row, delta.map(f64::to_bits)));
            A::RbfControls(controls)
        }
        ObjectId => {
            id(v.text()?, "mg")?;
            A::Object(v.text()?.into())
        }
        SelectionId => {
            id(v.text()?, "s")?;
            A::Selection(v.text()?.into())
        }
        RowBoundary => A::Count(u64::from(v.number()?.parse::<u32>().map_err(|_| BadArgs)?)),
        WorldFrame => {
            if !matches!(prior, [_, A::Asset(Kind::Gaussian)]) || v.text()? != "world" {
                return Err(BadArgs);
            }
            A::Text("world".into())
        }
        LoadProfile => match (prior, v.text()?) {
            ([_, A::Asset(Kind::Gaussian)], "world") => A::Text("world".into()),
            ([_, A::Asset(Kind::Mesh)], "obj-bundle-v1") => A::Text("obj-bundle-v1".into()),
            _ => return Err(BadArgs),
        },
        PositiveRevision => A::Revision(v.positive()?),
        Path | NonemptyName => A::Text(v.text()?.into()),
        AssetKind => A::Asset(match v.text()? {
            "mesh" => Kind::Mesh,
            "gs" => Kind::Gaussian,
            _ => return Err(BadArgs),
        }),
        SelectionLiteral | EditScope => A::Scope(match v.text()? {
            "whole" if p == EditScope => Scope::Object,
            "selection" => Scope::Selection,
            _ => return Err(BadArgs),
        }),
        Domain => A::Domain(match v.text()? {
            "vertex" => registry::Domain::Vertex,
            "edge" => registry::Domain::Edge,
            "face" => registry::Domain::Face,
            "splat" => registry::Domain::Splat,
            _ => return Err(BadArgs),
        }),
        Predicate => {
            let [A::Domain(d)] = prior else {
                return Err(BadArgs);
            };
            if let Value::Array(values) = v {
                rows(values)?
            } else {
                predicate(*d, v.text()?)?
            }
        }
        Distance => A::Metres(metres(v)?),
        Point => A::Point(point(v)?),
        PositiveU32 => {
            let n = v.positive()?;
            if n > u64::from(u32::MAX) {
                return Err(BadArgs);
            }
            A::Count(n)
        }
        NormalizedOpacity => ratio(v.number()?)?,
        NonnegativeGain => {
            let n = finite(v.number()?)?;
            if n < 0. {
                return Err(BadArgs);
            }
            A::Scalar(n)
        }
        Metric => {
            let name = v.text()?;
            let metric = METRICS.iter().find(|m| m.name == name).ok_or(Unsupported)?;
            if !metric.supported {
                return Err(Unsupported);
            }
            A::Metric(metric)
        }
        Comparator => A::Compare(Comparison::parse(v.text()?)?),
        MetricLimit => {
            let [A::Metric(m), A::Compare(cmp)] = prior else {
                return Err(BadArgs);
            };
            match m.limit {
                Limit::Count => A::Count(v.number()?.parse().map_err(|_| BadArgs)?),
                Limit::Ratio => ratio(v.number()?)?,
                Limit::NonnegativeLength => {
                    let n = metres(v)?;
                    if n < 0. {
                        return Err(BadArgs);
                    }
                    A::Metres(n)
                }
                Limit::Boolean => {
                    let Value::Bool(b) = v else {
                        return Err(BadArgs);
                    };
                    if !matches!(cmp, Comparison::Eq | Comparison::Ne) {
                        return Err(BadArgs);
                    }
                    A::Boolean(*b)
                }
            }
        }
        Body => {
            let len = v.array()?.len();
            if len == 0 {
                return Err(BadArgs);
            }
            A::Body(len)
        }
    })
}

fn decode(name: &str, values: &[Value]) -> Check<Step> {
    let command = registry::lookup(name, values.len()).ok_or(BadArgs)?;
    if !command.reversible {
        return Err(NonAtomic);
    }
    // Lower the protocol's named form to exactly the positional IR, including
    // key fingerprints. A new solver must declare its own closed parameter set.
    if command.op == registry::Op::Deform {
        let [scope, params] = values else {
            return Err(BadArgs);
        };
        let params = params.object()?;
        let keys = ["space", "cage", "mode", "radius", "controls", "fixed"];
        if params.len() != keys.len() + 1 || field(params, "kind")?.text()? != "ffd" {
            return Err(BadArgs);
        }
        let command = registry::lookup("deform.ffd", keys.len() + 1).ok_or(BadArgs)?;
        let mut args = vec![parameter(Parameter::EditScope, scope, &[])?];
        for (key, &p) in keys.into_iter().zip(&command.parameters[1..]) {
            args.push(parameter(p, field(params, key)?, &args)?);
        }
        return Ok(Step { command, args });
    }
    let mut args = Vec::with_capacity(values.len());
    for (&p, v) in command.parameters.iter().zip(values) {
        args.push(parameter(p, v, &args)?);
    }
    if let [Argument::Point(lo), Argument::Point(hi)] = args.as_slice()
        && (0..3).any(|i| lo[i] > hi[i])
    {
        return Err(BadArgs);
    }
    if command.op == registry::Op::Remesh
        && !matches!(args.as_slice(), [Argument::Metres(length)] if *length > 0. && length.is_finite())
    {
        return Err(BadArgs);
    }
    if command.op == registry::Op::Tint
        && let [Argument::Metres(lo), Argument::Metres(hi), ..] = &args[..]
        && lo > hi
    {
        return Err(BadArgs);
    }
    if let (
        registry::Op::Floaters,
        [
            Argument::Count(start),
            Argument::Count(end),
            Argument::Ratio {
                numerator,
                denominator,
            },
        ],
    ) = (command.op, args.as_slice())
        && (start > end || u128::from(*numerator) * 20 > u128::from(*denominator))
    {
        return Err(BadArgs);
    }
    if command.op == registry::Op::SoftClip
        && let [
            Argument::Point(_),
            Argument::Point(_),
            Argument::Scalar(sigma),
            Argument::Scalar(tolerance),
        ] = args.as_slice()
        && (!sigma.is_finite()
            || *sigma <= 0.0
            || *sigma > 1.0e6
            || !tolerance.is_finite()
            || *tolerance > 1.0)
    {
        return Err(BadArgs);
    }
    Ok(Step { command, args })
}

/// Both front ends feed the same positional JSON values into this builder.
/// A failed push consumes the builder, so no executable prefix escapes.
pub struct Builder<'a> {
    context: Option<&'a Context>,
    state: State,
    steps: Vec<Step>,
    current: usize,
}

impl<'a> Builder<'a> {
    pub fn new(context: &'a Context) -> Self {
        Self::start(Some(context))
    }

    fn start(context: Option<&'a Context>) -> Self {
        Self {
            context,
            state: State::default(),
            steps: vec![],
            current: 1,
        }
    }

    fn error(&self, code: Code) -> Error {
        Error {
            code,
            first_error_step: self.current.max(1),
        }
    }

    fn begin(&mut self) -> Check<()> {
        self.current = self.steps.len() + 1;
        if self.current > MAX_STEPS {
            return Err(BadArgs);
        }
        Ok(())
    }

    fn append(&mut self, name: &str, values: &[Value]) -> Check<()> {
        let step = decode(name, values)?;
        self.state.visit(&step, self.current, self.context)?;
        let conditional = matches!(step.args.last(), Some(Argument::Body(_)));
        self.steps.push(step);
        if conditional {
            for child in values.last().ok_or(BadArgs)?.array()? {
                self.begin()?;
                let obj = child.object()?;
                if obj.len() != 2 {
                    return Err(BadArgs);
                }
                self.append(field(obj, "op")?.text()?, field(obj, "args")?.array()?)?;
            }
        }
        Ok(())
    }

    // Parse only after the enclosing step is closed and the command known.
    // Keep at most one failing child beyond the remaining step budget.
    fn body(&self, json: &str) -> Value {
        let mut children = vec![];
        let mut index = 0;
        let result = Reader(json).array(|r, i| {
            index = i;
            if self.current + i + 1 > MAX_STEPS {
                return Err(BadArgs);
            }
            children.push(r.value(0)?);
            Ok(())
        });
        if result.is_err() {
            // A null operation is invalid. Retain the failed position so
            // append checks the guard and all preceding children first.
            children.truncate(index);
            children.push(Value::Null);
        }
        Value::Array(children)
    }

    fn arguments(&self, name: &str, json: &str) -> Check<Vec<Value>> {
        let mut r = Reader(json);
        let args = self.argument_list(name, &mut r, "[", "]")?;
        r.end()?;
        Ok(args)
    }

    fn argument_list(
        &self,
        name: &str,
        r: &mut Reader,
        open: &str,
        close: &str,
    ) -> Check<Vec<Value>> {
        let mut args = vec![];
        r.list(open, close, |r, i| {
            let param = registry::COMMANDS
                .iter()
                .filter(|c| c.name == name)
                .find_map(|c| c.parameters.get(i))
                .ok_or(BadArgs)?;
            args.push(match param {
                Parameter::Body => self.body(r.take_array()?),
                Parameter::Displacements
                | Parameter::DeformParams
                | Parameter::FfdCage
                | Parameter::Point
                | Parameter::Predicate
                | Parameter::Rows
                | Parameter::RbfControls => r.value(0)?,
                _ if r.0.starts_with(['[', '{']) => return Err(BadArgs),
                _ => r.value(0)?,
            });
            Ok(())
        })?;
        Ok(args)
    }

    fn operation(&mut self, r: &mut Reader) -> Check<()> {
        self.begin()?;
        let mut name = None;
        let mut args = None;
        r.object(|r, key| {
            match key.as_str() {
                "op" => name = Some(r.value(0)?.text()?.to_owned()),
                "args" => args = Some(r.take_array()?),
                _ => return Err(BadArgs),
            }
            Ok(())
        })?;
        let name = name.ok_or(BadArgs)?;
        let args = self.arguments(&name, args.ok_or(BadArgs)?)?;
        self.append(&name, &args)
    }

    /// Pipeline adapter: expand the object shorthand to on, then pass the
    /// literal argument array for each operation, with no textual substitution.
    pub fn push(mut self, name: &str, json_args: &str) -> Result<Self, Error> {
        self.begin()
            .and_then(|()| self.arguments(name, json_args))
            .and_then(|args| self.append(name, &args))
            .map_err(|code| self.error(code))?;
        Ok(self)
    }

    pub fn finish(self) -> Result<Prepared, Error> {
        if self.steps.is_empty() {
            return Err(self.error(BadArgs));
        }
        // A G01 preview must run on the entry root in a read-only batch.
        if let Some(i) = self
            .steps
            .iter()
            .position(|s| s.command.op == registry::Op::Floaters)
            && (i != 1 || self.steps.len() != 2)
        {
            return Err(Error {
                code: BadArgs,
                first_error_step: i + 1,
            });
        }
        Ok(Prepared {
            plan: Plan(self.steps),
            reads: self.state.reads,
            output: None,
        })
    }

    fn batch(&mut self, r: &mut Reader) -> Check<()> {
        r.array(|r, _| self.operation(r))?;
        if self.steps.is_empty() {
            return Err(BadArgs);
        }
        Ok(())
    }

    fn compile(mut self, json: &str) -> Result<Prepared, Error> {
        let mut r = Reader(json);
        self.batch(&mut r)
            .and_then(|()| r.end())
            .map_err(|code| self.error(code))?;
        self.finish()
    }
}

/// Parse a bare p array without consulting live revisions (B4 may replay).
pub fn parse(json: &str) -> Result<Plan, Error> {
    Ok(Builder::start(None).compile(json)?.plan)
}

/// Parse and validate in step order against read-only session metadata.
pub fn preflight(json: &str, context: &Context) -> Result<Prepared, Error> {
    Builder::new(context).compile(json)
}

enum Batch<'a> {
    Array(&'a str),
    Pipe(String),
}

fn envelope(json: &str) -> Check<(String, Batch<'_>, Option<Value>)> {
    let mut key = None;
    let mut batch = None;
    let mut output = None;
    let mut r = Reader(json);
    r.object(|r, k| {
        match k.as_str() {
            "key" => key = Some(r.value(0)?.text()?.to_owned()),
            "output" => output = Some(r.value(0)?),
            "strict" if r.value(0)? == Value::Bool(true) => (),
            "p" if r.0.starts_with('"') => batch = Some(Batch::Pipe(r.string()?)),
            "p" => batch = Some(Batch::Array(r.take_array()?)),
            _ => return Err(BadArgs),
        }
        Ok(())
    })?;
    r.end()?;
    Ok((key.ok_or(BadArgs)?, batch.ok_or(BadArgs)?, output))
}

/// Validate the complete eval envelope before checking any operation.
pub fn eval(json: &str, context: &Context) -> Result<(String, Prepared), Error> {
    compile_eval(json, Some(context))
}

pub(crate) fn compile_eval(
    json: &str,
    context: Option<&Context>,
) -> Result<(String, Prepared), Error> {
    let outer = |code| Error {
        code,
        first_error_step: 1,
    };
    let (key, batch, output) = envelope(json).map_err(outer)?;
    let output = output
        .as_ref()
        .map(crate::request::post_commit)
        .transpose()
        .map_err(outer)?;
    let builder = Builder::start(context);
    let mut ready = match batch {
        Batch::Array(json) => builder.compile(json)?,
        Batch::Pipe(pipe) => builder.pipeline(&pipe)?,
    };
    if let Some(child) = output {
        child.validate_target(&ready.plan).map_err(outer)?;
        ready.output = Some(child);
    }
    Ok((key, ready))
}
