use crate::anim::{Color, Pair, Scalar, in_glyphs, keyframes, parse_hex};
use crate::effects::Effect;
use crate::expr::Scope;
use anyhow::{Context, Result, anyhow, bail};
use serde::de::value::MapDeserializer;
use serde::de::{Error as _, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct Comp {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub frames: u32,
    pub background: [f64; 4],
    pub audio: Vec<Audio>,
    pub loudness: Option<f64>,
    pub layers: Vec<Layer>,
}

impl Comp {
    /// The frame on screen at a time in seconds.
    pub fn frame_at(&self, time: f64) -> Result<u32> {
        if !(0.0..=self.duration).contains(&time) {
            bail!("time {time} is outside the video, which runs from 0 to {}s", self.duration);
        }
        Ok(((time * self.fps + 1e-6) as u32).min(self.frames - 1))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompJson<'a> {
    width: u32,
    height: u32,
    fps: f64,
    duration: f64,
    background: Option<String>,
    #[serde(default)]
    audio: Vec<Audio>,
    loudness: Option<f64>,
    #[serde(default, borrow)]
    layers: Vec<&'a RawValue>,
    #[serde(rename = "$schema")]
    _schema: Option<String>,
    _comment: Option<IgnoredAny>,
}

/// One audio source placed on the composition's timeline.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audio {
    pub src: PathBuf,
    #[serde(default)]
    pub start: f64,
    #[serde(default)]
    pub trim: f64,
    pub duration: Option<f64>,
    #[serde(default = "full_volume")]
    pub volume: f64,
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub fade_out: f64,
    #[serde(default, rename = "loop")]
    pub looped: bool,
}

fn full_volume() -> f64 {
    1.0
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blend {
    Normal,
    Add,
    Multiply,
    Screen,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    #[default]
    Fill,
    Contain,
    Cover,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    Left,
    #[default]
    Center,
    Right,
}

/// What a text layer's anchor measures.
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextBox {
    #[default]
    Layout,
    Ink,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaskMode {
    #[default]
    Alpha = 1,
    Luma = 2,
    InvertAlpha = 3,
    InvertLuma = 4,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reveal {
    pub progress: Scalar,
    pub angle: Option<f64>,
    pub softness: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mask {
    pub src: PathBuf,
    pub mode: Option<MaskMode>,
    pub rect: Option<[f64; 4]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Glyphs {
    #[serde(default, deserialize_with = "in_glyphs")]
    pub offset: Option<Pair>,
    #[serde(default, deserialize_with = "in_glyphs")]
    pub opacity: Option<Scalar>,
    #[serde(default, deserialize_with = "in_glyphs")]
    pub scale: Option<Pair>,
    #[serde(default, deserialize_with = "in_glyphs")]
    pub rotation: Option<Scalar>,
}

pub struct Layer {
    pub path: String,
    pub start: f64,
    pub duration: f64,
    pub common: Common,
    pub kind: Kind,
}

/// The fields every layer takes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Common {
    r#type: Type,
    name: Option<String>,
    start: Option<f64>,
    duration: Option<f64>,
    end: Option<f64>,
    pub position: Option<Pair>,
    pub anchor: Option<Pair>,
    pub scale: Option<Pair>,
    pub rotation: Option<Scalar>,
    pub opacity: Option<Scalar>,
    pub blend: Option<Blend>,
    pub clip: Option<[Scalar; 4]>,
    pub reveal: Option<Reveal>,
    pub mask: Option<Mask>,
}

const COMMON: [&str; 14] = [
    "type", "name", "start", "duration", "end", "position", "anchor", "scale", "rotation", "opacity", "blend", "clip",
    "reveal", "mask",
];

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Type {
    Image,
    Video,
    Text,
    Rect,
    Ellipse,
    Shader,
    Group,
}

pub enum Kind {
    Image(Image),
    Video(Video),
    Text { font: FontRef, text: Box<Text> },
    Rect(Rect),
    Ellipse(Ellipse),
    Shader(Shader),
    Group { layers: Vec<Layer>, size: Option<Pair>, isolate: bool },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    pub src: PathBuf,
    pub size: Option<Pair>,
    pub fit: Option<Fit>,
    pub tint: Option<Color>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Video {
    pub src: PathBuf,
    pub size: Option<Pair>,
    pub fit: Option<Fit>,
    pub tint: Option<Color>,
    trim: Option<f64>,
    r#loop: Option<bool>,
    volume: Option<f64>,
    muted: Option<bool>,
}

impl Video {
    pub fn trim(&self) -> f64 {
        self.trim.unwrap_or(0.0)
    }

    pub fn looped(&self) -> bool {
        self.r#loop.unwrap_or(false)
    }

    /// How loud its sound plays: 0 when muted.
    pub fn volume(&self) -> f64 {
        if self.muted.unwrap_or(false) { 0.0 } else { self.volume.unwrap_or(1.0) }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
    #[serde(rename = "text")]
    pub content: String,
    font: String,
    font_weight: Option<u16>,
    font_style: Option<FontStyle>,
    font_size: Option<f64>,
    pub color: Option<Color>,
    pub tracking: Option<Scalar>,
    pub line_height: Option<f64>,
    pub align: Option<Align>,
    pub max_width: Option<f64>,
    pub r#box: Option<TextBox>,
    pub glyphs: Option<Glyphs>,
    pub oversample: Option<f64>,
}

impl Text {
    pub fn font_size(&self) -> f64 {
        self.font_size.unwrap_or(48.0)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    pub size: Pair,
    pub color: Option<Color>,
    pub radius: Option<Scalar>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ellipse {
    pub size: Pair,
    pub color: Option<Color>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FontRef {
    File(PathBuf),
    Family { name: String, weight: u16, style: FontStyle },
}

pub struct Shader {
    pub size: Option<Pair>,
    pub source: ShaderSource,
    pub params: BTreeMap<String, Param>,
}

pub enum ShaderSource {
    Code(String),
    Effect(Effect),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShaderJson {
    size: Option<Pair>,
    code: Option<String>,
    effect: Option<Effect>,
    params: Option<BTreeMap<String, Param>>,
}

/// A shader param: one to four numbers.
pub struct Param(pub Vec<Scalar>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupJson<'a> {
    #[serde(borrow)]
    layers: Option<Vec<&'a RawValue>>,
    size: Option<Pair>,
    isolate: Option<bool>,
}

pub fn load(path: &Path) -> Result<Comp> {
    let text = std::fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))?;
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    parse(&text, dir)
}

pub fn parse(text: &str, dir: &Path) -> Result<Comp> {
    let de = &mut serde_json::Deserializer::from_str(text);
    let mut comp: CompJson = serde_path_to_error::deserialize(&mut *de).map_err(|e| {
        let path = e.path().to_string();
        let inner = e.into_inner();
        if path == "." || path == "?" { anyhow!("{inner}") } else { anyhow!("{path}: {inner}") }
    })?;
    de.end().map_err(|e| anyhow!("{e}: the file must hold one JSON object and nothing after it"))?;
    let (width, height) = (comp.width, comp.height);
    if width == 0 || height == 0 || width % 2 == 1 || height % 2 == 1 {
        bail!("width and height must be even and non-zero (video encoders need even sizes), got {width}x{height}");
    }
    if !(comp.fps > 0.0 && comp.fps <= 240.0) {
        bail!("fps must be more than 0 and at most 240, got {}", comp.fps);
    }
    if comp.duration <= 0.0 {
        bail!("duration must be positive, got {}", comp.duration);
    }
    if let Some(l) = comp.loudness.filter(|l| !(-70.0..=-5.0).contains(l)) {
        bail!("loudness must be between -70 and -5 LUFS (social platforms target about -14), got {l}");
    }
    let background = comp.background.as_deref().map(parse_hex).transpose().map_err(|e| anyhow!("background: {e}"))?;
    let mut builder = Builder { dir, errors: Vec::new() };
    let layers = builder.layers(&comp.layers, "layers", comp.duration);
    for (i, audio) in comp.audio.iter_mut().enumerate() {
        builder.audio(audio, &format!("audio[{i}]"));
    }
    if !builder.errors.is_empty() {
        bail!("{}", builder.errors.join("\n"));
    }
    Ok(Comp {
        width,
        height,
        fps: comp.fps,
        duration: comp.duration,
        frames: (comp.duration * comp.fps).round().max(1.0) as u32,
        background: background.unwrap_or([0.0, 0.0, 0.0, 1.0]),
        audio: comp.audio,
        loudness: comp.loudness,
        layers,
    })
}

type Fields<'a> = Vec<(String, &'a RawValue)>;

struct FieldsVisitor;

impl<'de> Visitor<'de> for FieldsVisitor {
    type Value = Fields<'de>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a layer object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        std::iter::from_fn(|| map.next_entry().transpose()).collect()
    }
}

/// Read some of a layer's fields, naming the exact one in an error. Line numbers are left out, because each
/// field is parsed on its own and they'd count from its start.
fn read<'a, T: Deserialize<'a>>(fields: Fields<'a>, at: &str) -> Result<T> {
    serde_path_to_error::deserialize(MapDeserializer::new(fields.into_iter())).map_err(|e| {
        let message = e.inner().to_string();
        let message = message.rsplit_once(" at line ").map_or(message.as_str(), |(message, _)| message);
        match e.path().to_string().as_str() {
            "." | "?" => anyhow!("{at}: {message}"),
            path => anyhow!("{at}.{path}: {message}"),
        }
    })
}

struct Builder<'a> {
    dir: &'a Path,
    errors: Vec<String>,
}

impl Builder<'_> {
    fn asset(&mut self, src: &mut PathBuf, at: &str) {
        *src = self.dir.join(&src);
        if !src.is_file() {
            let src = src.display();
            self.errors.push(format!("{at}: file not found: {src} (paths are relative to the spec file)"));
        }
    }

    fn not_negative(&mut self, fields: &[(&str, f64)], at: &str) {
        let negative = fields.iter().filter(|(_, value)| *value < 0.0);
        self.errors.extend(negative.map(|(field, value)| format!("{at}.{field} must be 0 or more, got {value}")));
    }

    fn audio(&mut self, a: &mut Audio, at: &str) {
        self.asset(&mut a.src, &format!("{at}.src"));
        let fields = [("trim", a.trim), ("volume", a.volume), ("fade_in", a.fade_in), ("fade_out", a.fade_out)];
        self.not_negative(&fields, at);
        if let Some(d) = a.duration.filter(|d| *d <= 0.0) {
            self.errors.push(format!("{at}.duration must be positive, got {d}"));
        }
    }

    fn layers(&mut self, list: &[&RawValue], at: &str, parent_duration: f64) -> Vec<Layer> {
        let mut layers = Vec::new();
        for (i, raw) in list.iter().enumerate() {
            match self.layer(raw, &format!("{at}[{i}]"), parent_duration) {
                Ok(layer) => layers.extend(Some(layer).filter(|l| l.duration > 0.0)),
                Err(e) => self.errors.push(e.to_string()),
            }
        }
        layers
    }

    fn layer(&mut self, raw: &RawValue, at: &str, parent_duration: f64) -> Result<Layer> {
        let fields = serde_json::Deserializer::from_str(raw.get()).deserialize_map(FieldsVisitor);
        let fields = fields.map_err(|e| anyhow!("{at}: {e}"))?;
        let (common, own) = fields.into_iter().partition(|(name, _)| COMMON.contains(&name.as_str()));
        let mut common: Common = read(common, at)?;
        let start = common.start.unwrap_or(0.0);
        let duration = match (common.duration, common.end) {
            (Some(_), Some(_)) => bail!("{at}: give `duration` or `end`, not both"),
            (Some(duration), None) => duration,
            (None, end) => end.unwrap_or(parent_duration) - start,
        };
        if let Some(mask) = &mut common.mask {
            self.asset(&mut mask.src, &format!("{at}.mask.src"));
        }
        let kind = self.kind(&common, own, at, duration)?;
        let path = common.name.as_ref().map_or(at.to_string(), |name| format!("{at} ({name})"));
        Ok(Layer { path, start, duration, common, kind })
    }

    fn kind(&mut self, common: &Common, own: Fields, at: &str, duration: f64) -> Result<Kind> {
        let masked = common.reveal.is_some() || common.mask.is_some();
        Ok(match common.r#type {
            Type::Image => {
                let mut image: Image = read(own, at)?;
                self.asset(&mut image.src, &format!("{at}.src"));
                Kind::Image(image)
            }
            Type::Video => {
                let mut video: Video = read(own, at)?;
                self.asset(&mut video.src, &format!("{at}.src"));
                self.not_negative(&[("trim", video.trim()), ("volume", video.volume.unwrap_or(1.0))], at);
                Kind::Video(video)
            }
            Type::Text => {
                let text: Box<Text> = read(own, at)?;
                self.not_negative(&[("font_size", text.font_size())], at);
                if let Some(o) = text.oversample.filter(|o| !(0.25..=8.0).contains(o)) {
                    bail!("{at}.oversample must be from 0.25 to 8, got {o}");
                }
                Kind::Text { font: self.font(&text, at)?, text }
            }
            Type::Rect => Kind::Rect(read(own, at)?),
            Type::Ellipse => Kind::Ellipse(read(own, at)?),
            Type::Shader if masked || common.clip.is_some() => bail!(
                "{at}: clip, reveal and mask don't apply to a shader layer; put it in a group with `isolate: true` and set them there"
            ),
            Type::Shader => Kind::Shader(shader(read(own, at)?).map_err(|e| anyhow!("{at}: {e}"))?),
            Type::Group => {
                let group: GroupJson = read(own, at)?;
                let layers = self.layers(&group.layers.unwrap_or_default(), &format!("{at}.layers"), duration);
                let isolate = group.isolate.unwrap_or(false);
                if masked && !isolate {
                    bail!(
                        "{at}: reveal and mask on a group need `isolate: true` (the group is drawn to its own layer first)"
                    );
                }
                Kind::Group { layers, size: group.size, isolate }
            }
        })
    }

    fn font(&mut self, text: &Text, at: &str) -> Result<FontRef> {
        let name = text.font.to_ascii_lowercase();
        if [".ttf", ".otf", ".ttc", ".otc"].iter().any(|extension| name.ends_with(extension)) {
            if text.font_weight.is_some() || text.font_style.is_some() {
                bail!(
                    "{at}: `font_weight` and `font_style` apply only when `font` is a family name; a font file is one weight and style, so point `font` at the file you want"
                );
            }
            let mut file = PathBuf::from(&text.font);
            self.asset(&mut file, &format!("{at}.font"));
            return Ok(FontRef::File(file));
        }
        let weight = text.font_weight.unwrap_or(400);
        if !(100..=900).contains(&weight) {
            bail!("{at}.font_weight must be from 100 to 900, got {weight}");
        }
        Ok(FontRef::Family { name: text.font.clone(), weight, style: text.font_style.unwrap_or_default() })
    }
}

fn shader(json: ShaderJson) -> Result<Shader> {
    let mut params = json.params.unwrap_or_default();
    let source = match (json.code, json.effect) {
        (Some(code), None) => ShaderSource::Code(code),
        (None, Some(effect)) => ShaderSource::Effect(effect),
        (Some(_), Some(_)) => bail!("give `code` or `effect`, not both"),
        (None, None) => bail!("a shader layer needs `code` (WGSL) or `effect` (a built-in name)"),
    };
    if let ShaderSource::Effect(effect) = source {
        let names: Vec<&str> = effect.params().iter().map(|(name, _)| *name).collect();
        if let Some(unknown) = params.keys().find(|name| !names.contains(&name.as_str())) {
            bail!("`params.{unknown}` isn't a param of this effect; it takes {}", names.join(", "));
        }
        for (name, default) in effect.params() {
            let default = || Param(default.iter().map(|x| Scalar::constant([*x])).collect());
            params.entry((*name).to_string()).or_insert_with(default);
        }
    }
    if params.len() > 16 {
        bail!("a shader takes at most 16 params");
    }
    params.keys().try_for_each(|name| check_param_name(name))?;
    Ok(Shader { size: json.size, source, params })
}

impl<'de> Deserialize<'de> for Param {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        let scalar = |v: &Value| Scalar::parse(v, Scope::Layer);
        let hex = value.as_str().filter(|text| text.starts_with('#'));
        let list = value.as_array().filter(|parts| (2..=4).contains(&parts.len()) && keyframes(&value).is_none());
        let parts = match (hex, list) {
            (Some(hex), _) => parse_hex(hex).map(|color| color.map(|x| Scalar::constant([x])).to_vec()),
            (None, Some(parts)) => parts.iter().map(scalar).collect(),
            (None, None) => scalar(&value).map(|x| vec![x]),
        };
        parts.map(Param).map_err(D::Error::custom)
    }
}

const RESERVED_SHADER_NAMES: &[&str] = &[
    "uv",
    "px",
    "res",
    "size",
    "time",
    "t",
    "frame",
    "dur",
    "u",
    "backdrop",
    "hash",
    "noise",
    "backdrop_tex",
    "backdrop_samp",
    "user_main",
    "vs",
    "fs",
    "VOut",
    "U",
];

fn check_param_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || name.starts_with(|c: char| c.is_ascii_digit())
        || name.starts_with("__")
        || name == "_"
    {
        bail!("param name `{name}` must be a WGSL identifier: letters, digits and _, not starting with a digit or __");
    }
    if wgpu::naga::keywords::wgsl::RESERVED.contains(&name) {
        bail!("param name `{name}` is a reserved word in WGSL; pick another name");
    }
    if RESERVED_SHADER_NAMES.contains(&name) {
        bail!("param name `{name}` is already defined in shader code (see `yehi docs`); pick another name");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(s: &str) -> String {
        match parse(s, Path::new(".")) {
            Ok(_) => panic!("expected an error"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn minimal_spec() {
        let c = parse(
            r##"{"width": 1080, "height": 1920, "fps": 30, "duration": 2, "background": "#112233",
                "layers": [{"type": "rect", "size": [100, 100], "color": "#fff"},
                           {"type": "group", "start": 1, "layers": [{"type": "ellipse", "size": [10, 10]}]}]}"##,
            Path::new("."),
        )
        .unwrap();
        assert_eq!(c.frames, 60);
        assert_eq!(c.layers.len(), 2);
        assert_eq!(c.layers[1].duration, 1.0);
        let Kind::Group { layers, .. } = &c.layers[1].kind else { panic!() };
        assert_eq!(layers[0].duration, 1.0);
    }

    #[test]
    fn typos_are_caught() {
        assert!(
            err(r#"{"width": 100, "height": 100, "fps": 30, "duration": 1, "layrs": []}"#)
                .contains("unknown field `layrs`")
        );
        let e = err(
            r#"{"width": 100, "height": 100, "fps": 30, "duration": 1, "layers": [{"type": "rect", "size": [1, 1], "text": "hi"}]}"#,
        );
        assert!(e.contains("layers[0].text: unknown field `text`"), "{e}");
        let e = err(
            r#"{"width": 100, "height": 100, "fps": 30, "duration": 1, "layers": [{"type": "rect", "size": [1, 1], "opacity": "t +"}]}"#,
        );
        assert!(e.contains("layers[0].opacity"), "{e}");
        let e = err(
            r#"{"width": 100, "height": 100, "fps": 30, "duration": 1, "layers": [{"type": "image", "src": "nope.png"}]}"#,
        );
        assert!(e.contains("file not found"), "{e}");
    }

    fn layer_err(layer: &str) -> String {
        err(&format!(r#"{{"width": 100, "height": 100, "fps": 30, "duration": 1, "layers": [{layer}]}}"#))
    }

    #[test]
    fn shader_params_are_checked() {
        let e = layer_err(r#"{"type": "shader", "effect": "grain", "params": {"amout": 1}}"#);
        assert!(e.contains("`params.amout` isn't a param of this effect; it takes amount, size_px"), "{e}");
        let e = layer_err(r#"{"type": "shader", "code": "vec4f(1.0)", "params": {"from": 1}}"#);
        assert!(e.contains("reserved word"), "{e}");
        let e = layer_err(r#"{"type": "shader", "code": "vec4f(1.0)", "params": {"uv": 1}}"#);
        assert!(e.contains("already defined"), "{e}");
    }

    #[test]
    fn glyph_vars_only_in_glyphs() {
        let e = layer_err(r#"{"type": "rect", "size": [10, 10], "opacity": "i / n"}"#);
        assert!(e.contains("layers[0].opacity: `i` exists only in a text layer's `glyphs`"), "{e}");
    }

    #[test]
    fn hidden_layers_are_still_checked() {
        let e = layer_err(r#"{"type": "group", "start": 5, "layers": [{"type": "sprite"}]}"#);
        assert!(e.contains("layers[0].layers[0].type: unknown variant `sprite`"), "{e}");
    }

    #[test]
    fn repeated_fields_are_rejected() {
        let e = layer_err(r#"{"type": "rect", "size": [1, 1], "size": [2, 2]}"#);
        assert!(e.contains("duplicate field `size`"), "{e}");
        let e = layer_err(r#"{"type": "rect", "type": "ellipse", "size": [1, 1]}"#);
        assert!(e.contains("duplicate field `type`"), "{e}");
    }

    #[test]
    fn every_bad_layer_is_reported() {
        let e = layer_err(r#"{"type": "rect"}, {"type": "group", "layers": [{"type": "rect", "size": [1, "t +"]}]}"#);
        assert!(e.contains("layers[0]: missing field `size`"), "{e}");
        assert!(e.contains("layers[1].layers[0].size: "), "{e}");
    }

    #[test]
    fn one_json_object_only() {
        let e = err(r#"{"width": 100, "height": 100, "fps": 30, "duration": 1} THIS IS NOT JSON"#);
        assert!(e.contains("nothing after it"), "{e}");
    }

    #[test]
    fn ranges_are_checked() {
        assert!(err(r#"{"width": 100, "height": 100, "fps": 30, "duration": 1, "loudness": 5}"#).contains("loudness"));
        assert!(err(r#"{"width": 100, "height": 100, "fps": 0, "duration": 1}"#).contains("more than 0"));
        let e = layer_err(r#"{"type": "text", "text": "hi", "font": "f.ttf", "font_weight": 700}"#);
        assert!(e.contains("only when `font` is a family name"), "{e}");
        let e = layer_err(
            r#"{"type": "video", "src": "v.mp4", "trim": -1, "volume": -0.5}, {"type": "text", "text": "hi", "font": "Arial", "font_size": -4}"#,
        );
        assert!(e.contains("layers[0].trim must be 0 or more, got -1"), "{e}");
        assert!(e.contains("layers[0].volume must be 0 or more, got -0.5"), "{e}");
        assert!(e.contains("layers[1].font_size must be 0 or more, got -4"), "{e}");
    }

    #[test]
    fn odd_sizes_are_rejected() {
        assert!(err(r#"{"width": 101, "height": 100, "fps": 30, "duration": 1}"#).contains("even"));
    }
}
