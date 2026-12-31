use crate::expr::{EASINGS, Expr, Scope, Vars, named};
use anyhow::{Context, Result, anyhow, bail};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

#[derive(Clone, Copy, Debug)]
enum Ease {
    Curve(fn(f64) -> f64),
    Bezier([f64; 4]),
}

impl Ease {
    fn apply(self, x: f64) -> f64 {
        match self {
            Ease::Curve(f) => f(x),
            Ease::Bezier(points) => cubic_bezier(points, x),
        }
    }
}

impl<'de> Deserialize<'de> for Ease {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        let curve = value.as_str().and_then(|name| if name == "hold" { Some(HOLD) } else { named(EASINGS, name) });
        curve.map(Ease::Curve).or_else(|| <[f64; 4]>::deserialize(&value).ok().map(Ease::Bezier)).ok_or_else(|| {
            let names: Vec<&str> = EASINGS.iter().map(|(name, _)| *name).collect();
            D::Error::custom(format!("unknown ease {value}; use hold, {}, or [x1, y1, x2, y2]", names.join(", ")))
        })
    }
}

const HOLD: fn(f64) -> f64 = |_| 0.0;

fn cubic_bezier([x1, y1, x2, y2]: [f64; 4], x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    let bez = |a: f64, b: f64, s: f64| {
        let i = 1.0 - s;
        3.0 * i * i * s * a + 3.0 * i * s * s * b + s * s * s
    };
    let (mut lo, mut hi) = (0.0, 1.0);
    let mut s = x;
    for _ in 0..40 {
        let v = bez(x1, x2, s);
        if (v - x).abs() < 1e-7 {
            break;
        }
        if v < x {
            lo = s;
        } else {
            hi = s;
        }
        s = f64::midpoint(lo, hi);
    }
    bez(y1, y2, s)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyJson {
    t: f64,
    v: Value,
    ease: Option<Ease>,
}

#[derive(Clone, Debug)]
struct Key {
    t: f64,
    v: f64,
    ease: Ease,
}

#[derive(Clone, Debug)]
enum Track {
    Expr(Expr),
    Keys(Vec<Key>),
}

impl Track {
    fn eval(&self, v: &Vars) -> f64 {
        match self {
            Track::Expr(e) => e.eval(v),
            Track::Keys(keys) => eval_keys(keys, v.t),
        }
    }
}

fn eval_keys(keys: &[Key], t: f64) -> f64 {
    let mut from = &keys[0];
    if t <= from.t {
        return from.v;
    }
    for to in &keys[1..] {
        if t < to.t {
            return from.v + (to.v - from.v) * to.ease.apply((t - from.t) / (to.t - from.t));
        }
        from = to;
    }
    from.v
}

/// A value of `N` numbers that can animate, each part on its own or all together in keyframes.
#[derive(Clone, Debug)]
pub struct Anim<const N: usize>([Track; N]);

pub type Scalar = Anim<1>;
/// `[x, y]`. A single number or expression sets both.
pub type Pair = Anim<2>;
/// "#rgb", "#rgba", "#rrggbb", "#rrggbbaa", or `[r, g, b, a?]` with parts from 0 to 1.
pub type Color = Anim<4>;

impl Scalar {
    pub fn value(&self, v: &Vars) -> f64 {
        self.0[0].eval(v)
    }
}

impl<const N: usize> Anim<N> {
    const EXPECTED: &str = match N {
        1 => "a number, an expression string, or keyframes [{\"t\":..,\"v\":..}]",
        2 => "[x, y], one number or expression for both, or keyframes [{\"t\":..,\"v\":[x, y]}]",
        _ => "a color like \"#ff8800\", [r, g, b, a] in 0..1, or keyframes [{\"t\":..,\"v\":\"#ff8800\"}]",
    };

    pub fn constant(parts: [f64; N]) -> Self {
        Anim(parts.map(|x| Track::Expr(Expr::Num(x))))
    }

    pub fn eval(&self, v: &Vars) -> [f64; N] {
        self.0.each_ref().map(|track| track.eval(v))
    }

    /// The value, if it never changes.
    pub fn as_constant(&self) -> Option<[f64; N]> {
        self.0.iter().all(|track| matches!(track, Track::Expr(Expr::Num(_)))).then(|| self.eval(&Vars::default()))
    }

    pub fn parse(value: &Value, scope: Scope) -> Result<Self> {
        if let Some(keys) = keyframes(value) {
            return Self::from_keyframes(keys);
        }
        let part = |v: &Value| Scalar::parse(v, scope).map(|Anim([track])| track);
        let tracks = match (N, value) {
            (4, Value::String(hex)) => return Ok(Self::constant(sized(&parse_hex(hex)?)?)),
            (1, Value::Number(_)) => vec![Track::Expr(Expr::Num(f64::deserialize(value)?))],
            (1, Value::String(src)) => vec![Track::Expr(Expr::parse(src, scope)?)],
            (2, Value::Number(_) | Value::String(_)) => vec![part(value)?; 2],
            (2 | 4, Value::Array(parts)) => {
                let opaque = Value::from(1);
                let alpha = (N == 4 && parts.len() == 3).then_some(&opaque);
                parts.iter().chain(alpha).map(part).collect::<Result<_>>()?
            }
            _ => vec![],
        };
        tracks.try_into().map(Anim).or_else(|_| bail!("expected {}, got {value}", Self::EXPECTED))
    }

    fn from_keyframes(items: &[Value]) -> Result<Self> {
        let mut tracks = [const { Vec::new() }; N];
        let mut last = f64::NEG_INFINITY;
        for (i, item) in items.iter().enumerate() {
            let KeyJson { t, v, ease } =
                serde_path_to_error::deserialize(item).map_err(|e| anyhow!("keyframe {i}: {e}"))?;
            if t < last {
                bail!("keyframe {i}: times must be in order ({t} comes after {last})");
            }
            last = t;
            let ease = ease.unwrap_or(Ease::Curve(|x| x));
            let parts = Self::keyframe_value(&v).map_err(|e| anyhow!("keyframe {i}: {e}"))?;
            for (track, v) in tracks.iter_mut().zip(parts) {
                track.push(Key { t, v, ease });
            }
        }
        Ok(Anim(tracks.map(Track::Keys)))
    }

    fn keyframe_value(value: &Value) -> Result<[f64; N]> {
        match (N, value) {
            (4, Value::String(hex)) => sized(&parse_hex(hex)?),
            (1 | 2, Value::Number(_)) => Ok([f64::deserialize(value)?; N]),
            (2, Value::Array(_)) => sized(&Vec::<f64>::deserialize(value)?),
            (1, _) => bail!("`v` must be a number, got {value}"),
            (2, _) => bail!("`v` must be a number or [x, y], got {value}"),
            _ => bail!("`v` must be a color like \"#ff8800\", got {value}"),
        }
    }
}

/// The keyframes, if that's what a value holds.
pub fn keyframes(value: &Value) -> Option<&Vec<Value>> {
    value.as_array().filter(|items| !items.is_empty() && items.iter().all(|item| item.get("t").is_some()))
}

fn sized<const N: usize>(parts: &[f64]) -> Result<[f64; N]> {
    parts.try_into().ok().with_context(|| format!("expected {N} numbers, got {}", parts.len()))
}

impl<'de, const N: usize> Deserialize<'de> for Anim<N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&Value::deserialize(d)?, Scope::Layer).map_err(D::Error::custom)
    }
}

