use crate::anim::{Color, Pair, Scalar};
use crate::expr::Vars;
use crate::gpu::{Backdrop, Draw, Gpu, Inst, Op, Program, Target, Texture, Uniforms};
use crate::spec::{
    self, Audio, Blend, Common, Comp, Fit, Glyphs, Kind, Layer, Param, Reveal, Shader, ShaderSource, Text, TextBox,
};
use crate::text::{self, Atlas, Fonts, GlyphQuad, TextLayout};
use crate::video::{self, Decoder};
use anyhow::{Context, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use wgpu::TextureFormat;

#[derive(Clone, Copy, Debug)]
pub struct Aff {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

impl Aff {
    const ID: Aff = Aff { a: 1.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };
    fn translate(x: f64, y: f64) -> Aff {
        Aff { tx: x, ty: y, ..Aff::ID }
    }
    fn scale(x: f64, y: f64) -> Aff {
        Aff { a: x, d: y, ..Aff::ID }
    }
    fn rotate(deg: f64) -> Aff {
        let (s, c) = deg.to_radians().sin_cos();
        Aff { a: c, b: s, c: -s, d: c, tx: 0.0, ty: 0.0 }
    }
    fn then(self, inner: Aff) -> Aff {
        Aff {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            tx: self.a * inner.tx + self.c * inner.ty + self.tx,
            ty: self.b * inner.tx + self.d * inner.ty + self.ty,
        }
    }
    fn linear(&self) -> [f32; 4] {
        f32s([self.a, self.b, self.c, self.d])
    }
    /// The size of a pixel in this transform's local units.
    fn pixel(&self) -> f64 {
        1.0 / self.det().abs().sqrt().max(1e-9)
    }
    fn det(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }
    fn inverse(&self) -> Option<Aff> {
        let det = self.det();
        if det.abs() < 1e-12 {
            return None;
        }
        let (a, b, c, d) = (self.d / det, -self.b / det, -self.c / det, self.a / det);
        Some(Aff { a, b, c, d, tx: -(a * self.tx + c * self.ty), ty: -(b * self.tx + d * self.ty) })
    }
}

/// A clip rect, and the transform from pixels to the space it's in, as the compositor reads them.
#[derive(Clone, Copy)]
struct Clip {
    linear: [f32; 4],
    translate_and_size: [f32; 4],
}

impl Clip {
    const NONE: Clip = Clip { linear: [1.0, 0.0, 0.0, 1.0], translate_and_size: [0.0, 0.0, -1.0, -1.0] };

    fn new([x, y, w, h]: [f64; 4], space: &Aff) -> Clip {
        space.inverse().map_or(Clip::NONE, |inv| Clip {
            linear: inv.linear(),
            translate_and_size: f32s([inv.tx - x, inv.ty - y, w.max(0.0), h.max(0.0)]),
        })
    }
}

/// What a layer inherits from the group, or target, it's drawn in.
#[derive(Clone, Copy)]
struct Parent {
    aff: Aff,
    size: [f64; 2],
    opacity: f64,
    clip: Clip,
    target_size: [f64; 2],
}

impl Parent {
    fn target(size: [f64; 2]) -> Parent {
        Parent { aff: Aff::ID, size, opacity: 1.0, clip: Clip::NONE, target_size: size }
    }
}

/// A layer with everything it needs to draw loaded.
struct Node<'a> {
    layer: &'a Layer,
    blend: Blend,
    mask: Option<Texture>,
    content: Content<'a>,
}

enum Content<'a> {
    Picture(Picture<'a>),
    Text { text: &'a Text, layout: TextLayout, shrink: f64 },
    Rect(&'a spec::Rect),
    Ellipse(&'a spec::Ellipse),
    Shader { shader: &'a Shader, program: Rc<Program>, backdrop: Option<Texture> },
    Group { size: Option<&'a Pair>, nodes: Vec<Node<'a>> },
    Isolated { target: Target, size: [f64; 2], nodes: Vec<Node<'a>> },
}

struct Picture<'a> {
    texture: Texture,
    pixels: [f64; 2],
    size: Option<&'a Pair>,
    fit: Fit,
    tint: Option<&'a Color>,
    video: Option<Decoder>,
}

/// Everything the GPU needs to draw one frame.
pub struct Frame {
    pub instances: Vec<Inst>,
    pub ops: Vec<Op>,
}

pub struct Scene<'a> {
    pub comp: &'a Comp,
    pub gpu: Gpu,
    pub main: Target,
    /// Audio from video layers, placed on the composition's timeline.
    pub video_audio: Vec<Audio>,
    nodes: Vec<Node<'a>>,
    atlas: Atlas,
    pages: Vec<Texture>,
}

struct Image {
    size: (u32, u32),
    levels: Vec<Vec<u8>>,
}

fn load_image(path: &Path, max: u32) -> Result<Image> {
    let mut image = image::open(path).with_context(|| format!("can't read image {}", path.display()))?;
    if image.width() > max || image.height() > max {
        image = image.resize(max, max, image::imageops::FilterType::Lanczos3);
    }
    let rgba = image.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok(Image { size: (w, h), levels: mips(w, h, premultiply(rgba.into_raw())) })
}

fn premultiply(mut px: Vec<u8>) -> Vec<u8> {
    for p in px.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        if a < 255 {
            p[0] = ((u32::from(p[0]) * a + 127) / 255) as u8;
            p[1] = ((u32::from(p[1]) * a + 127) / 255) as u8;
            p[2] = ((u32::from(p[2]) * a + 127) / 255) as u8;
        }
    }
    px
}

fn mips(w: u32, h: u32, base: Vec<u8>) -> Vec<Vec<u8>> {
    let mut out = vec![base];
    let (mut w, mut h) = (w, h);
    while w > 1 || h > 1 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let src = out.last().unwrap();
        let mut dst = vec![0u8; (nw * nh * 4) as usize];
        dst.par_chunks_mut((nw * 4) as usize).enumerate().for_each(|(y, row)| {
            let y0 = (y as u32 * 2).min(h - 1);
            let y1 = (y0 + 1).min(h - 1);
            for x in 0..nw as usize {
                let x0 = (x as u32 * 2).min(w - 1);
                let x1 = (x0 + 1).min(w - 1);
                for c in 0..4 {
                    let s = |xx: u32, yy: u32| u32::from(src[((yy * w + xx) * 4) as usize + c]);
                    row[x * 4 + c] = ((s(x0, y0) + s(x1, y0) + s(x0, y1) + s(x1, y1) + 2) / 4) as u8;
                }
            }
        });
        out.push(dst);
        w = nw;
        h = nh;
    }
    out
}

fn reads_backdrop(shader: &Shader) -> bool {
    matches!(&shader.source, ShaderSource::Code(code) if code.contains("backdrop("))
}

fn needs_backdrop(layers: &[Layer]) -> bool {
    layers.iter().any(|l| match &l.kind {
        Kind::Shader(s) => reads_backdrop(s),
        Kind::Group { layers, isolate: false, .. } => needs_backdrop(layers),
        _ => false,
    })
}

fn backdrop_for(layers: &[Layer]) -> Backdrop {
    if needs_backdrop(layers) { Backdrop::Read } else { Backdrop::Unread }
}

fn image_paths<'a>(layers: &'a [Layer], paths: &mut Vec<&'a Path>) {
    for layer in layers {
        paths.extend(layer.common.mask.as_ref().map(|mask| mask.src.as_path()));
        match &layer.kind {
            Kind::Image(image) => paths.push(&image.src),
            Kind::Group { layers, .. } => image_paths(layers, paths),
            _ => {}
        }
    }
}

fn shader_source(shader: &Shader) -> String {
    let params: Vec<String> = shader
        .params
        .iter()
        .enumerate()
        .map(|(k, (name, Param(parts)))| {
            let swizzle = [".x", ".xy", ".xyz", ".xyzw"][parts.len() - 1];
            format!("    let {name} = u.p[{k}]{swizzle};\n")
        })
        .collect();
    let (code, output) = match &shader.source {
        ShaderSource::Effect(effect) => (effect.code().to_string(), "c"),
        ShaderSource::Code(code) if code.contains("return") => (code.clone(), "vec4f(c.rgb * c.a, c.a)"),
        ShaderSource::Code(code) => {
            (format!("    return {};", code.trim().trim_end_matches(';')), "vec4f(c.rgb * c.a, c.a)")
        }
    };
    include_str!("shaders/shader_layer.wgsl")
        .replace("//PARAMS", &params.concat())
        .replace("//CODE", &code)
        .replace("//OUTPUT", &format!("    return {output} * u.opacity;"))
}

impl<'a> Scene<'a> {
    pub fn load(comp: &'a Comp, gpu: Gpu) -> Result<Scene<'a>> {
        let mut paths = Vec::new();
        image_paths(&comp.layers, &mut paths);
        paths.sort_unstable();
        paths.dedup();
        let images: Vec<_> = paths.into_par_iter().map(|p| (p, load_image(p, gpu.max_texture))).collect();
        let mut textures = HashMap::new();
        for (path, image) in images {
            let Image { size, levels } = image?;
            let texture = gpu.image(&path.to_string_lossy(), TextureFormat::Rgba8Unorm, size, &levels);
            textures.insert(path, (texture, [f64::from(size.0), f64::from(size.1)]));
        }
        let main = gpu.target(comp.width, comp.height, backdrop_for(&comp.layers))?;
        let mut loader = Loader {
            gpu: &gpu,
            fps: comp.fps,
            images: textures,
            fonts: Fonts::new(),
            shaper: swash::shape::ShapeContext::new(),
            atlas: Atlas::new(),
            audio: Vec::new(),
        };
        let place = Place {
            size: [f64::from(comp.width), f64::from(comp.height)],
            target: &main,
            blend: Blend::Normal,
            window: Window { offset: 0.0, from: 0.0, to: comp.duration },
        };
        let nodes = loader.nodes(&comp.layers, &place)?;
        let Loader { atlas, audio: video_audio, .. } = loader;
        let page = |pixels: &Vec<u8>| {
            gpu.image("glyphs", TextureFormat::R8Unorm, (text::PAGE, text::PAGE), std::slice::from_ref(pixels))
        };
        let pages = atlas.pages.iter().map(page).collect();
        Ok(Scene { comp, gpu, main, video_audio, nodes, atlas, pages })
    }

    /// Evaluate a frame. Video frames and shader uniforms are uploaded here.
    pub fn frame(&mut self, frame: u32) -> Result<Frame> {
        let time = f64::from(frame) / self.comp.fps;
        let mut painter = Painter {
            gpu: &self.gpu,
            atlas: &self.atlas,
            pages: &self.pages,
            fps: self.comp.fps,
            frame: Vars { time, frame: f64::from(frame), ..Vars::default() },
            instances: Vec::with_capacity(256),
            ops: Vec::new(),
        };
        let parent = Parent::target([f64::from(self.comp.width), f64::from(self.comp.height)]);
        painter.nodes(&mut self.nodes, time, &parent)?;
        Ok(Frame { instances: painter.instances, ops: painter.ops })
    }
}

#[derive(Clone, Copy)]
struct Window {
    offset: f64,
    from: f64,
    to: f64,
}

impl Window {
    fn child(self, l: &Layer) -> Window {
        let start = self.offset + l.start;
        Window { offset: start, from: self.from.max(start), to: self.to.min(start + l.duration) }
    }
}

/// Where a layer is loaded: its parent's size, what it draws into and how, and when it's visible.
#[derive(Clone, Copy)]
struct Place<'t> {
    size: [f64; 2],
    target: &'t Target,
    blend: Blend,
    window: Window,
}

struct Loader<'a, 'g> {
    gpu: &'g Gpu,
    fps: f64,
    images: HashMap<&'a Path, (Texture, [f64; 2])>,
    fonts: Fonts,
    shaper: swash::shape::ShapeContext,
    atlas: Atlas,
    audio: Vec<Audio>,
}

impl<'a> Loader<'a, '_> {
    fn nodes(&mut self, layers: &'a [Layer], place: &Place) -> Result<Vec<Node<'a>>> {
        layers.iter().map(|layer| self.node(layer, place).with_context(|| layer.path.clone())).collect()
    }

    fn node(&mut self, layer: &'a Layer, place: &Place) -> Result<Node<'a>> {
        let blend = layer.common.blend.unwrap_or(place.blend);
        let place = Place { blend, window: place.window.child(layer), ..*place };
        let content = match &layer.kind {
            Kind::Image(image) => {
                let (texture, pixels) = self.images[image.src.as_path()].clone();
                let (size, tint) = (image.size.as_ref(), image.tint.as_ref());
                Content::Picture(Picture {
                    texture,
                    pixels,
                    size,
                    tint,
                    fit: image.fit.unwrap_or_default(),
                    video: None,
                })
            }
            Kind::Video(video) => Content::Picture(self.video(video, place.window)?),
            Kind::Text { font, text } => self.text(font, text, layer.duration)?,
            Kind::Rect(rect) => Content::Rect(rect),
            Kind::Ellipse(ellipse) => Content::Ellipse(ellipse),
            Kind::Shader(shader) => Content::Shader {
                shader,
                program: Rc::new(self.gpu.program(&shader_source(shader), place.target, blend)?),
                backdrop: place.target.backdrop.clone().filter(|_| reads_backdrop(shader)),
            },
            Kind::Group { layers, size, isolate: false } => {
                let inner = size.as_ref().and_then(Pair::as_constant).unwrap_or(place.size);
                Content::Group { size: size.as_ref(), nodes: self.nodes(layers, &Place { size: inner, ..place })? }
            }
            Kind::Group { layers, size, isolate: true } => {
                let size = size.as_ref().map_or(Some(place.size), Pair::as_constant);
                let size = size.context("an isolated group: `size` can't animate here")?.map(|x| x.round().max(1.0));
                let target = self.gpu.target(size[0] as u32, size[1] as u32, backdrop_for(layers))?;
                let inner = Place { size, target: &target, blend: Blend::Normal, ..place };
                let nodes = self.nodes(layers, &inner)?;
                Content::Isolated { target, size, nodes }
            }
        };
        let mask = layer.common.mask.as_ref().map(|mask| self.images[mask.src.as_path()].0.clone());
        Ok(Node { layer, blend, mask, content })
    }

    fn video(&mut self, video: &'a spec::Video, window: Window) -> Result<Picture<'a>> {
        let info = video::probe(&video.src)?;
        let (w, h) = (info.width.min(self.gpu.max_texture), info.height.min(self.gpu.max_texture));
        let looped = video.r#loop.unwrap_or(false);
        let trim = video.trim.unwrap_or(0.0);
        let decoder = Decoder::new(video.src.clone(), trim, self.fps, w, h, looped, &info);
        let volume = if video.muted.unwrap_or(false) { 0.0 } else { video.volume.unwrap_or(1.0) };
        let hidden_by_parent = (window.from - window.offset).max(0.0);
        let trim = trim + hidden_by_parent;
        let visible = window.to - window.from;
        let duration = if looped { visible } else { visible.min(info.duration - trim) };
        if info.has_audio && volume > 0.0 && duration > 0.0 {
            self.audio.push(Audio {
                src: video.src.clone(),
                start: window.from,
                trim,
                duration: Some(duration),
                volume,
                fade_in: 0.0,
                fade_out: 0.0,
                looped,
            });
        }
        let black = vec![0; (w * h * 4) as usize];
        Ok(Picture {
            texture: self.gpu.image("video", TextureFormat::Rgba8Unorm, (w, h), &[black]),
            pixels: [f64::from(w), f64::from(h)],
            size: video.size.as_ref(),
            fit: video.fit.unwrap_or_default(),
            tint: video.tint.as_ref(),
            video: Some(decoder),
        })
    }

    fn text(&mut self, font: &spec::FontRef, text: &'a Text, duration: f64) -> Result<Content<'a>> {
        let font = self.fonts.load(font)?;
        let layout = text::layout(
            &self.fonts,
            &mut self.atlas,
            &mut self.shaper,
            font,
            &text.content,
            text.font_size() as f32,
            text.line_height.unwrap_or(1.2) as f32,
            text.align.unwrap_or_default(),
            text.oversample.unwrap_or(1.0) as f32,
        );
        let at_end = Vars { t: duration, dur: duration, ..Default::default() };
        let [width, _] = layout.box_size(tracking(text, &at_end));
        let shrink = text.max_width.filter(|max| width > *max).map_or(1.0, |max| max / width);
        Ok(Content::Text { text, layout, shrink })
    }
}

/// Letter spacing in pixels.
fn tracking(text: &Text, vars: &Vars) -> f32 {
    (scalar(text.tracking.as_ref(), 0.0, vars) * text.font_size()) as f32
}

fn scalar(value: Option<&Scalar>, default: f64, vars: &Vars) -> f64 {
    value.map_or(default, |x| x.value(vars))
}

fn pair(value: Option<&Pair>, default: [f64; 2], vars: &Vars) -> [f64; 2] {
    value.map_or(default, |x| x.eval(vars))
}

fn color(value: Option<&Color>, vars: &Vars) -> [f64; 4] {
    value.map_or([1.0; 4], |x| x.eval(vars))
}

fn premultiplied([r, g, b, a]: [f64; 4], opacity: f64) -> [f32; 4] {
    let a = a * opacity;
    f32s([r * a, g * a, b * a, a])
}

fn f32s(x: [f64; 4]) -> [f32; 4] {
    x.map(|x| x as f32)
}

/// How one layer draws in one frame.
struct Brush {
    aff: Aff,
    vars: Vars,
    opacity: f64,
    blend: Blend,
    mask: Texture,
    /// The parts of an instance that all of the layer's quads share.
    shared: Inst,
}

/// One quad: a rect in the layer's box, and what fills it.
struct Fill<'t> {
    shape: Shape,
    texture: &'t Texture,
    rect: [f64; 4],
    uv: [f32; 4],
    color: [f32; 4],
}

/// What the compositor draws in a quad.
enum Shape {
    Image,
    Glyph,
    Rect { radius: f64 },
    Ellipse,
}

const WHOLE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

struct Painter<'s> {
    gpu: &'s Gpu,
    atlas: &'s Atlas,
    pages: &'s [Texture],
    fps: f64,
    frame: Vars,
    instances: Vec<Inst>,
    ops: Vec<Op>,
}

impl Painter<'_> {
    fn nodes(&mut self, nodes: &mut [Node], time: f64, parent: &Parent) -> Result<()> {
        for node in nodes {
            let Layer { start, duration, .. } = *node.layer;
            if (start..start + duration).contains(&time) {
                self.node(node, &Vars { t: time - start, dur: duration, ..self.frame }, parent)?;
            }
        }
        Ok(())
    }

    fn node(&mut self, node: &mut Node, vars: &Vars, parent: &Parent) -> Result<()> {
        let common = &node.layer.common;
        let opacity = parent.opacity * scalar(common.opacity.as_ref(), 1.0, vars).clamp(0.0, 1.0);
        if opacity <= 0.0 && !matches!(node.content, Content::Shader { .. }) {
            return Ok(());
        }
        let clip = common.clip.as_ref().map_or(parent.clip, |clip| {
            let rect = clip.each_ref().map(|x| x.value(vars));
            Clip::new(rect, &parent.aff)
        });
        let (blend, mask) = (node.blend, node.mask.as_ref().unwrap_or(&self.gpu.white).clone());
        let brush = |size, scale| {
            let aff = parent.aff.then(local_transform(common, vars, parent.size, size, scale));
            Brush { aff, vars: *vars, opacity, blend, mask, shared: shared_instance(common, vars, size, &aff, clip) }
        };
        match &mut node.content {
            Content::Picture(picture) => {
                let size = pair(picture.size, picture.pixels, vars);
                self.picture(picture, size, &brush(size, 1.0))?;
            }
            Content::Text { text, layout, shrink } => {
                let (quads, ..) = layout.quads(self.atlas, tracking(text, vars));
                let (origin, size) = match text.r#box.unwrap_or_default() {
                    TextBox::Ink if !quads.is_empty() => ink_bounds(&quads),
                    TextBox::Ink | TextBox::Layout => ([0.0, 0.0], layout.box_size(tracking(text, vars))),
                };
                self.text(text, &quads, origin, &brush(size, *shrink));
            }
            Content::Rect(rect) => {
                let (size, fill) = (rect.size.eval(vars), color(rect.color.as_ref(), vars));
                let shape = Shape::Rect { radius: scalar(rect.radius.as_ref(), 0.0, vars) };
                self.box_filled(&brush(size, 1.0), size, shape, fill);
            }
            Content::Ellipse(ellipse) => {
                let (size, fill) = (ellipse.size.eval(vars), color(ellipse.color.as_ref(), vars));
                self.box_filled(&brush(size, 1.0), size, Shape::Ellipse, fill);
            }
            Content::Shader { shader, program, backdrop } => {
                let size = pair(shader.size.as_ref(), parent.size, vars);
                self.gpu.write_uniforms(program, &uniforms(shader, &brush(size, 1.0), size, parent.target_size));
                self.ops.extend(backdrop.clone().map(Op::CopyTo));
                self.push(Draw::Shader(program.clone()));
            }
            Content::Group { size, nodes } => {
                let size = pair(*size, parent.size, vars);
                self.nodes(nodes, vars.t, &Parent { aff: brush(size, 1.0).aff, size, opacity, clip, ..*parent })?;
            }
            Content::Isolated { target, size, nodes } => {
                let outer = std::mem::take(&mut self.ops);
                self.nodes(nodes, vars.t, &Parent::target(*size))?;
                let ops = std::mem::replace(&mut self.ops, outer);
                self.ops.push(Op::Isolate { target: target.clone(), ops });
                let (rect, color) = ([0.0, 0.0, size[0], size[1]], premultiplied([1.0; 4], opacity));
                let brush = brush(*size, 1.0);
                let fill = Fill { shape: Shape::Image, texture: &target.texture, rect, uv: WHOLE, color };
                self.quad(&brush, brush.aff, &fill);
            }
        }
        Ok(())
    }

    fn picture(&mut self, picture: &mut Picture, size: [f64; 2], brush: &Brush) -> Result<()> {
        if let Some(decoder) = &mut picture.video
            && let Some(pixels) = decoder.frame((brush.vars.t * self.fps + 1e-6).floor() as i64)?
        {
            self.gpu.write(&picture.texture, 0, &pixels);
        }
        let (rect, uv) = fitted(picture.fit, size, picture.pixels);
        let color = premultiplied(color(picture.tint, &brush.vars), brush.opacity);
        let fill = Fill { shape: Shape::Image, texture: &picture.texture, rect, uv, color };
        self.quad(brush, brush.aff.then(Aff::translate(rect[0], rect[1])), &fill);
        Ok(())
    }

    fn box_filled(&mut self, brush: &Brush, [w, h]: [f64; 2], shape: Shape, color: [f64; 4]) {
        let color = premultiplied(color, brush.opacity);
        let fill = Fill { shape, texture: &self.gpu.white, rect: [0.0, 0.0, w, h], uv: WHOLE, color };
        self.quad(brush, brush.aff, &fill);
    }

    fn text(&mut self, text: &Text, quads: &[GlyphQuad], origin: [f64; 2], brush: &Brush) {
        let fill = color(text.color.as_ref(), &brush.vars);
        for quad in quads {
            let rect = [f64::from(quad.x) - origin[0], f64::from(quad.y) - origin[1], quad.w.into(), quad.h.into()];
            let vars = Vars { i: f64::from(quad.index), n: quads.len() as f64, ..brush.vars };
            let (aff, opacity) = glyph_motion(text.glyphs.as_ref(), rect, &vars);
            if opacity <= 0.0 {
                continue;
            }
            let glyph = self.atlas.glyphs[quad.atlas];
            let uv = [glyph.x, glyph.y, glyph.x + glyph.w, glyph.y + glyph.h].map(|x| x as f32 / text::PAGE as f32);
            let color = premultiplied(fill, brush.opacity * opacity);
            let texture = &self.pages[glyph.page as usize];
            self.quad(brush, brush.aff.then(aff), &Fill { shape: Shape::Glyph, texture, rect, uv, color });
        }
    }

    /// Add to the current pass, starting one when the last op was something else.
    fn push(&mut self, draw: Draw) {
        match self.ops.last_mut() {
            Some(Op::Pass(draws)) => draws.push(draw),
            _ => self.ops.push(Op::Pass(vec![draw])),
        }
    }

    fn quad(&mut self, brush: &Brush, aff: Aff, fill: &Fill) {
        let (kind, radius, padding) = match fill.shape {
            Shape::Image => (0.0, 0.0, aff.pixel()),
            Shape::Glyph => (1.0, 0.0, 0.0),
            Shape::Rect { radius } => (2.0, radius, aff.pixel()),
            Shape::Ellipse => (3.0, 0.0, aff.pixel()),
        };
        let first = self.instances.len() as u32;
        self.instances.push(Inst {
            m: aff.linear(),
            t_size: f32s([aff.tx, aff.ty, fill.rect[2], fill.rect[3]]),
            uv: fill.uv,
            color: fill.color,
            lbox: f32s(fill.rect),
            params: [kind, radius as f32, brush.shared.params[2], padding as f32],
            ..brush.shared
        });
        if let Some(Op::Pass(draws)) = self.ops.last_mut()
            && let Some(Draw::Quads { blend, texture, mask, instances }) = draws.last_mut()
            && (*blend, &*texture, &*mask, instances.end) == (brush.blend, fill.texture, &brush.mask, first)
        {
            instances.end += 1;
            return;
        }
        let (blend, texture, mask) = (brush.blend, fill.texture.clone(), brush.mask.clone());
        self.push(Draw::Quads { blend, texture, mask, instances: first..first + 1 });
    }
}

