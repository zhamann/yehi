use anyhow::{Result, anyhow, bail};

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

#[derive(Clone, Copy, Debug)]
enum Var {
    T,
    Time,
    Frame,
    Dur,
    I,
    N,
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

#[derive(Clone, Debug)]
enum Node {
    Num(f64),
    Var(Var),
    Neg(Box<Node>),
    Not(Box<Node>),
    Bin(Op, Box<Node>, Box<Node>),
    Cond(Box<Node>, Box<Node>, Box<Node>),
    Call(Func, Vec<Node>),
}

#[derive(Clone, Debug)]
pub struct Expr {
    root: Node,
}

macro_rules! funcs {
    ($( $name:literal => $variant:ident / $arity:expr ),* $(,)?) => {
        #[derive(Clone, Copy, Debug)]
        enum Func { $($variant),* }
        fn lookup(name: &str) -> Option<(Func, usize)> {
            match name { $($name => Some((Func::$variant, $arity)),)* _ => None }
        }
        pub const FUNCTION_NAMES: &[&str] = &[$($name),*];
    };
}

funcs! {
    "sin" => Sin/1, "cos" => Cos/1, "tan" => Tan/1, "asin" => Asin/1, "acos" => Acos/1, "atan" => Atan/1,
    "atan2" => Atan2/2, "sqrt" => Sqrt/1, "exp" => Exp/1, "log" => Log/1, "pow" => Pow/2, "abs" => Abs/1,
    "min" => Min/2, "max" => Max/2, "clamp" => Clamp/3, "floor" => Floor/1, "ceil" => Ceil/1,
    "round" => Round/1, "fract" => Fract/1, "sign" => Sign/1, "mix" => Mix/3, "lerp" => Lerp/3,
    "step" => Step/2, "smoothstep" => Smoothstep/3, "remap" => Remap/5,
    "rand" => Rand/1, "noise" => Noise/1, "noise2" => Noise2/2,
    "linear" => Linear/1,
    "inSine" => InSine/1, "outSine" => OutSine/1, "inOutSine" => InOutSine/1,
    "inQuad" => InQuad/1, "outQuad" => OutQuad/1, "inOutQuad" => InOutQuad/1,
    "inCubic" => InCubic/1, "outCubic" => OutCubic/1, "inOutCubic" => InOutCubic/1,
    "inQuart" => InQuart/1, "outQuart" => OutQuart/1, "inOutQuart" => InOutQuart/1,
    "inExpo" => InExpo/1, "outExpo" => OutExpo/1, "inOutExpo" => InOutExpo/1,
    "inBack" => InBack/1, "outBack" => OutBack/1, "inOutBack" => InOutBack/1,
    "outElastic" => OutElastic/1, "outBounce" => OutBounce/1,
}

/// Easing by name, for keyframes. Input is clamped to 0..1.
pub fn ease(name: &str, x: f64) -> Option<f64> {
    let (f, arity) = lookup(name)?;
    if arity != 1 || !is_ease(f) {
        return None;
    }
    Some(call(f, &[x]))
}

pub fn is_ease_name(name: &str) -> bool {
    matches!(lookup(name), Some((f, 1)) if is_ease(f))
}

fn is_ease(f: Func) -> bool {
    use Func::{
        InBack, InCubic, InExpo, InOutBack, InOutCubic, InOutExpo, InOutQuad, InOutQuart, InOutSine, InQuad, InQuart,
        InSine, Linear, OutBack, OutBounce, OutCubic, OutElastic, OutExpo, OutQuad, OutQuart, OutSine,
    };
    matches!(
        f,
        Linear
            | InSine
            | OutSine
            | InOutSine
            | InQuad
            | OutQuad
            | InOutQuad
            | InCubic
            | OutCubic
            | InOutCubic
            | InQuart
            | OutQuart
            | InOutQuart
            | InExpo
            | OutExpo
            | InOutExpo
            | InBack
            | OutBack
            | InOutBack
            | OutElastic
            | OutBounce
    )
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
    let cell = x.floor();
    let offset = x - cell;
    let blend = offset * offset * (3.0 - 2.0 * offset);
    let left = ihash(cell as i64, 0);
    let right = ihash(cell as i64 + 1, 0);
    (left + (right - left) * blend) * 2.0 - 1.0
}

fn noise2(x: f64, y: f64) -> f64 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let (ux, uy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (ix, iy) = (ix as i64, iy as i64);
    let top_left = ihash(ix, iy);
    let top_right = ihash(ix + 1, iy);
    let bottom_left = ihash(ix, iy + 1);
    let bottom_right = ihash(ix + 1, iy + 1);
    let top = top_left + (top_right - top_left) * ux;
    let bot = bottom_left + (bottom_right - bottom_left) * ux;
    (top + (bot - top) * uy) * 2.0 - 1.0
}

fn call(func: Func, args: &[f64]) -> f64 {
    use Func::{
        Abs, Acos, Asin, Atan, Atan2, Ceil, Clamp, Cos, Exp, Floor, Fract, InBack, InCubic, InExpo, InOutBack,
        InOutCubic, InOutExpo, InOutQuad, InOutQuart, InOutSine, InQuad, InQuart, InSine, Lerp, Linear, Log, Max, Min,
        Mix, Noise, Noise2, OutBack, OutBounce, OutCubic, OutElastic, OutExpo, OutQuad, OutQuart, OutSine, Pow, Rand,
        Remap, Round, Sign, Sin, Smoothstep, Sqrt, Step, Tan,
    };
    let clamp01 = |x: f64| x.clamp(0.0, 1.0);
    match func {
        Sin => args[0].sin(),
        Cos => args[0].cos(),
        Tan => args[0].tan(),
        Asin => args[0].asin(),
        Acos => args[0].acos(),
        Atan => args[0].atan(),
        Atan2 => args[0].atan2(args[1]),
        Sqrt => args[0].sqrt(),
        Exp => args[0].exp(),
        Log => args[0].ln(),
        Pow => args[0].powf(args[1]),
        Abs => args[0].abs(),
        Min => args[0].min(args[1]),
        Max => args[0].max(args[1]),
        Clamp => args[0].clamp(args[1].min(args[2]), args[2].max(args[1])),
        Floor => args[0].floor(),
        Ceil => args[0].ceil(),
        Round => args[0].round(),
        Fract => args[0] - args[0].floor(),
        Sign => {
            if args[0] > 0.0 {
                1.0
            } else if args[0] < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        Mix | Lerp => args[0] + (args[1] - args[0]) * args[2],
        Step => {
            if args[1] >= args[0] {
                1.0
            } else {
                0.0
            }
        }
        Smoothstep => {
            let x = clamp01((args[2] - args[0]) / (args[1] - args[0]));
            x * x * (3.0 - 2.0 * x)
        }
        Remap => args[3] + (args[4] - args[3]) * clamp01((args[0] - args[1]) / (args[2] - args[1])),
        Rand => hash(args[0]),
        Noise => noise1(args[0]),
        Noise2 => noise2(args[0], args[1]),
        Linear | InSine | OutSine | InOutSine | InQuad | OutQuad | InOutQuad | InCubic | OutCubic | InOutCubic
        | InQuart | OutQuart | InOutQuart | InExpo | OutExpo | InOutExpo | InBack | OutBack | InOutBack
        | OutElastic | OutBounce => apply_easing(func, clamp01(args[0])),
    }
}

fn apply_easing(func: Func, x: f64) -> f64 {
    use Func::{
        InBack, InCubic, InExpo, InOutBack, InOutCubic, InOutExpo, InOutQuad, InOutQuart, InOutSine, InQuad, InQuart,
        InSine, OutBack, OutBounce, OutCubic, OutElastic, OutExpo, OutQuad, OutQuart, OutSine,
    };
    use std::f64::consts::PI;
    match func {
        InSine => 1.0 - (x * PI / 2.0).cos(),
        OutSine => (x * PI / 2.0).sin(),
        InOutSine => -((PI * x).cos() - 1.0) / 2.0,
        InQuad => x.powi(2),
        OutQuad => 1.0 - (1.0 - x).powi(2),
        InOutQuad => {
            if x < 0.5 {
                2.0 * x * x
            } else {
                1.0 - (-2.0 * x + 2.0).powi(2) / 2.0
            }
        }
        InCubic => x.powi(3),
        OutCubic => 1.0 - (1.0 - x).powi(3),
        InOutCubic => {
            if x < 0.5 {
                4.0 * x * x * x
            } else {
                1.0 - (-2.0 * x + 2.0).powi(3) / 2.0
            }
        }
        InQuart => x.powi(4),
        OutQuart => 1.0 - (1.0 - x).powi(4),
        InOutQuart => {
            if x < 0.5 {
                8.0 * x.powi(4)
            } else {
                1.0 - (-2.0 * x + 2.0).powi(4) / 2.0
            }
        }
        InExpo => {
            if x <= 0.0 {
                0.0
            } else {
                2f64.powf(10.0 * x - 10.0)
            }
        }
        OutExpo => {
            if x >= 1.0 {
                1.0
            } else {
                1.0 - 2f64.powf(-10.0 * x)
            }
        }
        InOutExpo => {
            if x <= 0.0 {
                0.0
            } else if x >= 1.0 {
                1.0
            } else if x < 0.5 {
                2f64.powf(20.0 * x - 10.0) / 2.0
            } else {
                (2.0 - 2f64.powf(-20.0 * x + 10.0)) / 2.0
            }
        }
        InBack => 2.70158 * x.powi(3) - 1.70158 * x * x,
        OutBack => {
            let x = x - 1.0;
            1.0 + 2.70158 * x.powi(3) + 1.70158 * x * x
        }
        InOutBack => {
            let overshoot = 1.70158 * 1.525;
            if x < 0.5 {
                (2.0 * x).powi(2) * ((overshoot + 1.0) * 2.0 * x - overshoot) / 2.0
            } else {
                f64::midpoint((2.0 * x - 2.0).powi(2) * ((overshoot + 1.0) * (x * 2.0 - 2.0) + overshoot), 2.0)
            }
        }
        OutElastic => {
            if x <= 0.0 || x >= 1.0 {
                x
            } else {
                2f64.powf(-10.0 * x) * ((x * 10.0 - 0.75) * (2.0 * PI / 3.0)).sin() + 1.0
            }
        }
        OutBounce => {
            let mut x = x;
            let (scale, width) = (7.5625, 2.75);
            if x < 1.0 / width {
                scale * x * x
            } else if x < 2.0 / width {
                x -= 1.5 / width;
                scale * x * x + 0.75
            } else if x < 2.5 / width {
                x -= 2.25 / width;
                scale * x * x + 0.9375
            } else {
                x -= 2.625 / width;
                scale * x * x + 0.984_375
            }
        }
        _ => x,
    }
}

impl Expr {
    pub fn parse(src: &str) -> Result<Expr> {
        let toks = lex(src)?;
        let mut p = Parser { toks, pos: 0 };
        let root = p.ternary()?;
        if p.pos != p.toks.len() {
            bail!("unexpected `{}` in expression `{src}`", p.toks[p.pos].text());
        }
        Ok(Expr { root })
    }

    pub fn eval(&self, v: &Vars) -> f64 {
        eval(&self.root, v)
    }

    /// The constant value, if the expression reads no variables.
    pub fn constant(&self) -> Option<f64> {
        (!reads(&self.root, &|_| true)).then(|| eval(&self.root, &Vars::default()))
    }

    /// Whether the expression reads `i` or `n`, which only text `glyphs` properties define.
    pub fn reads_glyph_vars(&self) -> bool {
        reads(&self.root, &|v| matches!(v, Var::I | Var::N))
    }
}

fn reads(n: &Node, which: &dyn Fn(Var) -> bool) -> bool {
    match n {
        Node::Num(_) => false,
        Node::Var(v) => which(*v),
        Node::Neg(a) | Node::Not(a) => reads(a, which),
        Node::Bin(_, a, b) => reads(a, which) || reads(b, which),
        Node::Cond(a, b, c) => reads(a, which) || reads(b, which) || reads(c, which),
        Node::Call(_, args) => args.iter().any(|a| reads(a, which)),
    }
}

fn truth(value: bool) -> f64 {
    if value { 1.0 } else { 0.0 }
}

#[expect(clippy::float_cmp, reason = "the expression language's == and != compare exactly, like WGSL's")]
fn binary(op: Op, x: f64, y: f64) -> f64 {
    match op {
        Op::Add => x + y,
        Op::Sub => x - y,
        Op::Mul => x * y,
        Op::Div => x / y,
        Op::Mod => x.rem_euclid(y),
        Op::Pow => x.powf(y),
        Op::Lt => truth(x < y),
        Op::Le => truth(x <= y),
        Op::Gt => truth(x > y),
        Op::Ge => truth(x >= y),
        Op::Eq => truth(x == y),
        Op::Ne => truth(x != y),
        Op::And | Op::Or => unreachable!(),
    }
}

fn eval(node: &Node, vars: &Vars) -> f64 {
    match node {
        Node::Num(x) => *x,
        Node::Var(var) => match var {
            Var::T => vars.t,
            Var::Time => vars.time,
            Var::Frame => vars.frame,
            Var::Dur => vars.dur,
            Var::I => vars.i,
            Var::N => vars.n,
        },
        Node::Neg(operand) => -eval(operand, vars),
        Node::Not(operand) => truth(eval(operand, vars) == 0.0),
        Node::Bin(op, left, right) => {
            let x = eval(left, vars);
            match op {
                Op::And => return truth(x != 0.0 && eval(right, vars) != 0.0),
                Op::Or => return truth(x != 0.0 || eval(right, vars) != 0.0),
                _ => {}
            }
            binary(*op, x, eval(right, vars))
        }
        Node::Cond(condition, then, otherwise) => {
            if eval(condition, vars) == 0.0 {
                eval(otherwise, vars)
            } else {
                eval(then, vars)
            }
        }
        Node::Call(f, args) => {
            let mut a = [0.0; 5];
            for (k, arg) in args.iter().enumerate() {
                a[k] = eval(arg, vars);
            }
            call(*f, &a[..args.len()])
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Sym(&'static str),
}

impl Tok {
    fn text(&self) -> String {
        match self {
            Tok::Num(x) => x.to_string(),
            Tok::Ident(s) => s.clone(),
            Tok::Sym(s) => s.to_string(),
        }
    }
}

fn lex(src: &str) -> Result<Vec<Tok>> {
    const SYMS: &[&str] = &[
        "<=", ">=", "==", "!=", "&&", "||", "**", "+", "-", "*", "/", "%", "^", "(", ")", ",", "<", ">", "?", ":", "!",
    ];
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    'outer: while i < b.len() {
        let c = b[i] as char;
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < b.len() && (b[i + 1] as char).is_ascii_digit()) {
            let s = i;
            while i < b.len() && ((b[i] as char).is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                let save = i;
                i += 1;
                if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                    i += 1;
                }
                if i < b.len() && (b[i] as char).is_ascii_digit() {
                    while i < b.len() && (b[i] as char).is_ascii_digit() {
                        i += 1;
                    }
                } else {
                    i = save;
                }
            }
            out.push(Tok::Num(src[s..i].parse().map_err(|_| anyhow!("bad number `{}` in `{src}`", &src[s..i]))?));
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let s = i;
            while i < b.len() && ((b[i] as char).is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Ident(src[s..i].to_string()));
            continue;
        }
        for s in SYMS {
            if src[i..].starts_with(s) {
                out.push(Tok::Sym(if *s == "**" { "^" } else { s }));
                i += s.len();
                continue 'outer;
            }
        }
        bail!("unexpected character `{c}` in expression `{src}`");
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn eat(&mut self, s: &str) -> bool {
        if matches!(self.peek(), Some(Tok::Sym(x)) if *x == s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, s: &str) -> Result<()> {
        if self.eat(s) {
            Ok(())
        } else {
            bail!("expected `{s}`, found {}", self.peek().map_or("the end".into(), |t| format!("`{}`", t.text())))
        }
    }
    fn ternary(&mut self) -> Result<Node> {
        let c = self.binary(0)?;
        if self.eat("?") {
            let a = self.ternary()?;
            self.expect(":")?;
            let e = self.ternary()?;
            return Ok(Node::Cond(Box::new(c), Box::new(a), Box::new(e)));
        }
        Ok(c)
    }
    fn binary(&mut self, min: u8) -> Result<Node> {
        let mut l = self.unary()?;
        while let Some(Tok::Sym(s)) = self.peek() {
            let (op, prec, right) = match *s {
                "||" => (Op::Or, 1, false),
                "&&" => (Op::And, 2, false),
                "==" => (Op::Eq, 3, false),
                "!=" => (Op::Ne, 3, false),
                "<" => (Op::Lt, 4, false),
                "<=" => (Op::Le, 4, false),
                ">" => (Op::Gt, 4, false),
                ">=" => (Op::Ge, 4, false),
                "+" => (Op::Add, 5, false),
                "-" => (Op::Sub, 5, false),
                "*" => (Op::Mul, 6, false),
                "/" => (Op::Div, 6, false),
                "%" => (Op::Mod, 6, false),
                "^" => (Op::Pow, 8, true),
                _ => break,
            };
            if prec < min {
                break;
            }
            self.pos += 1;
            let r = self.binary(if right { prec } else { prec + 1 })?;
            l = Node::Bin(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn unary(&mut self) -> Result<Node> {
        if self.eat("-") {
            return Ok(Node::Neg(Box::new(self.binary(7)?)));
        }
        if self.eat("+") {
            return self.binary(7);
        }
        if self.eat("!") {
            return Ok(Node::Not(Box::new(self.binary(7)?)));
        }
        self.atom()
    }
    fn atom(&mut self) -> Result<Node> {
        let tok = self.toks.get(self.pos).cloned().ok_or_else(|| anyhow!("expression ends too early"))?;
        self.pos += 1;
        match tok {
            Tok::Num(x) => Ok(Node::Num(x)),
            Tok::Sym("(") => {
                let e = self.ternary()?;
                self.expect(")")?;
                Ok(e)
            }
            Tok::Ident(name) => {
                if self.eat("(") {
                    let (f, arity) = lookup(&name).ok_or_else(|| {
                        anyhow!("unknown function `{name}`; available: {}", FUNCTION_NAMES.join(", "))
                    })?;
                    let mut args = Vec::new();
                    if !self.eat(")") {
                        loop {
                            args.push(self.ternary()?);
                            if self.eat(")") {
                                break;
                            }
                            self.expect(",")?;
                        }
                    }
                    if args.len() != arity {
                        bail!("`{name}` takes {arity} argument(s), got {}", args.len());
                    }
                    return Ok(Node::Call(f, args));
                }
                let var = match name.as_str() {
                    "t" => Var::T,
                    "time" => Var::Time,
                    "frame" => Var::Frame,
                    "dur" => Var::Dur,
                    "i" => Var::I,
                    "n" => Var::N,
                    "pi" | "PI" => return Ok(Node::Num(std::f64::consts::PI)),
                    "e" | "E" => return Ok(Node::Num(std::f64::consts::E)),
                    _ => bail!("unknown variable `{name}`; available: t, time, frame, dur, i, n, pi, e"),
                };
                Ok(Node::Var(var))
            }
            Tok::Sym(s) => bail!("unexpected `{s}`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(s: &str, t: f64) -> f64 {
        Expr::parse(s).unwrap().eval(&Vars { t, ..Default::default() })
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
        assert!(Expr::parse("foo(t)").unwrap_err().to_string().contains("unknown function"));
        assert!(Expr::parse("x + 1").unwrap_err().to_string().contains("unknown variable"));
        assert!(Expr::parse("sin(1, 2)").unwrap_err().to_string().contains("takes 1"));
        assert!(Expr::parse("(1 + 2").is_err());
    }

    #[test]
    fn constants_fold() {
        assert_eq!(Expr::parse("2 * pi").unwrap().constant(), Some(2.0 * std::f64::consts::PI));
        assert_eq!(Expr::parse("2 * t").unwrap().constant(), None);
    }
}
