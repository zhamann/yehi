use anyhow::{Context, Result, anyhow, bail};
use std::f64::consts::{E, PI};

/// Variables an expression can read. Unknown names are rejected at parse time.
#[derive(Clone, Copy, Default)]
pub struct Vars {
    /// Layer-local time in seconds.
    pub t: f64,
    /// Composition time in seconds.
    pub time: f64,
    /// Composition frame number.
    pub frame: f64,
    /// The layer's duration in seconds.
    pub dur: f64,
    /// Glyph index and glyph count (text `glyphs` properties only).
    pub i: f64,
    pub n: f64,
}

/// Where an expression is used, which decides the variables it can read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Layer,
    Glyph,
}

type Call1 = fn(f64) -> f64;
type Call2 = fn(f64, f64) -> f64;
type Call3 = fn(f64, f64, f64) -> f64;
type Call5 = fn(f64, f64, f64, f64, f64) -> f64;

/// A parsed expression. Parts that read no variables are already evaluated, so a constant is a `Num`.
#[derive(Clone, Debug)]
pub enum Expr {
    Num(f64),
    Var(fn(&Vars) -> f64),
    Call1(Call1, Box<[Expr; 1]>),
    Call2(Call2, Box<[Expr; 2]>),
    Call3(Call3, Box<[Expr; 3]>),
    Call5(Call5, Box<[Expr; 5]>),
}

#[derive(Clone, Copy)]
enum Func {
    One(Call1),
    Two(Call2),
    Three(Call3),
    Five(Call5),
}

const LAYER_VARS: &[(&str, Expr)] = &[
    ("t", Expr::Var(|v| v.t)),
    ("time", Expr::Var(|v| v.time)),
    ("frame", Expr::Var(|v| v.frame)),
    ("dur", Expr::Var(|v| v.dur)),
    ("pi", Expr::Num(PI)),
    ("PI", Expr::Num(PI)),
    ("e", Expr::Num(E)),
    ("E", Expr::Num(E)),
];

const GLYPH_VARS: &[(&str, Expr)] = &[("i", Expr::Var(|v| v.i)), ("n", Expr::Var(|v| v.n))];

const FUNCTIONS: &[(&str, Func)] = &[
    ("sin", Func::One(f64::sin)),
    ("cos", Func::One(f64::cos)),
    ("tan", Func::One(f64::tan)),
    ("asin", Func::One(f64::asin)),
    ("acos", Func::One(f64::acos)),
    ("atan", Func::One(f64::atan)),
    ("atan2", Func::Two(f64::atan2)),
    ("sqrt", Func::One(f64::sqrt)),
    ("exp", Func::One(f64::exp)),
    ("log", Func::One(f64::ln)),
    ("pow", Func::Two(f64::powf)),
    ("abs", Func::One(f64::abs)),
    ("min", Func::Two(f64::min)),
    ("max", Func::Two(f64::max)),
    ("clamp", Func::Three(|x, a, b| x.clamp(a.min(b), b.max(a)))),
    ("floor", Func::One(f64::floor)),
    ("ceil", Func::One(f64::ceil)),
    ("round", Func::One(f64::round)),
    ("fract", Func::One(|x| x - x.floor())),
    ("sign", Func::One(|x| f64::from(x > 0.0) - f64::from(x < 0.0))),
    ("mix", Func::Three(mix)),
    ("lerp", Func::Three(mix)),
    ("step", Func::Two(|edge, x| f64::from(x >= edge))),
    ("smoothstep", Func::Three(|a, b, x| smooth(unit((x - a) / (b - a))))),
    ("remap", Func::Five(|x, in_lo, in_hi, lo, hi| mix(lo, hi, unit((x - in_lo) / (in_hi - in_lo))))),
    ("rand", Func::One(hash)),
    ("noise", Func::One(noise1)),
    ("noise2", Func::Two(noise2)),
];