fn shared_instance(common: &Common, vars: &Vars, size: [f64; 2], aff: &Aff, clip: Clip) -> Inst {
    let mask = common.mask.as_ref();
    let mask_mode = mask.map_or(0.0, |mask| mask.mode.unwrap_or_default() as u32 as f32);
    let mask_rect = mask.map_or([0.0, 0.0, 1.0, 1.0], |mask| mask.rect.unwrap_or([0.0, 0.0, size[0], size[1]]));
    Inst {
        clip_m: clip.linear,
        clip_t: clip.translate_and_size,
        reveal: common.reveal.as_ref().map_or([1.0, 0.0, 0.0, -1.0], |r| reveal_edge(r, size, aff, vars)),
        mask_r: f32s(mask_rect),
        params: [0.0, 0.0, mask_mode, 0.0],
        ..Inst::default()
    }
}

fn local_transform(common: &Common, vars: &Vars, parent: [f64; 2], size: [f64; 2], shrink: f64) -> Aff {
    let anchor = pair(common.anchor.as_ref(), [0.5, 0.5], vars);
    let position = pair(common.position.as_ref(), parent.map(|x| x / 2.0), vars);
    let scale = pair(common.scale.as_ref(), [1.0, 1.0], vars);
    Aff::translate(position[0], position[1])
        .then(Aff::rotate(scalar(common.rotation.as_ref(), 0.0, vars)))
        .then(Aff::scale(scale[0] * shrink, scale[1] * shrink))
        .then(Aff::translate(-anchor[0] * size[0], -anchor[1] * size[1]))
}

