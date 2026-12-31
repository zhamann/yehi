use crate::anim::Color;
use crate::expr::Vars;
use crate::gpu::{Gpu, Inst, Op, READS_BACKDROP, SHADER_UNIFORM_SIZE, WHITE};
use crate::spec::{Audio, Blend, Comp, Fit, Kind, Layer, Param, Shader, ShaderSource, Text, TextBox};
use crate::text::{self, Atlas, Fonts, TextLayout};
use crate::video::{self, Decoder};
use anyhow::{Context, Result, anyhow, bail};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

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

enum Res {
    Image { tex: usize, w: f64, h: f64 },
    Video { tex: usize, w: f64, h: f64, dec: usize },
    Text { layout: TextLayout, fit: f64 },
    Shader { prog: usize },
    Isolated { target: usize, w: f64, h: f64 },
    None,
}

#[derive(Clone, Copy)]
struct Clip {
    inv: Aff,
    rect: [f64; 4],
}

#[derive(Clone, Copy)]
struct Ctx {
    aff: Aff,
    box_size: [f64; 2],
    opacity: f64,
    blend: Blend,
    clip: Option<Clip>,
    res: [f64; 2],
}

pub struct Frame {
    pub inst: Vec<Inst>,
    pub uniforms: Vec<u8>,
    pub ops: Vec<Op>,
}

pub struct Scene<'a> {
    pub comp: &'a Comp,
    pub gpu: Gpu,
    res: HashMap<usize, Res>,
    masks: HashMap<PathBuf, usize>,
    atlas: Atlas,
    pages: Vec<usize>,
    decoders: Vec<Decoder>,
    pub main: usize,
    /// Audio from video layers, placed on the composition's timeline.
    pub video_audio: Vec<Audio>,
    uni_stride: usize,
}

type Decoded = (u32, u32, Vec<Vec<u8>>);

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

fn target_needs_backdrop(layers: &[Layer]) -> bool {
    layers.iter().any(|l| match &l.kind {
        Kind::Shader(s) => reads_backdrop(s),
        Kind::Group { layers, isolate: false, .. } => target_needs_backdrop(layers),
        _ => false,
    })
}

