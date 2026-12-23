//! A CPU-side RGBA image, for textures built pixel by pixel.

use super::Color;

pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Image {
    /// A fully transparent image.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 4],
        }
    }

    /// Overwrite a rectangle (alpha included, no blending), clipped to the image.
    pub fn fill_rect(&mut self, x: i32, y: i32, width: i32, height: i32, color: Color) {
        let x0 = x.clamp(0, self.width as i32) as usize;
        let y0 = y.clamp(0, self.height as i32) as usize;
        let x1 = x.saturating_add(width).clamp(0, self.width as i32) as usize;
        let y1 = y.saturating_add(height).clamp(0, self.height as i32) as usize;
        if x0 >= x1 {
            return;
        }
        let stride = self.width as usize * 4;
        for row in y0..y1 {
            let line = &mut self.pixels[row * stride + x0 * 4..row * stride + x1 * 4];
            for pixel in line.chunks_exact_mut(4) {
                pixel.copy_from_slice(&color.to_array());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_rect_clips_and_overwrites() {
        let mut img = Image::new(3, 2);
        img.fill_rect(-1, -1, 3, 2, Color::WHITE);
        img.fill_rect(1, 0, 9, 1, Color::TRANSPARENT);
        img.fill_rect(5, 0, 2, 2, Color::WHITE);
        img.fill_rect(0, 0, -4, 2, Color::RED);
        let alpha: Vec<u8> = img.pixels.chunks(4).map(|p| p[3]).collect();
        assert_eq!(alpha, [255, 0, 0, 0, 0, 0]);
    }
}