/// Easing curves, for expressions and keyframes. Input is clamped to 0..1.
pub const EASINGS: &[(&str, Call1)] = &[
    ("linear", unit),
    ("inSine", |x| 1.0 - (unit(x) * PI / 2.0).cos()),
    ("outSine", |x| (unit(x) * PI / 2.0).sin()),
    ("inOutSine", |x| -((PI * unit(x)).cos() - 1.0) / 2.0),
    ("inQuad", |x| quad(unit(x))),
    ("outQuad", |x| ease_out(quad, x)),
    ("inOutQuad", |x| ease_in_out(quad, x)),
    ("inCubic", |x| cubic(unit(x))),
    ("outCubic", |x| ease_out(cubic, x)),
    ("inOutCubic", |x| ease_in_out(cubic, x)),
    ("inQuart", |x| quart(unit(x))),
    ("outQuart", |x| ease_out(quart, x)),
    ("inOutQuart", |x| ease_in_out(quart, x)),
    ("inExpo", |x| expo(unit(x))),
    ("outExpo", |x| ease_out(expo, x)),
    ("inOutExpo", |x| ease_in_out(expo, x)),
    ("inBack", |x| back(1.70158, unit(x))),
    ("outBack", |x| ease_out(|x| back(1.70158, x), x)),
    ("inOutBack", |x| ease_in_out(|x| back(1.70158 * 1.525, x), x)),
    ("outElastic", |x| elastic(unit(x))),
    ("outBounce", |x| bounce(unit(x))),
];

/// Each operator's symbol, precedence, and the lowest precedence its right side may hold. Where one symbol
/// starts another, the longer comes first.
#[expect(clippy::float_cmp, reason = "the expression language's == and != compare exactly, like WGSL's")]
const OPERATORS: &[(&str, u8, u8, Call2)] = &[
    ("||", 1, 2, |x, y| f64::from(x != 0.0 || y != 0.0)),
    ("&&", 2, 3, |x, y| f64::from(x != 0.0 && y != 0.0)),
    ("==", 3, 4, |x, y| f64::from(x == y)),
    ("!=", 3, 4, |x, y| f64::from(x != y)),
    ("<=", 4, 5, |x, y| f64::from(x <= y)),
    (">=", 4, 5, |x, y| f64::from(x >= y)),
    ("<", 4, 5, |x, y| f64::from(x < y)),
    (">", 4, 5, |x, y| f64::from(x > y)),
    ("+", 5, 6, |x, y| x + y),
    ("-", 5, 6, |x, y| x - y),
    ("**", 8, 8, f64::powf),
    ("^", 8, 8, f64::powf),
    ("*", 6, 7, |x, y| x * y),
    ("/", 6, 7, |x, y| x / y),
    ("%", 6, 7, f64::rem_euclid),
];
const PREFIX_PRECEDENCE: u8 = 7;

fn unit(x: f64) -> f64 {
    x.clamp(0.0, 1.0)
}

fn mix(a: f64, b: f64, k: f64) -> f64 {
    a + (b - a) * k
}

fn smooth(x: f64) -> f64 {
    x * x * (3.0 - 2.0 * x)
}

fn ease_out(ease_in: Call1, x: f64) -> f64 {
    1.0 - ease_in(1.0 - unit(x))
}

fn ease_in_out(ease_in: Call1, x: f64) -> f64 {
    let x = unit(x);
    if x < 0.5 { ease_in(2.0 * x) / 2.0 } else { 1.0 - ease_in(2.0 - 2.0 * x) / 2.0 }
}

fn quad(x: f64) -> f64 {
    x.powi(2)
}

fn cubic(x: f64) -> f64 {
    x.powi(3)
}

fn quart(x: f64) -> f64 {
    x.powi(4)
}

fn expo(x: f64) -> f64 {
    if x <= 0.0 { 0.0 } else { 2f64.powf(10.0 * x - 10.0) }
}

fn back(overshoot: f64, x: f64) -> f64 {
    (overshoot + 1.0) * x.powi(3) - overshoot * x * x
}

fn elastic(x: f64) -> f64 {
    if x <= 0.0 || x >= 1.0 {
        return x;
    }
    2f64.powf(-10.0 * x) * ((x * 10.0 - 0.75) * (2.0 * PI / 3.0)).sin() + 1.0
}

fn bounce(x: f64) -> f64 {
    let (center, floor) = match x * 2.75 {
        ..1.0 => (0.0, 0.0),
        ..2.0 => (1.5, 0.75),
        ..2.5 => (2.25, 0.9375),
        _ => (2.625, 0.984_375),
    };
    let x = x - center / 2.75;
    7.5625 * x * x + floor
}

fn hash(x: f64) -> f64 {
    let mut h = (x * 1000.0).round() as i64 as u64 ^ 0x9E37_79B9_7F4A_7C15;
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 33;
    (h >> 11) as f64 / (1u64 << 53) as f64
}

fn ihash(a: i64, b: i64) -> f64 {
    hash(a as f64 * 7919.0 + b as f64 * 104_729.0)
}

fn noise1(x: f64) -> f64 {
    let cell = x.floor() as i64;
    mix(ihash(cell, 0), ihash(cell + 1, 0), smooth(x - x.floor())) * 2.0 - 1.0
}

