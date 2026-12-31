use crate::spec::{Align, FontRef, FontStyle, Text};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use swash::scale::{Render, ScaleContext, Source, image::Content};
use swash::shape::ShapeContext;
use swash::zeno::Format;

pub const PAGE: u32 = 2048;
const PAD: u32 = 1;

/// Shapes text and packs its glyphs into atlas pages.
#[derive(Default)]
pub struct Typesetter {
    fonts: Fonts,
    shaper: ShapeContext,
    atlas: Atlas,
}

/// A font file's bytes, and which of its fonts to use.
type FontData = (Vec<u8>, usize);

#[derive(Default)]
struct Fonts {
    installed: Option<fontdb::Database>,
    loaded: HashMap<FontRef, usize>,
    data: Vec<FontData>,
}

/// A glyph's place in the atlas.
#[derive(Clone, Copy)]
pub struct AtlasGlyph {
    pub page: usize,
    /// Position and size in the page, in texels.
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// Offset from the pen position on the baseline to the bitmap's top-left, in output pixels.
    left: f32,
    top: f32,
    /// Output pixels per texel (1 / oversample).
    scale: f32,
}

#[derive(Default)]
struct Atlas {
    pages: Vec<Vec<u8>>,
    glyphs: HashMap<(usize, u32, u16), Option<AtlasGlyph>>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
    scaler: ScaleContext,
}

struct PlacedGlyph {
    glyph: AtlasGlyph,
    /// Pen position (without tracking) and baseline offset, in output pixels.
    x: f32,
    y: f32,
    /// Index of the character cluster within its line; tracking adds after each.
    cluster: u32,
}

struct Line {
    glyphs: Vec<PlacedGlyph>,
    advance: f32,
    clusters: u32,
}

impl Line {
    fn width(&self, tracking: f32) -> f32 {
        self.advance + tracking * self.clusters.saturating_sub(1) as f32
    }
}

pub struct TextLayout {
    lines: Vec<Line>,
    ascent: f32,
    descent: f32,
    line_pitch: f32,
    align: Align,
}

/// A glyph for one frame, in the text layer's local coordinates.
pub struct GlyphQuad {
    pub glyph: AtlasGlyph,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Fonts {
    fn load(&mut self, font: &FontRef) -> Result<usize> {
        if let Some(&id) = self.loaded.get(font) {
            return Ok(id);
        }
        let (bytes, index) = match font {
            FontRef::File(path) => {
                (std::fs::read(path).with_context(|| format!("can't read font {}", path.display()))?, 0)
            }
            FontRef::Family { name, weight, style } => self.installed(name, *weight, *style)?,
        };
        if swash::FontRef::from_index(&bytes, index).is_none() {
            bail!("{font:?} isn't a font swash can read");
        }
        self.data.push((bytes, index));
        self.loaded.insert(font.clone(), self.data.len() - 1);
        Ok(self.data.len() - 1)
    }

    fn installed(&mut self, name: &str, weight: u16, style: FontStyle) -> Result<FontData> {
        let fonts = self.installed.get_or_insert_with(|| {
            let mut fonts = fontdb::Database::new();
            fonts.load_system_fonts();
            fonts
        });
        let query = fontdb::Query {
            families: &[fontdb::Family::Name(name)],
            weight: fontdb::Weight(weight),
            style: match style {
                FontStyle::Normal => fontdb::Style::Normal,
                FontStyle::Italic => fontdb::Style::Italic,
            },
            stretch: fontdb::Stretch::Normal,
        };
        let id = fonts
            .query(&query)
            .with_context(|| format!("font family `{name}` isn't installed; give a .ttf/.otf path instead"))?;
        fonts
            .with_face_data(id, |data, index| (data.to_vec(), index as usize))
            .with_context(|| format!("can't load font family `{name}`"))
    }

    fn get(&self, id: usize) -> Result<swash::FontRef<'_>> {
        let (data, index) = &self.data[id];
        swash::FontRef::from_index(data, *index).context("a loaded font can't be read")
    }
}

impl Atlas {
    /// The glyph's place in the atlas, or None when it has no pixels, like a space.
    fn glyph(&mut self, font: (usize, swash::FontRef), size: f32, oversample: f32, id: u16) -> Option<AtlasGlyph> {
        let key = (font.0, (size * oversample).to_bits(), id);
        if let Some(&glyph) = self.glyphs.get(&key) {
            return glyph;
        }
        let glyph = self.rasterize(font.1, size * oversample, id).map(|glyph| {
            let scale = 1.0 / oversample;
            AtlasGlyph { left: glyph.left * scale, top: glyph.top * scale, scale, ..glyph }
        });
        self.glyphs.insert(key, glyph);
        glyph
    }