/// A glyph's own transform and opacity. It scales and turns around its center.
fn glyph_motion(glyphs: Option<&Glyphs>, [x, y, w, h]: [f64; 4], vars: &Vars) -> (Aff, f64) {
    let Some(glyphs) = glyphs else {
        return (Aff::translate(x, y), 1.0);
    };
    let offset = pair(glyphs.offset.as_ref(), [0.0, 0.0], vars);
    let scale = pair(glyphs.scale.as_ref(), [1.0, 1.0], vars);
    let aff = Aff::translate(x + w / 2.0 + offset[0], y + h / 2.0 + offset[1])
        .then(Aff::rotate(scalar(glyphs.rotation.as_ref(), 0.0, vars)))
        .then(Aff::scale(scale[0], scale[1]))
        .then(Aff::translate(-w / 2.0, -h / 2.0));
    (aff, scalar(glyphs.opacity.as_ref(), 1.0, vars).clamp(0.0, 1.0))
}

fn ink_bounds(quads: &[text::GlyphQuad]) -> ([f64; 2], [f64; 2]) {
    let x0 = quads.iter().map(|g| g.x).fold(f32::MAX, f32::min);
    let y0 = quads.iter().map(|g| g.y).fold(f32::MAX, f32::min);
    let x1 = quads.iter().map(|g| g.x + g.w).fold(f32::MIN, f32::max);
    let y1 = quads.iter().map(|g| g.y + g.h).fold(f32::MIN, f32::max);
    ([f64::from(x0), f64::from(y0)], [f64::from(x1 - x0), f64::from(y1 - y0)])
}

