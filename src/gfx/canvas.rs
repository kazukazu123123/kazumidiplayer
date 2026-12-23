//! Records the drawing of one frame.

use std::ops::{Deref, DerefMut, Range};

use super::{Color, Filter, Gfx, Image, Rect, Texture, Vec2, View, font};

/// Segments of a full circle, and of each rounded corner.
const CIRCLE_SEGMENTS: usize = 36;
const CORNER_SEGMENTS: usize = 16;

/// Where a pass draws to.
#[derive(Clone)]
pub enum Target {
    /// The window. Multisampled, unlike textures.
    Screen,
    Texture(Texture),
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Vertex {
    /// Normalized device coordinates.
    pub position: [f32; 2],
    pub uv: [f32; 2],
    pub color: [u8; 4],
}

/// Uniforms of one effect draw. What the values mean is up to the shader.
#[repr(C, align(256))]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Params {
    pub values: [f32; 8],
    /// Uniform offsets must be multiples of 256.
    pub _pad: [f32; 56],
}

/// What a command draws its triangles with.
#[derive(Clone)]
pub(super) enum Effect {
    /// Texture times vertex color.
    Sprite,
    /// Piano keys, lit up by the 128x1 `hits` texture.
    Keyboard { hits: Texture },
    /// The index points into [`Canvas::params`].
    Bend { params: u32 },
    Blur { params: u32 },
}

impl Effect {
    /// Only plain sprites batch; effects are drawn a few times per frame.
    fn batches_with(&self, other: &Self) -> bool {
        matches!((self, other), (Self::Sprite, Self::Sprite))
    }
}

/// A clip rectangle in whole target pixels.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Clip {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl Clip {
    fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }
}

pub(super) struct Command {
    pub effect: Effect,
    pub texture: Texture,
    pub filter: Filter,
    pub clip: Clip,
    pub indices: Range<u32>,
}

pub(super) enum Step {
    Pass {
        target: Target,
        clear: Option<Color>,
        commands: Vec<Command>,
    },
    GenerateMipmaps(Texture),
}

/// Values of the pitch-bend warp, see `bend` in `shaders.wgsl`.
pub struct Bend {
    /// Pitch bend position, -1 to 1.
    pub amount: f32,
    /// Pitch bend range in semitones.
    pub range: f32,
    /// Slope at the window's edges at full bend with a 12 semitone range.
    pub max_degrees: f32,
    /// Size of the window inside the texture, without its padding.
    pub window_size: Vec2,
    /// Higher keeps more of the middle flat.
    pub curve_power: f32,
    /// Empty rows above and below the window in the texture.
    pub padding: f32,
}

/// Records passes and shapes for [`Renderer::render`](super::Renderer::render).
///
/// Everything drawn goes to the pass opened last. Shapes are painted in call
/// order. [`Canvas::clip`] and [`Canvas::view`] return a guard to draw
/// through; the previous state comes back when it is dropped.
pub struct Canvas {
    gfx: Gfx,
    font: Texture,
    screen_size: (u32, u32),

    pub(super) vertices: Vec<Vertex>,
    pub(super) indices: Vec<u32>,
    pub(super) params: Vec<Params>,
    pub(super) steps: Vec<Step>,

    target_size: (u32, u32),
    clip: Clip,
    view: View,
}

impl Canvas {
    pub(super) fn new(gfx: Gfx) -> Self {
        let font = gfx.texture_from_image(&Image {
            width: font::ATLAS_SIZE,
            height: font::ATLAS_SIZE,
            pixels: font::atlas_pixels(),
        });
        Self {
            gfx,
            font,
            screen_size: (0, 0),
            vertices: Vec::new(),
            indices: Vec::new(),
            params: Vec::new(),
            steps: Vec::new(),
            target_size: (0, 0),
            clip: Clip {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            },
            view: View::IDENTITY,
        }
    }

    pub fn gfx(&self) -> &Gfx {
        &self.gfx
    }

    /// Forget the last frame and start recording one for a screen this big.
    pub(super) fn reset(&mut self, screen_size: (u32, u32)) {
        self.vertices.clear();
        self.indices.clear();
        self.params.clear();
        self.steps.clear();
        self.screen_size = screen_size;
        self.target_size = (0, 0);
    }