fn noise2(x: f64, y: f64) -> f64 {
    let (column, row) = (x.floor() as i64, y.floor() as i64);
    let along = |row| mix(ihash(column, row), ihash(column + 1, row), smooth(x - x.floor()));
    mix(along(row), along(row + 1), smooth(y - y.floor())) * 2.0 - 1.0
}

/// Look a name up in a table.
pub fn named<T: Copy>(table: &[(&str, T)], name: &str) -> Option<T> {
    table.iter().find(|(known, _)| *known == name).map(|(_, value)| *value)
}

fn call(name: &str, func: Func, args: Vec<Expr>) -> Result<Expr> {
    let given = args.len();
    let constant = args.iter().all(|a| matches!(a, Expr::Num(_)));
    let (arity, call) = match func {
        Func::One(f) => (1, args.try_into().map(|a| Expr::Call1(f, Box::new(a)))),
        Func::Two(f) => (2, args.try_into().map(|a| Expr::Call2(f, Box::new(a)))),
        Func::Three(f) => (3, args.try_into().map(|a| Expr::Call3(f, Box::new(a)))),
        Func::Five(f) => (5, args.try_into().map(|a| Expr::Call5(f, Box::new(a)))),
    };
    let call = call.ok().with_context(|| format!("`{name}` takes {arity} argument(s), got {given}"))?;
    Ok(if constant { Expr::Num(call.eval(&Vars::default())) } else { call })
}

impl Expr {
    pub fn parse(src: &str, scope: Scope) -> Result<Expr> {
        let mut parser = Parser { rest: src.trim_start(), scope };
        let expr = parser.expression()?;
        if !parser.rest.is_empty() {
            bail!("unexpected {} in expression `{src}`", parser.found());
        }
        Ok(expr)
    }

    pub fn eval(&self, v: &Vars) -> f64 {
        match self {
            Expr::Num(x) => *x,
            Expr::Var(read) => read(v),
            Expr::Call1(f, args) => f(args[0].eval(v)),
            Expr::Call2(f, args) => f(args[0].eval(v), args[1].eval(v)),
            Expr::Call3(f, args) => f(args[0].eval(v), args[1].eval(v), args[2].eval(v)),
            Expr::Call5(f, args) => {
                f(args[0].eval(v), args[1].eval(v), args[2].eval(v), args[3].eval(v), args[4].eval(v))
            }
        }
    }
}

struct Parser<'a> {
    rest: &'a str,
    scope: Scope,
}

impl<'a> Parser<'a> {
    fn eat(&mut self, symbol: &str) -> bool {
        let after = self.rest.strip_prefix(symbol);
        self.rest = after.map_or(self.rest, str::trim_start);
        after.is_some()
    }

    fn expect(&mut self, symbol: &str) -> Result<()> {
        if !self.eat(symbol) {
            bail!("expected `{symbol}`, found {}", self.found());
        }
        Ok(())
    }