/// The direction the edge travels, where it is, and how soft, as the compositor reads them.
fn reveal_edge(reveal: &Reveal, [w, h]: [f64; 2], aff: &Aff, vars: &Vars) -> [f32; 4] {
    let (sin, cos) = reveal.angle.unwrap_or(0.0).to_radians().sin_cos();
    let (across, down) = (w * cos, h * sin);
    let start = across.min(0.0) + down.min(0.0);
    let end = across.max(0.0) + down.max(0.0);
    let softness = reveal.softness.unwrap_or(0.0).max(aff.pixel());
    let progress = reveal.progress.value(vars).clamp(0.0, 1.0);
    f32s([cos, sin, start + progress * (end - start + softness), softness])
}

fn uniforms(shader: &Shader, brush: &Brush, size: [f64; 2], target_size: [f64; 2]) -> Uniforms {
    let Brush { aff, vars, opacity, .. } = brush;
    let mut u: Uniforms = [0.0; _];
    let fixed = [
        aff.linear(),
        f32s([aff.tx, aff.ty, size[0], size[1]]),
        f32s([target_size[0], target_size[1], size[0], size[1]]),
        f32s([vars.time, vars.t, vars.frame, vars.dur]),
        f32s([*opacity, 0.0, 0.0, 0.0]),
    ];
    let params = shader.params.values().map(|Param(parts)| {
        let mut slot = [0.0; 4];
        slot.iter_mut().zip(parts).for_each(|(x, part)| *x = part.value(vars) as f32);
        slot
    });
    u.as_chunks_mut::<4>().0.iter_mut().zip(fixed.into_iter().chain(params)).for_each(|(slot, x)| *slot = x);
    u
}

