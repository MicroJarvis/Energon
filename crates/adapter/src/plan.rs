//! Canonical IR and shared compiler for JSON and pipeline front ends.
use crate::json::{Reader, Result as Check, Value, field, finite};
use crate::registry::{
    self, Command, Domain, Kind, Limit, MAX_STEPS, METRICS, Metric, Parameter, Scope,
};
use crate::snapshot::{Context, Read, State};
use Code::*;
use energon_domain::LengthUnit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    BadArgs,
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
            BadArgs => "bad_args",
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
    Scope(Scope),
    Metres(f64),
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
    let mut reader = Reader(value.text()?);
    let raw = finite(reader.number()?)?;
    let unit = LengthUnit::from_str_strict(reader.0).map_err(|_| BadArgs)?;
    let result = unit
        .convert_to(raw, LengthUnit::Meter)
        .map_err(|_| BadArgs)?;
    if !result.is_finite() || (raw != 0. && result == 0.) {
        return Err(BadArgs);
    }
    Ok(result)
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
    let mut r = Reader(rest[op.len()..].trim());
    let n = r.number()?;
    let value = match field {
        "opacity" if domain == Domain::Splat => {
            r.end()?;
            ratio(n)?;
            finite(n)?
        }
        "x" | "y" | "z" => metres(&Value::String(format!("{n}{}", r.0)))?,
        _ => return Err(BadArgs),
    };
    Ok(Argument::Predicate {
        field: field.to_owned(),
        cmp: Comparison::parse(op)?,
        value,
    })
}

fn parameter(p: Parameter, v: &Value, prior: &[Argument]) -> Check<Argument> {
    use Argument as A;
    use Parameter::*;
    Ok(match p {
        ObjectId => {
            id(v.text()?, "mg")?;
            A::Object(v.text()?.into())
        }
        SelectionId => {
            id(v.text()?, "s")?;
            A::Selection(v.text()?.into())
        }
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
            predicate(*d, v.text()?)?
        }
        Distance => A::Metres(metres(v)?),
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
    let mut args = Vec::with_capacity(values.len());
    for (&p, v) in command.parameters.iter().zip(values) {
        args.push(parameter(p, v, &args)?);
    }
    if command.op == registry::Op::Tint
        && let [Argument::Metres(lo), Argument::Metres(hi), ..] = &args[..]
        && lo > hi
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

    fn arguments(&mut self, r: &mut Reader, name: Option<&str>) -> Check<Vec<Value>> {
        let parent = self.current;
        let mut args = vec![];
        r.array(|r, i| {
            // JSON permits args before op. Only a conditional signature has
            // a body, and only that parameter consumes protocol steps.
            let mut candidates = registry::COMMANDS
                .iter()
                .filter(|c| name.is_none_or(|n| n == c.name) && i < c.parameters.len())
                .peekable();
            if candidates.peek().is_none() {
                return Err(BadArgs);
            }
            if r.0.starts_with('[')
                && let Some(command) = candidates.find(|c| c.parameters[i] == Parameter::Body)
            {
                let mut body = vec![];
                let result = r.array(|r, index| {
                    self.current = parent + index + 1;
                    if self.current > MAX_STEPS {
                        return Err(BadArgs);
                    }
                    body.push(r.value(0)?);
                    Ok(())
                });
                let last = self.current;
                self.current = parent;
                if let Err(code) = result {
                    // Include the failing position in the guard's length.
                    // A null op is invalid. Checking this prefix gives any
                    // earlier rejection precedence over a syntax/limit error.
                    body.resize_with(last - parent, || Value::Null);
                    args.push(Value::Array(body));
                    self.append(command.name, &args)?;
                    self.current = last;
                    return Err(code);
                }
                args.push(Value::Array(body));
            } else {
                args.push(r.value(0)?);
            }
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
                "args" => args = Some(self.arguments(r, name.as_deref())?),
                _ => return Err(BadArgs),
            }
            Ok(())
        })?;
        self.append(&name.ok_or(BadArgs)?, &args.ok_or(BadArgs)?)
    }

    /// Pipeline adapter: expand the object shorthand to on, then pass the
    /// literal argument array for each operation, with no textual substitution.
    pub fn push(mut self, name: &str, json_args: &str) -> Result<Self, Error> {
        let mut r = Reader(json_args);
        self.begin()
            .and_then(|()| self.arguments(&mut r, Some(name)))
            .and_then(|args| {
                r.end()?;
                self.append(name, &args)
            })
            .map_err(|code| self.error(code))?;
        Ok(self)
    }

    pub fn finish(self) -> Result<Prepared, Error> {
        if self.steps.is_empty() {
            return Err(self.error(BadArgs));
        }
        Ok(Prepared {
            plan: Plan(self.steps),
            reads: self.state.reads,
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

/// Validate the eval arguments, excluding the outer transport/tool name.
pub fn eval(json: &str, context: &Context) -> Result<(String, Prepared), Error> {
    let mut builder = Builder::new(context);
    let mut key = None;
    let mut r = Reader(json);
    r.object(|r, k| {
        builder.current = 1;
        match k.as_str() {
            "key" => key = Some(r.value(0)?.text()?.to_owned()),
            "strict" if r.value(0)? == Value::Bool(true) => (),
            "p" => builder.batch(r)?,
            _ => return Err(BadArgs),
        }
        builder.current = 1;
        Ok(())
    })
    .and_then(|()| r.end())
    .map_err(|code| builder.error(code))?;
    Ok((key.ok_or(builder.error(BadArgs))?, builder.finish()?))
}