fn count_shaders(layers: &[Layer]) -> usize {
    layers
        .iter()
        .map(|l| match &l.kind {
            Kind::Shader(_) => 1,
            Kind::Group { layers, .. } => count_shaders(layers),
            _ => 0,
        })
        .sum()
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

fn color(color: Option<&Color>, vars: &Vars) -> [f64; 4] {
    color.map_or([1.0; 4], |c| c.eval(vars))
}

fn const_size(v: Option<&crate::anim::Pair>, default: [f64; 2], what: &str) -> Result<[f64; 2]> {
    match v {
        None => Ok(default),
        Some(s) => s.as_constant().ok_or_else(|| anyhow!("{what}: `size` can't animate here")),
    }
}

impl<'a> Scene<'a> {
    pub fn load(comp: &'a Comp, mut gpu: Gpu) -> Result<Scene<'a>> {
        fn collect(layers: &[Layer], out: &mut Vec<PathBuf>) {
            for l in layers {
                if let Kind::Image(image) = &l.kind {
                    out.push(image.src.clone());
                }
                if let Some(m) = &l.common.mask {
                    out.push(m.src.clone());
                }
                if let Kind::Group { layers, .. } = &l.kind {
                    collect(layers, out);
                }
            }
        }
        let mut paths: Vec<PathBuf> = Vec::new();
        collect(&comp.layers, &mut paths);
        paths.sort();
        paths.dedup();
        let max = gpu.max_texture;
        let decoded: Vec<(PathBuf, Result<Decoded>)> = paths
            .into_par_iter()
            .map(|p| {
                let r = (|| {
                    let img = image::open(&p).with_context(|| format!("can't read image {}", p.display()))?;
                    let img = if img.width() > max || img.height() > max {
                        img.resize(max, max, image::imageops::FilterType::Lanczos3)
                    } else {
                        img
                    };
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    Ok((w, h, mips(w, h, premultiply(rgba.into_raw()))))
                })();
                (p, r)
            })
            .collect();
        let mut images = HashMap::new();
        for (p, r) in decoded {
            let (w, h, levels) = r?;
            let tex = gpu.texture_rgba8(w, h, &levels, &p.to_string_lossy());
            images.insert(p, (tex, w, h));
        }

        let n_shaders = count_shaders(&comp.layers);
        let uni_stride = (SHADER_UNIFORM_SIZE as usize).div_ceil(gpu.uni_align as usize) * gpu.uni_align as usize;
        gpu.ensure_uniform_capacity((n_shaders.max(1) * uni_stride) as u64);
        let main = gpu.target(comp.width, comp.height, target_needs_backdrop(&comp.layers))?;

        let mut scene = Scene {
            comp,
            gpu,
            res: HashMap::new(),
            masks: HashMap::new(),
            atlas: Atlas::new(),
            pages: vec![],
            decoders: vec![],
            main,
            video_audio: vec![],
            uni_stride,
        };
        let mut fonts = Fonts::new();
        let mut shaper = swash::shape::ShapeContext::new();
        let mut loader = Loader { images: &images, fonts: &mut fonts, shaper: &mut shaper };
        let whole = Window { offset: 0.0, from: 0.0, to: comp.duration };
        scene.load_layers(&comp.layers, [f64::from(comp.width), f64::from(comp.height)], main, whole, &mut loader)?;
        let pages = std::mem::take(&mut scene.atlas.pages);
        for p in &pages {
            let t = scene.gpu.texture_r8(text::PAGE, text::PAGE, p);
            scene.pages.push(t);
        }
        Ok(scene)
    }

    fn load_layers(
        &mut self,
        layers: &[Layer],
        parent: [f64; 2],
        target: usize,
        win: Window,
        ld: &mut Loader,
    ) -> Result<()> {
        for l in layers {
            self.load_layer(l, parent, target, win, ld).with_context(|| l.path.clone())?;
        }
        Ok(())
    }

    fn load_layer(&mut self, l: &Layer, parent: [f64; 2], target: usize, win: Window, ld: &mut Loader) -> Result<()> {
        let win = win.child(l);
        if let Some(m) = &l.common.mask {
            let (tex, _, _) = ld.images[&m.src];
            self.masks.insert(m.src.clone(), tex);
        }
        let res = match &l.kind {
            Kind::Image(image) => {
                let (tex, w, h) = ld.images[&image.src];
                Res::Image { tex, w: f64::from(w), h: f64::from(h) }
            }
            Kind::Video(v) => {
                let (src, trim, looped) = (&v.src, v.trim.unwrap_or(0.0), v.r#loop.unwrap_or(false));
                let volume = if v.muted.unwrap_or(false) { 0.0 } else { v.volume.unwrap_or(1.0) };
                let info = video::probe(src)?;
                let (w, h) = (info.width.min(self.gpu.max_texture), info.height.min(self.gpu.max_texture));
                let tex = self.gpu.texture_rgba8(w, h, &[vec![0; (w * h * 4) as usize]], "video");
                let dec = Decoder::new(src.clone(), trim, self.comp.fps, w, h, looped, &info);
                self.decoders.push(dec);
                let parent_clip_delay = (win.from - win.offset).max(0.0);
                let trim = trim + parent_clip_delay;
                let mut play = win.to - win.from;
                if !looped {
                    play = play.min(info.duration - trim);
                }
                if info.has_audio && volume > 0.0 && play > 0.0 {
                    self.video_audio.push(Audio {
                        src: src.clone(),
                        start: win.from,
                        trim,
                        duration: Some(play),
                        volume,
                        fade_in: 0.0,
                        fade_out: 0.0,
                        looped,
                    });
                }
                Res::Video { tex, w: f64::from(w), h: f64::from(h), dec: self.decoders.len() - 1 }
            }
            Kind::Text { font, text: t } => {
                let font_size = t.font_size.unwrap_or(48.0);
                let font = ld.fonts.load(font)?;
                let layout = text::layout(
                    ld.fonts,
                    &mut self.atlas,
                    ld.shaper,
                    font,
                    &t.content,
                    font_size as f32,
                    t.line_height.unwrap_or(1.2) as f32,
                    t.align.unwrap_or_default(),
                    t.oversample.unwrap_or(1.0) as f32,
                );
                let fit = match t.max_width {
                    None => 1.0,
                    Some(mw) => {
                        let track = t
                            .tracking
                            .as_ref()
                            .map_or(0.0, |a| a.value(&Vars { t: l.duration, dur: l.duration, ..Default::default() }));
                        let (w, _) = layout.box_size((track * font_size) as f32);
                        if f64::from(w) > mw { mw / f64::from(w) } else { 1.0 }
                    }
                };
                Res::Text { layout, fit }
            }
            Kind::Shader(s) => {
                let src = shader_source(s);
                let prog = self.gpu.shader_prog(&src, "shader", target)?;
                Res::Shader { prog }
            }
            Kind::Group { layers, size, isolate } => {
                let size = const_size(size.as_ref(), parent, "an isolated group")
                    .or_else(|e| if *isolate { Err(e) } else { Ok(parent) })?;
                if *isolate {
                    let (w, h) = (size[0].round().max(1.0) as u32, size[1].round().max(1.0) as u32);
                    let t = self.gpu.target(w, h, target_needs_backdrop(layers))?;
                    self.load_layers(layers, size, t, win, ld)?;
                    Res::Isolated { target: t, w: f64::from(w), h: f64::from(h) }
                } else {
                    self.load_layers(layers, size, target, win, ld)?;
                    Res::None
                }
            }
            Kind::Rect(_) | Kind::Ellipse(_) => Res::None,
        };
        self.res.insert(l.id, res);
        Ok(())
    }

    /// Everything the GPU needs to draw one frame. Video frames are uploaded here.
    pub fn frame(&mut self, frame: u32) -> Result<Frame> {
        let time = f64::from(frame) / self.comp.fps;
        let mut f = Frame { inst: Vec::with_capacity(256), uniforms: Vec::new(), ops: Vec::new() };
        let ctx = Ctx {
            aff: Aff::ID,
            box_size: [f64::from(self.comp.width), f64::from(self.comp.height)],
            opacity: 1.0,
            blend: Blend::Normal,
            clip: None,
            res: [f64::from(self.comp.width), f64::from(self.comp.height)],
        };
        let mut ops = Vec::new();
        let comp = self.comp;
        self.layers(&comp.layers, time, frame, &ctx, &mut f, &mut ops)?;
        f.ops = ops;
        Ok(f)
    }

    fn layers(
        &mut self,
        layers: &[Layer],
        t_parent: f64,
        frame: u32,
        ctx: &Ctx,
        f: &mut Frame,
        ops: &mut Vec<Op>,
    ) -> Result<()> {
        for l in layers {
            if t_parent < l.start || t_parent >= l.start + l.duration {
                continue;
            }
            self.layer(l, t_parent - l.start, frame, ctx, f, ops)?;
        }
        Ok(())
    }

    fn upload_video_frame(&mut self, decoder: usize, tex: usize, t: f64) -> Result<()> {
        let index = (t * self.comp.fps + 1e-6).floor() as i64;
        if let Some(pixels) = self.decoders[decoder].frame(index)? {
            self.gpu.write_rgba8(tex, &pixels);
        }
        Ok(())
    }

    fn text_glyphs(
        &self,
        layer: &Layer,
        res: &Res,
        text_track: f64,
        size: [f64; 2],
    ) -> (Option<Vec<text::GlyphQuad>>, [f64; 2], [f64; 2]) {
        let (Kind::Text { text: ts, .. }, Res::Text { layout, .. }) = (&layer.kind, res) else {
            return (None, [0.0, 0.0], size);
        };
        let (quads, _, _) = layout.quads(&self.atlas, text_track as f32);
        if ts.r#box == Some(TextBox::Ink) && !quads.is_empty() {
            let (origin, ink_size) = ink_bounds(&quads);
            return (Some(quads), origin, ink_size);
        }
        (Some(quads), [0.0, 0.0], size)
    }

    fn push_text(&self, ts: &Text, run: GlyphRun, quad: &Quad, vars: &Vars, out: &mut Frame, ops: &mut Vec<Op>) {
        let GlyphRun { quads, visible, ink_origin } = run;
        let (aff, opacity) = (quad.aff, quad.opacity);
        let col = color(ts.color.as_ref(), vars);
        let n = f64::from(visible);
        for g in quads {
            let a = self.atlas.glyphs[g.atlas];
            let page = self.pages[a.page as usize];
            let (gx, gy) = (f64::from(g.x) - ink_origin[0], f64::from(g.y) - ink_origin[1]);
            let (gw, gh) = (f64::from(g.w), f64::from(g.h));
            let mut gaff = Aff::translate(gx, gy);
            let mut gop = 1.0;
            if let Some(gl) = &ts.glyphs {
                let gv = Vars { i: f64::from(g.index), n, ..*vars };
                let off = gl.offset.as_ref().map_or([0.0, 0.0], |o| o.eval(&gv));
                let gs = gl.scale.as_ref().map_or([1.0, 1.0], |s| s.eval(&gv));
                let gr = gl.rotation.as_ref().map_or(0.0, |r| r.value(&gv));
                gop = gl.opacity.as_ref().map_or(1.0, |o| o.value(&gv)).clamp(0.0, 1.0);
                let (cx, cy) = (gx + gw / 2.0, gy + gh / 2.0);
                gaff = Aff::translate(cx + off[0], cy + off[1])
                    .then(Aff::rotate(gr))
                    .then(Aff::scale(gs[0], gs[1]))
                    .then(Aff::translate(-gw / 2.0, -gh / 2.0));
            }
            if gop <= 0.0 {
                continue;
            }
            let pw = text::PAGE as f32;
            let uv = [a.x as f32 / pw, a.y as f32 / pw, (a.x + a.w) as f32 / pw, (a.y + a.h) as f32 / pw];
            let o = (opacity * gop) as f32;
            let color = [
                col[0] as f32 * col[3] as f32 * o,
                col[1] as f32 * col[3] as f32 * o,
                col[2] as f32 * col[3] as f32 * o,
                col[3] as f32 * o,
            ];
            quad.push(out, ops, aff.then(gaff), [gw, gh], [gx, gy, gw, gh], uv, color, 1, 0.0, 0.0, page);
        }
    }

    fn layer(
        &mut self,
        layer: &Layer,
        t: f64,
        frame: u32,
        ctx: &Ctx,
        out: &mut Frame,
        ops: &mut Vec<Op>,
    ) -> Result<()> {
        let vars = Vars {
            t,
            time: f64::from(frame) / self.comp.fps,
            frame: f64::from(frame),
            dur: layer.duration,
            i: 0.0,
            n: 0.0,
        };
        let opacity = ctx.opacity * layer.common.opacity.as_ref().map_or(1.0, |a| a.value(&vars)).clamp(0.0, 1.0);
        if opacity <= 0.0 && !matches!(layer.kind, Kind::Shader(_)) {
            return Ok(());
        }
        let blend = layer.common.blend.unwrap_or(ctx.blend);
        let clip = layer_clip(layer, ctx, &vars);

        let res = self.res.get(&layer.id).ok_or_else(|| anyhow!("{}: not loaded", layer.path))?;
        let LayerBox { size, extra_scale, text_track } = layer_box(layer, res, &vars, ctx.box_size)?;

        let (glyph_quads, ink_origin, size) = self.text_glyphs(layer, res, text_track, size);

        let aff = ctx.aff.then(local_transform(layer, &vars, ctx.box_size, size, extra_scale));

        let reveal = layer.common.reveal.as_ref().map(|r| reveal_params(r, size, &aff, &vars));
        let mask = layer.common.mask.as_ref().map(|m| {
            let rect = m.rect.unwrap_or([0.0, 0.0, size[0], size[1]]);
            (self.masks[&m.src], m.mode.unwrap_or_default() as u32 as f32, rect)
        });
        let quad = Quad { aff, opacity, blend, clip, reveal, mask };

        match (&layer.kind, res) {
            (Kind::Image(image), Res::Image { tex, w, h }) => {
                let tint = color(image.tint.as_ref(), &vars);
                push_fitted(out, ops, &quad, *tex, image.fit.unwrap_or_default(), size, *w, *h, tint);
            }
            (Kind::Video(video), Res::Video { tex, w, h, dec }) => {
                let tint = color(video.tint.as_ref(), &vars);
                let (decoder, tex, width, height) = (*dec, *tex, *w, *h);
                self.upload_video_frame(decoder, tex, t)?;
                push_fitted(out, ops, &quad, tex, video.fit.unwrap_or_default(), size, width, height, tint);
            }
            (Kind::Text { text: ts, .. }, Res::Text { layout, .. }) => {
                let run = GlyphRun { quads: glyph_quads.unwrap(), visible: layout.visible, ink_origin };
                self.push_text(ts, run, &quad, &vars, out, ops);
            }
            (Kind::Rect(_) | Kind::Ellipse(_), _) => {
                let (shape, corner, fill) = match &layer.kind {
                    Kind::Rect(r) => (2, r.radius.as_ref().map_or(0.0, |r| r.value(&vars)), r.color.as_ref()),
                    Kind::Ellipse(e) => (3, 0.0, e.color.as_ref()),
                    _ => unreachable!(),
                };
                let color = premul(color(fill, &vars), opacity);
                let uv = [0.0, 0.0, 1.0, 1.0];
                quad.push(
                    out,
                    ops,
                    aff,
                    size,
                    [0.0, 0.0, size[0], size[1]],
                    uv,
                    color,
                    shape,
                    corner,
                    antialias_padding(&aff),
                    WHITE,
                );
            }
            (Kind::Shader(s), Res::Shader { prog }) => {
                let off = out.uniforms.len();
                out.uniforms.resize(off + self.uni_stride, 0);
                let u = shader_uniforms(&quad, size, ctx.res, &vars, &s.params);
                out.uniforms[off..off + SHADER_UNIFORM_SIZE as usize].copy_from_slice(bytemuck::cast_slice(&u));
                let flag = if reads_backdrop(s) { READS_BACKDROP } else { 0 };
                ops.push(Op::Shader { prog: *prog, blend, uoff: off as u32 | flag });
            }
            (Kind::Group { layers, .. }, Res::Isolated { target, w, h }) => {
                let (target, w, h) = (*target, *w, *h);
                let inner_ctx =
                    Ctx { aff: Aff::ID, box_size: [w, h], opacity: 1.0, blend: Blend::Normal, clip: None, res: [w, h] };
                let mut inner = Vec::new();
                self.layers(layers, t, frame, &inner_ctx, out, &mut inner)?;
                ops.push(Op::Isolate { target, ops: inner });
                let tex = self.gpu.targets[target].tex;
                let o = opacity as f32;
                quad.push(
                    out,
                    ops,
                    aff,
                    [w, h],
                    [0.0, 0.0, w, h],
                    [0.0, 0.0, 1.0, 1.0],
                    [o; 4],
                    0,
                    0.0,
                    antialias_padding(&aff),
                    tex,
                );
            }
            (Kind::Group { layers, .. }, _) => {
                let inner = Ctx { aff, box_size: size, opacity, blend, clip, res: ctx.res };
                self.layers(layers, t, frame, &inner, out, ops)?;
            }
            _ => bail!("{}: resource mismatch", layer.path),
        }
        Ok(())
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

struct Loader<'a> {
    images: &'a HashMap<PathBuf, (usize, u32, u32)>,
    fonts: &'a mut Fonts,
    shaper: &'a mut swash::shape::ShapeContext,
}

fn premul(c: [f64; 4], o: f64) -> [f32; 4] {
    let a = c[3] * o;
    [(c[0] * a) as f32, (c[1] * a) as f32, (c[2] * a) as f32, a as f32]
}

fn antialias_padding(aff: &Aff) -> f64 {
    1.0 / aff.det().abs().sqrt().max(1e-9)
}

struct Quad {
    aff: Aff,
    opacity: f64,
    blend: Blend,
    clip: Option<Clip>,
    reveal: Option<[f32; 4]>,
    mask: Option<(usize, f32, [f64; 4])>,
}

impl Quad {
    #[allow(clippy::too_many_arguments)]
    fn push(
        &self,
        f: &mut Frame,
        ops: &mut Vec<Op>,
        aff: Aff,
        size: [f64; 2],
        lbox: [f64; 4],
        uv: [f32; 4],
        color: [f32; 4],
        kind: u32,
        radius: f64,
        pad: f64,
        tex: usize,
    ) {
        let (clip_m, clip_t) = match &self.clip {
            Some(c) => (
                [c.inv.a as f32, c.inv.b as f32, c.inv.c as f32, c.inv.d as f32],
                [
                    (c.inv.tx - c.rect[0]) as f32,
                    (c.inv.ty - c.rect[1]) as f32,
                    c.rect[2].max(0.0) as f32,
                    c.rect[3].max(0.0) as f32,
                ],
            ),
            None => ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, -1.0, -1.0]),
        };
        let (mask_tex, mode, mrect) = match &self.mask {
            Some((t, m, r)) => (*t, *m, [r[0] as f32, r[1] as f32, r[2] as f32, r[3] as f32]),
            None => (WHITE, 0.0, [0.0, 0.0, 1.0, 1.0]),
        };
        let inst = Inst {
            m: [aff.a as f32, aff.b as f32, aff.c as f32, aff.d as f32],
            t_size: [aff.tx as f32, aff.ty as f32, size[0] as f32, size[1] as f32],
            uv,
            color,
            clip_m,
            clip_t,
            lbox: [lbox[0] as f32, lbox[1] as f32, lbox[2] as f32, lbox[3] as f32],
            reveal: self.reveal.unwrap_or([1.0, 0.0, 0.0, -1.0]),
            mask_r: mrect,
            params: [kind as f32, radius as f32, mode, pad as f32],
        };
        let idx = f.inst.len() as u32;
        f.inst.push(inst);
        if let Some(Op::Draw { blend, tex: t, mask, first, count }) = ops.last_mut()
            && *blend == self.blend
            && *t == tex
            && *mask == mask_tex
            && *first + *count == idx
        {
            *count += 1;
            return;
        }
        ops.push(Op::Draw { blend: self.blend, tex, mask: mask_tex, first: idx, count: 1 });
    }
}

fn local_transform(layer: &Layer, vars: &Vars, parent: [f64; 2], size: [f64; 2], extra_scale: f64) -> Aff {
    let anchor = layer.common.anchor.as_ref().map_or([0.5, 0.5], |a| a.eval(vars));
    let pos = layer.common.position.as_ref().map_or([parent[0] / 2.0, parent[1] / 2.0], |p| p.eval(vars));
    let sc = layer.common.scale.as_ref().map_or([1.0, 1.0], |s| s.eval(vars));
    let rot = layer.common.rotation.as_ref().map_or(0.0, |r| r.value(vars));
    Aff::translate(pos[0], pos[1])
        .then(Aff::rotate(rot))
        .then(Aff::scale(sc[0] * extra_scale, sc[1] * extra_scale))
        .then(Aff::translate(-anchor[0] * size[0], -anchor[1] * size[1]))
}

fn layer_clip(layer: &Layer, ctx: &Ctx, vars: &Vars) -> Option<Clip> {
    match &layer.common.clip {
        Some(c) => ctx
            .aff
            .inverse()
            .map(|inv| Clip { inv, rect: [c[0].value(vars), c[1].value(vars), c[2].value(vars), c[3].value(vars)] }),
        None => ctx.clip,
    }
}

struct LayerBox {
    size: [f64; 2],
    extra_scale: f64,
    text_track: f64,
}

fn layer_box(layer: &Layer, res: &Res, vars: &Vars, parent: [f64; 2]) -> Result<LayerBox> {
    let mut extra_scale = 1.0;
    let mut text_track = 0.0;
    let size: [f64; 2] = match (&layer.kind, res) {
        (Kind::Image(image), Res::Image { w, h, .. }) => image.size.as_ref().map_or([*w, *h], |s| s.eval(vars)),
        (Kind::Video(video), Res::Video { w, h, .. }) => video.size.as_ref().map_or([*w, *h], |s| s.eval(vars)),
        (Kind::Text { text: ts, .. }, Res::Text { layout, fit }) => {
            extra_scale = *fit;
            text_track = ts.tracking.as_ref().map_or(0.0, |a| a.value(vars)) * ts.font_size.unwrap_or(48.0);
            let (bw, bh) = layout.box_size(text_track as f32);
            [f64::from(bw), f64::from(bh)]
        }
        (Kind::Rect(r), _) => r.size.eval(vars),
        (Kind::Ellipse(e), _) => e.size.eval(vars),
        (Kind::Shader(s), _) => s.size.as_ref().map_or(parent, |s| s.eval(vars)),
        (Kind::Group { .. }, Res::Isolated { w, h, .. }) => [*w, *h],
        (Kind::Group { size, .. }, _) => size.as_ref().map_or(parent, |s| s.eval(vars)),
        _ => bail!("{}: resource mismatch", layer.path),
    };
    Ok(LayerBox { size, extra_scale, text_track })
}

fn ink_bounds(quads: &[text::GlyphQuad]) -> ([f64; 2], [f64; 2]) {
    let x0 = quads.iter().map(|g| g.x).fold(f32::MAX, f32::min);
    let y0 = quads.iter().map(|g| g.y).fold(f32::MAX, f32::min);
    let x1 = quads.iter().map(|g| g.x + g.w).fold(f32::MIN, f32::max);
    let y1 = quads.iter().map(|g| g.y + g.h).fold(f32::MIN, f32::max);
    ([f64::from(x0), f64::from(y0)], [f64::from(x1 - x0), f64::from(y1 - y0)])
}

fn reveal_params(reveal: &crate::spec::Reveal, size: [f64; 2], aff: &Aff, vars: &Vars) -> [f32; 4] {
    let (sin, cos) = reveal.angle.unwrap_or(0.0).to_radians().sin_cos();
    let proj = [0.0, size[0] * cos, size[1] * sin, size[0] * cos + size[1] * sin];
    let pmin = proj.iter().copied().fold(f64::MAX, f64::min);
    let pmax = proj.iter().copied().fold(f64::MIN, f64::max);
    let pixel = 1.0 / aff.det().abs().sqrt().max(1e-9);
    let soft = reveal.softness.unwrap_or(0.0).max(pixel);
    let progress = reveal.progress.value(vars).clamp(0.0, 1.0);
    [cos as f32, sin as f32, (pmin + progress * (pmax - pmin + soft)) as f32, soft as f32]
}

struct GlyphRun {
    quads: Vec<text::GlyphQuad>,
    visible: u32,
    ink_origin: [f64; 2],
}

fn shader_uniforms(
    quad: &Quad,
    size: [f64; 2],
    res: [f64; 2],
    vars: &Vars,
    params: &BTreeMap<String, Param>,
) -> [f32; (SHADER_UNIFORM_SIZE / 4) as usize] {
    let aff = quad.aff;
    let mut u = [0f32; (SHADER_UNIFORM_SIZE / 4) as usize];
    u[..8].copy_from_slice(&[
        aff.a as f32,
        aff.b as f32,
        aff.c as f32,
        aff.d as f32,
        aff.tx as f32,
        aff.ty as f32,
        size[0] as f32,
        size[1] as f32,
    ]);
    u[8..20].copy_from_slice(&[
        res[0] as f32,
        res[1] as f32,
        size[0] as f32,
        size[1] as f32,
        vars.time as f32,
        vars.t as f32,
        vars.frame as f32,
        vars.dur as f32,
        quad.opacity as f32,
        0.0,
        0.0,
        0.0,
    ]);
    for (slot, Param(parts)) in u[20..].as_chunks_mut::<4>().0.iter_mut().zip(params.values()) {
        for (x, part) in slot.iter_mut().zip(parts) {
            *x = part.value(vars) as f32;
        }
    }
    u
}

#[allow(clippy::too_many_arguments)]
fn push_fitted(
    frame: &mut Frame,
    ops: &mut Vec<Op>,
    quad: &Quad,
    tex: usize,
    fit: Fit,
    size: [f64; 2],
    iw: f64,
    ih: f64,
    tint: [f64; 4],
) {
    let color = premul(tint, quad.opacity);
    let (qx, qy, qw, qh, uv) = match fit {
        Fit::Fill => (0.0, 0.0, size[0], size[1], [0.0, 0.0, 1.0, 1.0]),
        Fit::Contain => {
            let scale = (size[0] / iw).min(size[1] / ih);
            let (width, height) = (iw * scale, ih * scale);
            ((size[0] - width) / 2.0, (size[1] - height) / 2.0, width, height, [0.0, 0.0, 1.0, 1.0])
        }
        Fit::Cover => {
            let scale = (size[0] / iw).max(size[1] / ih);
            let (uw, uh) = (size[0] / (iw * scale), size[1] / (ih * scale));
            let (u0, v0) = ((1.0 - uw) / 2.0, (1.0 - uh) / 2.0);
            (0.0, 0.0, size[0], size[1], [u0 as f32, v0 as f32, (u0 + uw) as f32, (v0 + uh) as f32])
        }
    };
    let aff = quad.aff.then(Aff::translate(qx, qy));
    quad.push(frame, ops, aff, [qw, qh], [qx, qy, qw, qh], uv, color, 0, 0.0, antialias_padding(&aff), tex);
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