    fn rasterize(&mut self, font: swash::FontRef, size: f32, id: u16) -> Option<AtlasGlyph> {
        let mut scaler = self.scaler.builder(font).size(size).hint(false).build();
        let sources =
            [Source::ColorOutline(0), Source::ColorBitmap(swash::scale::StrikeWith::BestFit), Source::Outline];
        let image = Render::new(&sources).format(Format::Alpha).render(&mut scaler, id)?;
        let alpha: Vec<u8> = match image.content {
            Content::Mask => image.data,
            Content::Color => image.data.chunks(4).map(|p| p[3]).collect(),
            Content::SubpixelMask => image.data.chunks(4).map(|p| p[1]).collect(),
        };
        let (width, height) = (image.placement.width, image.placement.height);
        let (w, h) = (width + 2 * PAD, height + 2 * PAD);
        if width == 0 || height == 0 || w > PAGE || h > PAGE {
            return None;
        }
        let (page, x, y) = self.reserve(w, h);
        for (row, pixels) in alpha.chunks_exact(width as usize).enumerate() {
            let start = (y + PAD) as usize * PAGE as usize + row * PAGE as usize + (x + PAD) as usize;
            self.pages[page][start..start + pixels.len()].copy_from_slice(pixels);
        }
        let left = image.placement.left as f32 - PAD as f32;
        let top = image.placement.top as f32 + PAD as f32;
        Some(AtlasGlyph { page, x, y, w, h, left, top, scale: 1.0 })
    }

    /// Room for a glyph on the current shelf, or on a new shelf or page when it's full.
    fn reserve(&mut self, w: u32, h: u32) -> (usize, u32, u32) {
        if self.shelf_x + w > PAGE {
            (self.shelf_x, self.shelf_y, self.shelf_h) = (0, self.shelf_y + self.shelf_h, 0);
        }
        if self.pages.is_empty() || self.shelf_y + h > PAGE {
            self.pages.push(vec![0; (PAGE * PAGE) as usize]);
            (self.shelf_x, self.shelf_y, self.shelf_h) = (0, 0, 0);
        }
        let x = self.shelf_x;
        self.shelf_x += w;
        self.shelf_h = self.shelf_h.max(h);
        (self.pages.len() - 1, x, self.shelf_y)
    }
}

impl Typesetter {
    pub fn layout(&mut self, font: &FontRef, text: &Text) -> Result<TextLayout> {
        let id = self.fonts.load(font)?;
        let font = self.fonts.get(id)?;
        let size = text.font_size() as f32;
        let oversample = text.oversample.unwrap_or(1.0) as f32;
        let mut lines = Vec::new();
        for line in text.content.split('\n') {
            let mut shaping = self.shaper.builder(font).size(size).build();
            shaping.add_str(line);
            let (mut glyphs, mut advance, mut clusters) = (Vec::new(), 0.0, 0);
            shaping.shape_with(|cluster| {
                for g in cluster.glyphs {
                    if let Some(glyph) = self.atlas.glyph((id, font), size, oversample, g.id) {
                        glyphs.push(PlacedGlyph { glyph, x: advance + g.x, y: -g.y, cluster: clusters });
                    }
                    advance += g.advance;
                }
                clusters += 1;
            });
            lines.push(Line { glyphs, advance, clusters });
        }
        let metrics = font.metrics(&[]).scale(size);
        Ok(TextLayout {
            lines,
            ascent: metrics.ascent,
            descent: metrics.descent,
            line_pitch: size * text.line_height.unwrap_or(1.2) as f32,
            align: text.align.unwrap_or_default(),
        })
    }

    /// The atlas pages, one byte of coverage per pixel.
    pub fn into_pages(self) -> Vec<Vec<u8>> {
        self.atlas.pages
    }
}

impl TextLayout {
    fn width(&self, tracking: f32) -> f32 {
        self.lines.iter().map(|line| line.width(tracking)).fold(0.0, f32::max)
    }

    /// The layout box (width, height) at a tracking in pixels.
    pub fn box_size(&self, tracking: f32) -> [f64; 2] {
        let height = self.ascent + self.descent + self.line_pitch * self.lines.len().saturating_sub(1) as f32;
        [self.width(tracking).into(), height.into()]
    }

    /// Every visible glyph at a tracking in pixels, in layout-box coordinates.
    pub fn quads(&self, tracking: f32) -> Vec<GlyphQuad> {
        let width = self.width(tracking);
        let line = |(i, line): (usize, &Line)| {
            let slack = width - line.width(tracking);
            let start = match self.align {
                Align::Left => 0.0,
                Align::Center => slack / 2.0,
                Align::Right => slack,
            };
            let baseline = self.ascent + self.line_pitch * i as f32;
            let quad = |g: &PlacedGlyph| GlyphQuad {
                glyph: g.glyph,
                x: start + g.x + tracking * g.cluster as f32 + g.glyph.left,
                y: baseline + g.y - g.glyph.top,
                w: g.glyph.w as f32 * g.glyph.scale,
                h: g.glyph.h as f32 * g.glyph.scale,
            };
            line.glyphs.iter().map(quad).collect::<Vec<_>>()
        };
        self.lines.iter().enumerate().flat_map(line).collect()
    }
}