    /// Direct everything that follows to `target`, optionally clearing it.
    /// The screen can only be drawn to in a single pass per frame.
    pub fn begin_pass(&mut self, target: Target, clear: Option<Color>) {
        self.target_size = match &target {
            Target::Screen => self.screen_size,
            Target::Texture(texture) => (texture.width(), texture.height()),
        };
        self.clip = Clip {
            x0: 0,
            y0: 0,
            x1: self.target_size.0,
            y1: self.target_size.1,
        };
        self.view = View::IDENTITY;
        self.steps.push(Step::Pass {
            target,
            clear,
            commands: Vec::new(),
        });
    }

    /// Rebuild the mip chain of `texture` from what was drawn into it so far.
    /// Goes between passes.
    pub fn generate_mipmaps(&mut self, texture: &Texture) {
        self.steps.push(Step::GenerateMipmaps(texture.clone()));
    }

    /// Limit drawing to `rect`, on top of the limits already in place. The
    /// edges snap to whole pixels.
    pub fn clip(&mut self, rect: Rect) -> Scope<'_> {
        let scope = Scope::new(self);
        let min = scope.canvas.view.to_target(Vec2::new(rect.x, rect.y));
        let max = scope
            .canvas
            .view
            .to_target(Vec2::new(rect.x + rect.width, rect.y + rect.height));
        let (x, y) = (min.x as i32, min.y as i32);
        let (width, height) = ((max.x - min.x) as i32, (max.y - min.y) as i32);
        let outer = scope.canvas.clip;
        scope.canvas.clip = Clip {
            x0: outer.x0.max(x.max(0) as u32),
            y0: outer.y0.max(y.max(0) as u32),
            x1: outer.x1.min((x + width).max(0) as u32),
            y1: outer.y1.min((y + height).max(0) as u32),
        };
        scope
    }

    /// Draw in the local coordinates of `view`. Replaces the current view.
    pub fn view(&mut self, view: View) -> Scope<'_> {
        let scope = Scope::new(self);
        scope.canvas.view = view;
        scope
    }

    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.sprite_quad(solid_corners(rect), color);
    }

    /// Fill a rectangle given in whole pixels.
    pub fn fill_px(&mut self, x: i32, y: i32, width: i32, height: i32, color: Color) {
        self.fill_rect(
            Rect::new(x as f32, y as f32, width as f32, height as f32),
            color,
        );
    }

    /// Outline `rect` on its inside.
    pub fn stroke_rect(&mut self, rect: Rect, thickness: f32, color: Color) {
        let t = if thickness > rect.width || thickness > rect.height {
            rect.width.min(rect.height) / 2.0
        } else {
            thickness
        };
        let Rect {
            x,
            y,
            width,
            height,
        } = rect;
        // The sides stop short of the corners, so no pixel is blended twice.
        self.fill_rect(Rect::new(x, y, width, t), color);
        self.fill_rect(Rect::new(x, y + height - t, width, t), color);
        self.fill_rect(Rect::new(x, y + t, t, height - t * 2.0), color);
        self.fill_rect(Rect::new(x + width - t, y + t, t, height - t * 2.0), color);
    }

    /// Fill a rectangle with fully round short sides.
    pub fn fill_pill(&mut self, rect: Rect, color: Color) {
        let radius = rect.width.min(rect.height) / 2.0;
        let centers = [
            (rect.x + rect.width - radius, rect.y + rect.height - radius),
            (rect.x + radius, rect.y + rect.height - radius),
            (rect.x + radius, rect.y + radius),
            (rect.x + rect.width - radius, rect.y + radius),
        ];
        let outline = centers.iter().enumerate().flat_map(|(corner, &(x, y))| {
            (0..=CORNER_SEGMENTS).map(move |i| {
                let quarter = corner as f32 + i as f32 / CORNER_SEGMENTS as f32;
                let (sin, cos) = (quarter * std::f32::consts::FRAC_PI_2).sin_cos();
                Vec2::new(x + cos * radius, y + sin * radius)
            })
        });
        self.fill_convex(outline, color);
    }

    pub fn fill_circle(&mut self, center: Vec2, radius: f32, color: Color) {
        let outline = (0..CIRCLE_SEGMENTS).map(|i| {
            let angle = i as f32 / CIRCLE_SEGMENTS as f32 * std::f32::consts::TAU;
            let (sin, cos) = angle.sin_cos();
            Vec2::new(center.x + cos * radius, center.y + sin * radius)
        });
        self.fill_convex(outline, color);
    }

    /// A one pixel wide line that includes both end pixels.
    #[cfg_attr(not(debug_assertions), allow(dead_code))] // Only the ViSQOL graph has lines.
    pub fn line_px(&mut self, from: (i32, i32), to: (i32, i32), color: Color) {
        let from = Vec2::new(from.0 as f32 + 0.5, from.1 as f32 + 0.5);
        let to = Vec2::new(to.0 as f32 + 0.5, to.1 as f32 + 0.5);
        let delta = to - from;
        let length = delta.x.hypot(delta.y);
        let along = if length > 0.0 {
            delta * (0.5 / length)
        } else {
            Vec2::new(0.5, 0.0)
        };
        let across = Vec2::new(-along.y, along.x);
        let (from, to) = (from - along, to + along);
        self.fill_convex(
            [from - across, to - across, to + across, from + across].into_iter(),
            color,
        );
    }

    /// Text at a whole pixel position, for UI labels. Letter spacing follows
    /// the size. See [`label_width`](super::label_width) to measure it.
    pub fn label(&mut self, text: &str, x: i32, y: i32, size: i32, color: Color) {
        let (size, spacing) = font::label_layout(size);
        self.text(text, Vec2::new(x as f32, y as f32), size, spacing, color);
    }

    /// Text at any position and size. See [`text_width`](super::text_width).
    pub fn text(&mut self, text: &str, pos: Vec2, size: f32, spacing: f32, color: Color) {
        font::layout(text, pos, size, spacing, |target, uv| {
            self.sprite_quad(corners(target, uv), color);
        });
    }

    /// Draw a texture one to one with its top left corner at `pos`.
    pub fn texture(&mut self, texture: &Texture, pos: Vec2) {
        let target = Rect::new(
            pos.x,
            pos.y,
            texture.width() as f32,
            texture.height() as f32,
        );
        let quad = corners(target, FULL_UV);
        self.quad(Effect::Sprite, texture, Filter::Nearest, quad, Color::WHITE);
    }

    /// Stretch the `source` part of a texture (in texels) over `target`.
    pub fn texture_part(&mut self, texture: &Texture, source: Rect, target: Rect) {
        let (width, height) = (texture.width() as f32, texture.height() as f32);
        let uv = Rect::new(
            source.x / width,
            source.y / height,
            source.width / width,
            source.height / height,
        );
        let quad = corners(target, uv);
        self.quad(Effect::Sprite, texture, Filter::Nearest, quad, Color::WHITE);
    }

    /// A quad with free corners, given as (texture coordinate, position)
    /// in order around the shape.
    pub fn textured_quad(
        &mut self,
        texture: &Texture,
        filter: Filter,
        quad: [(Vec2, Vec2); 4],
        tint: Color,
    ) {
        self.quad(Effect::Sprite, texture, filter, quad, tint);
    }

    /// Shade the piano keys mapped out by `layout` over `target`. `hits` is a
    /// 128x1 texture with the color of every sounding key.
    pub fn keyboard(&mut self, layout: &Texture, hits: &Texture, target: Rect) {
        let effect = Effect::Keyboard { hits: hits.clone() };
        let quad = corners(target, FULL_UV);
        self.quad(effect, layout, Filter::Nearest, quad, Color::WHITE);
    }

    /// Like [`Canvas::texture`], bent by the pitch wheel.
    pub fn bent_texture(&mut self, texture: &Texture, pos: Vec2, bend: &Bend) {
        let (width, height) = (texture.width() as f32, texture.height() as f32);
        let padding = bend.padding / height;
        let params = self.push_params([
            bend.amount,
            bend.range,
            bend.max_degrees,
            bend.curve_power,
            bend.window_size.x,
            bend.window_size.y,
            padding,
            1.0 - padding,
        ]);
        let quad = corners(Rect::new(pos.x, pos.y, width, height), FULL_UV);
        let effect = Effect::Bend { params };
        self.quad(effect, texture, Filter::Nearest, quad, Color::WHITE);
    }

    /// Copy `texture` over the current target, blurring `region` along one
    /// axis. A full blur takes one pass per axis.
    pub fn blur(&mut self, texture: &Texture, region: Rect, radius: f32, direction: Vec2) {
        let (width, height) = (texture.width() as f32, texture.height() as f32);
        let params = self.push_params([
            region.x / width,
            region.y / height,
            (region.x + region.width) / width,
            (region.y + region.height) / height,
            direction.x / width,
            direction.y / height,
            radius,
            0.0,
        ]);
        let quad = corners(Rect::new(0.0, 0.0, width, height), FULL_UV);
        let effect = Effect::Blur { params };
        self.quad(effect, texture, Filter::Linear, quad, Color::WHITE);
    }

    fn push_params(&mut self, values: [f32; 8]) -> u32 {
        self.params.push(Params {
            values,
            _pad: [0.0; 56],
        });
        self.params.len() as u32 - 1
    }

    fn sprite_quad(&mut self, quad: [(Vec2, Vec2); 4], color: Color) {
        let font = self.font.clone();
        self.quad(Effect::Sprite, &font, Filter::Nearest, quad, color);
    }

    fn quad(
        &mut self,
        effect: Effect,
        texture: &Texture,
        filter: Filter,
        quad: [(Vec2, Vec2); 4],
        color: Color,
    ) {
        if self.clip.is_empty() {
            return;
        }
        let base = self.vertices.len() as u32;
        for (uv, pos) in quad {
            self.push_vertex(uv, pos, color);
        }
        let first = self.indices.len() as u32;
        self.indices
            .extend([0, 1, 2, 0, 2, 3].map(|corner| base + corner));
        self.push_command(effect, texture, filter, first);
    }

    /// Fill a convex shape given by its outline.
    fn fill_convex(&mut self, outline: impl Iterator<Item = Vec2>, color: Color) {
        if self.clip.is_empty() {
            return;
        }
        let base = self.vertices.len() as u32;
        for pos in outline {
            self.push_vertex(font::WHITE_TEXEL, pos, color);
        }
        let count = self.vertices.len() as u32 - base;
        let first = self.indices.len() as u32;
        for i in 2..count {
            self.indices.extend([base, base + i - 1, base + i]);
        }
        let font = self.font.clone();
        self.push_command(Effect::Sprite, &font, Filter::Nearest, first);
    }

    fn push_vertex(&mut self, uv: Vec2, pos: Vec2, color: Color) {
        let pos = self.view.to_target(pos);
        self.vertices.push(Vertex {
            position: [
                pos.x / self.target_size.0 as f32 * 2.0 - 1.0,
                1.0 - pos.y / self.target_size.1 as f32 * 2.0,
            ],
            uv: [uv.x, uv.y],
            color: color.to_array(),
        });
    }

    /// Draw the indices from `first` on, joining the last command if possible.
    fn push_command(&mut self, effect: Effect, texture: &Texture, filter: Filter, first: u32) {
        let end = self.indices.len() as u32;
        let Some(Step::Pass { commands, .. }) = self.steps.last_mut() else {
            debug_assert!(false, "drawing outside of a pass");
            return;
        };
        if let Some(last) = commands.last_mut()
            && last.effect.batches_with(&effect)
            && last.texture.is_same(texture)
            && last.filter == filter
            && last.clip == self.clip
        {
            last.indices.end = end;
            return;
        }
        commands.push(Command {
            effect,
            texture: texture.clone(),
            filter,
            clip: self.clip,
            indices: first..end,
        });
    }
}