/// For a field of a text layer's `glyphs`, where expressions can also read `i` and `n`.
pub fn in_glyphs<'de, D: Deserializer<'de>, const N: usize>(d: D) -> Result<Option<Anim<N>>, D::Error> {
    let value = Option::<Value>::deserialize(d)?;
    value.map(|v| Anim::parse(&v, Scope::Glyph)).transpose().map_err(D::Error::custom)
}

pub fn parse_hex(color: &str) -> Result<[f64; 4]> {
    let hex = color.strip_prefix('#').ok_or_else(|| anyhow!("color `{color}` must start with #"))?;
    let digits: Option<Vec<u32>> = hex.chars().map(|c| c.to_digit(16)).collect();
    let digits = digits.ok_or_else(|| anyhow!("color `{color}` has a non-hex digit"))?;
    let channel = |high: u32, low: u32| f64::from(high * 16 + low) / 255.0;
    Ok(match digits[..] {
        [r, g, b] => [channel(r, r), channel(g, g), channel(b, b), 1.0],
        [r, g, b, a] => [channel(r, r), channel(g, g), channel(b, b), channel(a, a)],
        [r, r2, g, g2, b, b2] => [channel(r, r2), channel(g, g2), channel(b, b2), 1.0],
        [r, r2, g, g2, b, b2, a, a2] => [channel(r, r2), channel(g, g2), channel(b, b2), channel(a, a2)],
        _ => bail!("color `{color}` must be #rgb, #rgba, #rrggbb or #rrggbbaa"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scalar(v: &Value) -> Result<Scalar> {
        Scalar::parse(v, Scope::Layer)
    }

    fn at(a: &Scalar, t: f64) -> f64 {
        a.value(&Vars { t, ..Default::default() })
    }

    #[test]
    fn keyframes_interpolate_and_hold() {
        let a = scalar(&json!([{"t": 1, "v": 0}, {"t": 2, "v": 10}, {"t": 3, "v": 0, "ease": "hold"}])).unwrap();
        assert_eq!(at(&a, 0.0), 0.0);
        assert_eq!(at(&a, 1.5), 5.0);
        assert_eq!(at(&a, 2.5), 10.0);
        assert_eq!(at(&a, 3.5), 0.0);
    }

    #[test]
    fn eased_and_bezier_keys() {
        let a = scalar(&json!([{"t": 0, "v": 0}, {"t": 1, "v": 1, "ease": "outExpo"}])).unwrap();
        assert!(at(&a, 0.5) > 0.9);
        let b = scalar(&json!([{"t": 0, "v": 0}, {"t": 1, "v": 1, "ease": [0.42, 0, 0.58, 1]}])).unwrap();
        assert!((at(&b, 0.5) - 0.5).abs() < 1e-3);
    }

    #[test]
    fn vectors_and_colors() {
        let v: Pair = serde_json::from_value(json!([{"t": 0, "v": [0, 10]}, {"t": 1, "v": [10, 20]}])).unwrap();
        assert_eq!(v.eval(&Vars { t: 0.5, ..Default::default() }), [5.0, 15.0]);
        let mixed: Pair = serde_json::from_value(json!([540, "960 + t * 10"])).unwrap();
        assert_eq!(mixed.eval(&Vars { t: 1.0, ..Default::default() }), [540.0, 970.0]);
        let c: Color = serde_json::from_value(json!("#ff000080")).unwrap();
        let rgba = c.eval(&Vars::default());
        assert_eq!(rgba[0], 1.0);
        assert!((rgba[3] - 128.0 / 255.0).abs() < 1e-9);
    }

    #[test]
    fn bad_values_explain_themselves() {
        let e = scalar(&json!([{"t": 1, "v": 0}, {"t": 0, "v": 1}])).unwrap_err();
        assert!(e.to_string().contains("in order"));
        let e = scalar(&json!([{"t": 0, "v": 0, "ease": "bouncy"}])).unwrap_err();
        assert!(e.to_string().contains("unknown ease"));
    }
}
