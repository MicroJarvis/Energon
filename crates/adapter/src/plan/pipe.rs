//! Protocol §03. Only names, shorthand pins and outer separators are DSL
//! syntax. Each argument (including a when body) is still a JSON value.
use super::{BadArgs, Builder, Check, Context, Error, Plan, Prepared, Reader, Value};

/// Compile a bare pipeline without consulting live versions, e.g. for replay.
pub fn parse_pipe(pipe: &str) -> Result<Plan, Error> {
    Ok(Builder::start(None).pipeline(pipe)?.plan)
}

/// Compile a bare pipeline against the same snapshot metadata as JSON.
pub fn preflight_pipe(pipe: &str, context: &Context) -> Result<Prepared, Error> {
    Builder::new(context).pipeline(pipe)
}

impl Builder<'_> {
    pub(super) fn pipeline(mut self, pipe: &str) -> Result<Prepared, Error> {
        let mut r = Reader(pipe);
        loop {
            let more = self.pipe_step(&mut r).map_err(|code| self.error(code))?;
            if !more {
                return self.finish();
            }
        }
    }

    fn pipe_step(&mut self, r: &mut Reader) -> Check<bool> {
        self.begin()?;
        r.space();
        let start = r.0;
        r.0 =
            start.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'));
        let token = &start[..start.len() - r.0.len()];
        r.space();
        let (name, args) = if r.eat("@") {
            r.space();
            let rev = r.number()?;
            (
                "on",
                vec![Value::String(token.into()), Value::Number(rev.into())],
            )
        } else {
            (token, self.argument_list(token, r, "(", ")")?)
        };
        // Close this entire step before checking its signature, snapshot
        // or children. A trailing suffix must not be mistaken for a new op.
        r.space();
        let more = r.eat("|");
        if !more && !r.0.is_empty() {
            return Err(BadArgs);
        }
        self.append(name, &args)?;
        Ok(more)
    }
}