const FULL_UV: Rect = Rect::new(0.0, 0.0, 1.0, 1.0);

/// (texture coordinate, position) of each corner of `target`.
fn corners(target: Rect, uv: Rect) -> [(Vec2, Vec2); 4] {
    let corner = |x: f32, y: f32| {
        (
            Vec2::new(uv.x + uv.width * x, uv.y + uv.height * y),
            Vec2::new(target.x + target.width * x, target.y + target.height * y),
        )
    };
    [
        corner(0.0, 0.0),
        corner(0.0, 1.0),
        corner(1.0, 1.0),
        corner(1.0, 0.0),
    ]
}

fn solid_corners(target: Rect) -> [(Vec2, Vec2); 4] {
    let mut quad = corners(target, FULL_UV);
    for (uv, _) in &mut quad {
        *uv = font::WHITE_TEXEL;
    }
    quad
}

/// A [`Canvas`] with a temporary clip or view, undone on drop.
pub struct Scope<'a> {
    canvas: &'a mut Canvas,
    clip: Clip,
    view: View,
}

impl<'a> Scope<'a> {
    fn new(canvas: &'a mut Canvas) -> Self {
        Self {
            clip: canvas.clip,
            view: canvas.view,
            canvas,
        }
    }
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        self.canvas.clip = self.clip;
        self.canvas.view = self.view;
    }
}

impl Deref for Scope<'_> {
    type Target = Canvas;
    fn deref(&self) -> &Canvas {
        self.canvas
    }
}

impl DerefMut for Scope<'_> {
    fn deref_mut(&mut self) -> &mut Canvas {
        self.canvas
    }
}
