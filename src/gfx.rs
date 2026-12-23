//! Drawing on top of wgpu.
//!
//! A [`Canvas`] records one frame: passes into render targets, and in each
//! pass a list of textured, tinted triangles. [`Renderer`] owns the window
//! surface and turns a recorded canvas into GPU work in one submission, so
//! nothing here talks to the GPU while the UI is being laid out.
//!
//! Coordinates are pixels with the origin at the top left and y pointing down,
//! both on the screen and in render targets.

mod canvas;
mod font;
mod font_data;
mod image;
mod renderer;
mod texture;
mod types;

pub use canvas::{Bend, Canvas, Target};
pub use font::{label_width, text_width};
pub use image::Image;
pub use renderer::{RenderOutcome, Renderer};
pub use texture::{Filter, Gfx, Texture};
pub use types::{Color, Rect, Vec2, View};