    fn take(&mut self, len: usize) -> &'a str {
        let (taken, rest) = self.rest.split_at(len);
        self.rest = rest.trim_start();
        taken
    }

    fn word_len(&self) -> usize {
        self.rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(self.rest.len())
    }

    fn found(&self) -> String {
        match self.rest.chars().next() {
            None => "the end".into(),
            Some(c) => format!("`{}`", self.rest.split_at(self.word_len().max(c.len_utf8())).0),
        }
    }

    fn expression(&mut self) -> Result<Expr> {
        let condition = self.binary(0)?;
        if !self.eat("?") {
            return Ok(condition);
        }
        let then = self.expression()?;
        self.expect(":")?;
        let otherwise = self.expression()?;
        call("?", Func::Three(|c, a, b| if c == 0.0 { b } else { a }), vec![condition, then, otherwise])
    }

    fn binary(&mut self, lowest: u8) -> Result<Expr> {
        let mut left = self.prefix()?;
        while let Some(&(symbol, precedence, right_lowest, f)) =
            OPERATORS.iter().find(|(symbol, ..)| self.rest.starts_with(symbol))
            && precedence >= lowest
        {
            self.eat(symbol);
            left = call(symbol, Func::Two(f), vec![left, self.binary(right_lowest)?])?;
        }
        Ok(left)
    }

    fn prefix(&mut self) -> Result<Expr> {
        let prefixes: [(&str, Call1); 3] = [("-", |x| -x), ("+", |x| x), ("!", |x| f64::from(x == 0.0))];
        for (symbol, f) in prefixes {
            if self.eat(symbol) {
                return call(symbol, Func::One(f), vec![self.binary(PREFIX_PRECEDENCE)?]);
            }
        }
        self.atom()
    }

    fn atom(&mut self) -> Result<Expr> {
        if self.eat("(") {
            let inner = self.expression()?;
            self.expect(")")?;
            return Ok(inner);
        }
        if self.rest.trim_start_matches('.').starts_with(|c: char| c.is_ascii_digit()) {
            return self.number();
        }
        if !self.rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            bail!("expected a value, found {}", self.found());
        }
        let name = self.take(self.word_len());
        if self.eat("(") { self.call(name) } else { self.variable(name) }
    }

    fn number(&mut self) -> Result<Expr> {
        let digits = |s: &'a str| s.trim_start_matches(|c: char| c.is_ascii_digit());
        let after = self.rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
        let exponent = after.strip_prefix(['e', 'E']).map(|x| x.strip_prefix(['+', '-']).unwrap_or(x));
        let after = exponent.filter(|x| digits(x).len() < x.len()).map_or(after, digits);
        let text = self.take(self.rest.len() - after.len());
        text.parse().map(Expr::Num).with_context(|| format!("bad number `{text}`"))
    }

    fn call(&mut self, name: &str) -> Result<Expr> {
        let func = named(FUNCTIONS, name).or_else(|| named(EASINGS, name).map(Func::One)).ok_or_else(|| {
            let names: Vec<&str> = FUNCTIONS.iter().map(|f| f.0).chain(EASINGS.iter().map(|e| e.0)).collect();
            anyhow!("unknown function `{name}`; available: {}", names.join(", "))
        })?;
        let mut args = Vec::new();
        while !self.eat(")") {
            if !args.is_empty() {
                self.expect(",")?;
            }
            args.push(self.expression()?);
        }
        call(name, func, args)
    }

    fn variable(&self, name: &str) -> Result<Expr> {
        let find = |vars: &[(&str, Expr)]| vars.iter().find(|(known, _)| *known == name).map(|(_, var)| var.clone());
        match (find(LAYER_VARS), find(GLYPH_VARS), self.scope) {
            (Some(var), ..) | (_, Some(var), Scope::Glyph) => Ok(var),
            (_, Some(_), Scope::Layer) => bail!("`{name}` exists only in a text layer's `glyphs`"),
            _ => bail!("unknown variable `{name}`; available: t, time, frame, dur, pi, e, and in `glyphs` i, n"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Expr> {
        Expr::parse(s, Scope::Layer)
    }

    fn ev(s: &str, t: f64) -> f64 {
        parse(s).unwrap().eval(&Vars { t, ..Default::default() })
    }

    #[test]
    fn arithmetic_and_precedence() {
        assert_eq!(ev("1 + 2 * 3", 0.0), 7.0);
        assert_eq!(ev("-2^2", 0.0), -4.0);
        assert_eq!(ev("2^3^2", 0.0), 512.0);
        assert_eq!(ev("(1 + 2) * 3", 0.0), 9.0);
        assert_eq!(ev("t > 1 ? 10 : 20", 2.0), 10.0);
        assert_eq!(ev("7 % 3", 0.0), 1.0);
        assert_eq!(ev("1.5e2", 0.0), 150.0);
    }

    #[test]
    fn functions() {
        assert!((ev("13 * exp(-t * 9) * sin(t * 38 + 1.7)", 0.0) - 13.0 * 1.7f64.sin()).abs() < 1e-9);
        assert_eq!(ev("clamp(t, 0, 1)", 3.0), 1.0);
        assert_eq!(ev("outExpo(t)", 1.0), 1.0);
        assert_eq!(ev("remap(t, 0, 2, 10, 20)", 1.0), 15.0);
        assert!(ev("noise(t)", 0.3).abs() <= 1.0);
    }

    #[test]
    fn errors_name_the_problem() {
        assert!(parse("foo(t)").unwrap_err().to_string().contains("unknown function"));
        assert!(parse("x + 1").unwrap_err().to_string().contains("unknown variable"));
        assert!(parse("sin(1, 2)").unwrap_err().to_string().contains("takes 1"));
        assert!(parse("(1 + 2").is_err());
    }

    #[test]
    fn constants_fold() {
        assert!(matches!(parse("2 * pi").unwrap(), Expr::Num(x) if (x - 2.0 * PI).abs() < 1e-12));
        assert!(!matches!(parse("2 * t").unwrap(), Expr::Num(_)));
    }
}