/// The part of a layer's box that a picture covers, and the part of the picture that shows.
fn fitted(fit: Fit, [w, h]: [f64; 2], [pw, ph]: [f64; 2]) -> ([f64; 4], [f32; 4]) {
    match fit {
        Fit::Fill => ([0.0, 0.0, w, h], WHOLE),
        Fit::Contain => {
            let scale = (w / pw).min(h / ph);
            let (fw, fh) = (pw * scale, ph * scale);
            ([(w - fw) / 2.0, (h - fh) / 2.0, fw, fh], WHOLE)
        }
        Fit::Cover => {
            let scale = (w / pw).max(h / ph);
            let (uw, uh) = (w / (pw * scale), h / (ph * scale));
            let (u, v) = ((1.0 - uw) / 2.0, (1.0 - uh) / 2.0);
            ([0.0, 0.0, w, h], f32s([u, v, u + uw, v + uh]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_effects_compile() {
        for name in ["vignette", "grain", "linear_gradient", "radial_gradient"] {
            let spec = format!(
                r#"{{"width": 64, "height": 64, "fps": 30, "duration": 1, "layers": [{{"type": "shader", "effect": "{name}"}}]}}"#
            );
            let c = crate::spec::parse(&spec, std::path::Path::new(".")).unwrap();
            let Kind::Shader(s) = &c.layers[0].kind else { panic!() };
            crate::gpu::check_wgsl(&shader_source(s), name).unwrap();
        }
    }

    #[test]
    fn affine_inverse_round_trips() {
        let a = Aff::translate(10.0, 20.0).then(Aff::rotate(30.0)).then(Aff::scale(2.0, 3.0));
        let i = a.inverse().unwrap();
        let id = a.then(i);
        assert!((id.a - 1.0).abs() < 1e-9 && id.b.abs() < 1e-9 && id.tx.abs() < 1e-9 && id.ty.abs() < 1e-9);
    }
}
