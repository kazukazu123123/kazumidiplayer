//! Plain geometry and color types shared by the drawing code.

use std::ops::{Add, AddAssign, Mul, Sub};

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const ZERO: Self = Self::new(0.0, 0.0);

    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn lerp(self, to: Self, t: f32) -> Self {
        self + (to - self) * t
    }
}

impl Add for Vec2 {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl AddAssign for Vec2 {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl Sub for Vec2 {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y)
    }
}

impl Mul<f32> for Vec2 {
    type Output = Self;
    fn mul(self, rhs: f32) -> Self {
        Self::new(self.x * rhs, self.y * rhs)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Whether `point` is inside. The right and bottom edges are outside, so
    /// adjacent rectangles never both claim a point.
    pub fn contains(&self, point: Vec2) -> bool {
        point.x >= self.x
            && point.x < self.x + self.width
            && point.y >= self.y
            && point.y < self.y + self.height
    }
}

/// A color with straight (not premultiplied) alpha.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self::new(0, 0, 0, 0);
    pub const BLACK: Self = Self::new(0, 0, 0, 255);
    pub const WHITE: Self = Self::new(255, 255, 255, 255);
    pub const GRAY: Self = Self::new(128, 128, 128, 255);
    pub const DARKGRAY: Self = Self::new(169, 169, 169, 255);
    pub const GREEN: Self = Self::new(0, 128, 0, 255);
    pub const RED: Self = Self::new(255, 0, 0, 255);

    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn to_array(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// Places a local coordinate space on the current target: `origin` in local
/// coordinates lands on `anchor`, scaled by `zoom`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub origin: Vec2,
    pub anchor: Vec2,
    pub zoom: f32,
}

impl View {
    pub const IDENTITY: Self = Self {
        origin: Vec2::ZERO,
        anchor: Vec2::ZERO,
        zoom: 1.0,
    };

    /// A `width` x `height` panel with its center on `center`.
    pub fn centered(width: f32, height: f32, center: Vec2, zoom: f32) -> Self {
        Self {
            origin: Vec2::new(width / 2.0, height / 2.0),
            anchor: center,
            zoom,
        }
    }

    pub fn to_target(self, local: Vec2) -> Vec2 {
        (local - self.origin) * self.zoom + self.anchor
    }

    pub fn to_local(self, target: Vec2) -> Vec2 {
        (target - self.anchor) * (1.0 / self.zoom) + self.origin
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_edges_are_half_open() {
        let r = Rect::new(10.0, 20.0, 5.0, 5.0);
        assert!(r.contains(Vec2::new(10.0, 20.0)));
        assert!(!r.contains(Vec2::new(15.0, 20.0)));
        assert!(!r.contains(Vec2::new(10.0, 25.0)));
    }

    #[test]
    fn view_round_trips() {
        let view = View::centered(400.0, 200.0, Vec2::new(500.0, 300.0), 0.5);
        assert_eq!(view.to_target(Vec2::ZERO), Vec2::new(400.0, 250.0));
        let p = Vec2::new(37.0, 81.0);
        assert_eq!(view.to_local(view.to_target(p)), p);
    }
}
