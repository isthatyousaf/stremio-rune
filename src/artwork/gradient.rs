//! Cache the dithered window gradient at device resolution to avoid visible
//! bands in the dark themes. Only a resize, scale or theme change rebuilds it.

use super::Artwork;
use rune::{Color, El, Pixels};

#[derive(PartialEq)]
pub(super) struct Background {
    size: [usize; 2],
    colors: [Color; 2],
}

impl Artwork {
    pub(crate) fn background(
        &self,
        root: El,
        size: [f32; 2],
        scale: f32,
        colors: [Color; 2],
    ) -> El {
        let size = size.map(|n| (n * scale).round() as usize);
        let key = Background { size, colors };
        let mut cache = self.background.borrow_mut();
        if let Some((old, pixels)) = cache.as_ref()
            && *old == key
        {
            return root.pixels(pixels);
        }
        *cache = None;
        let [w, h] = size;
        // Cap the one retained image at 34 MiB. Larger windows can use
        // Rune's native gradient without a full-screen bitmap.
        if w == 0 || h == 0 || w.max(h) > 4096 || w * h > 4096 * 2160 {
            return root.linear_gradient(41_f32.to_radians(), [(0., colors[0]), (1., colors[1])]);
        }
        let [start, end] = colors.map(|color| {
            let [r, g, b, _] = color.premul_srgb(1.);
            [r, g, b].map(|v| (v * 255.).round())
        });
        let pixels = Pixels::from_rgba(w as u32, h as u32, gradient(w, h, start, end));
        let root = root.pixels(&pixels);
        *cache = Some((key, pixels));
        root
    }
}

// The Web gradient is rasterized with ordered dithering. Two border
// pixels per 256px tile leave 254px between origins.
fn phase(i: usize) -> usize {
    (i + 2 * (i.saturating_sub(1) / 254)) % 8
}

// Bayer 8x8 matrix with x as the less significant bit in each pair.
fn bayer(x: usize, y: usize) -> i32 {
    let mut rank = 0;
    for bit in 0..3 {
        rank = 4 * rank + 2 * (((x ^ y) >> bit) & 1) + ((x >> bit) & 1);
    }
    rank as i32
}

fn gradient(width: usize, height: usize, start: [f32; 3], end: [f32; 3]) -> Vec<u8> {
    let (dx, dy) = 41_f32.to_radians().sin_cos();
    let span = dx * width as f32 + dy * height as f32;
    // Precompute one set of columns per dither row, so each pixel only
    // needs a fixed-point addition for each channel.
    const UNIT: i32 = 1 << 16;
    let slope: [_; 3] = std::array::from_fn(|i| (end[i] - start[i]) * UNIT as f32 / span);
    let mut columns = Vec::with_capacity(width * 8);
    for row in 0..8 {
        for x in 0..width {
            let dither = (2 * bayer(phase(x), row) + 1) * (UNIT / 128);
            let distance = (x as f32 + 0.5) * dx;
            columns.push(slope.map(|delta| (delta * distance) as i32 + dither));
        }
    }
    let mut out = vec![0; width * height * 4];
    for (y, line) in out.chunks_exact_mut(width * 4).enumerate() {
        let distance = (height as f32 - y as f32 - 0.5) * dy;
        let base: [i32; 3] =
            std::array::from_fn(|i| (start[i] * UNIT as f32 + slope[i] * distance) as i32);
        let offsets = &columns[phase(y) * width..];
        for (pixel, rgb) in line.as_chunks_mut::<4>().0.iter_mut().zip(offsets) {
            *pixel = [
                ((base[0] + rgb[0]) >> 16) as u8,
                ((base[1] + rgb[1]) >> 16) as u8,
                ((base[2] + rgb[2]) >> 16) as u8,
                255,
            ];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_color_stays_flat_and_each_half_step_is_balanced() {
        let raster = gradient(8, 8, [1., 10.5, 255.], [1., 10.5, 255.]);
        let pixels = raster.as_chunks::<4>().0;
        assert_eq!(
            pixels.iter().filter(|&&p| p == [1, 10, 255, 255]).count(),
            32
        );
        assert_eq!(
            pixels.iter().filter(|&&p| p == [1, 11, 255, 255]).count(),
            32
        );
    }

    #[test]
    fn all_bayer_levels_are_used_once_per_tile_cell() {
        let mut values: Vec<_> = (0..8)
            .flat_map(|x| (0..8).map(move |y| bayer(x, y)))
            .collect();
        values.sort_unstable();
        assert!(values.into_iter().eq(0..64));
    }
}
