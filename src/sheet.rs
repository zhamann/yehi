use image::{Rgba, RgbaImage, imageops};

const GAP: u32 = 8;
const BACKGROUND: Rgba<u8> = Rgba([24, 24, 27, 255]);
const LABEL: Rgba<u8> = Rgba([0, 0, 0, 200]);
const INK: Rgba<u8> = Rgba([255, 255, 255, 255]);

const CHARACTERS: &str = "0123456789.s";
/// Each character's five rows of three pixels, one bit a pixel.
const BITMAPS: [[u8; 5]; 12] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 1, 1, 1],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
    [0, 0, 0, 0, 2],
    [0, 3, 6, 1, 6],
];

/// Draw text in a box, each character three pixels wide with one between, and every pixel `scale` wide.
fn label(image: &mut RgbaImage, [left, top]: [u32; 2], text: &str, scale: u32) {
    let bitmaps: Vec<[u8; 5]> = text.chars().filter_map(|c| CHARACTERS.find(c)).map(|i| BITMAPS[i]).collect();
    let inked = |x: u32, y: u32| {
        let (column, row) = (x.checked_sub(1)?, y.checked_sub(1)?);
        let bits = bitmaps.get(column as usize / 4)?.get(row as usize)?;
        Some(bits << (column % 4) & 0b100 != 0)
    };
    for y in 0..7 * scale {
        for x in 0..(bitmaps.len() as u32 * 4 + 1) * scale {
            let color = if inked(x / scale, y / scale) == Some(true) { INK } else { LABEL };
            image.get_pixel_mut_checked(left + x, top + y).into_iter().for_each(|pixel| *pixel = color);
        }
    }
}

/// Lay out frames in a grid about as wide as it is tall, each labeled with its time.
pub fn compose(frames: &[(f64, RgbaImage)], width: u32) -> RgbaImage {
    let (frame_width, frame_height) = frames[0].1.dimensions();
    let height = (f64::from(frame_height) * f64::from(width) / f64::from(frame_width)).round() as u32;
    let count = frames.len() as u32;
    let [across, down] = [width + GAP, height + GAP];
    let columns = (1..count).find(|n| n * across >= count.div_ceil(*n) * down).unwrap_or(count);
    let mut sheet = RgbaImage::from_pixel(columns * across + GAP, count.div_ceil(columns) * down + GAP, BACKGROUND);
    for (i, (time, frame)) in (0..).zip(frames) {
        let [x, y] = [GAP + i % columns * across, GAP + i / columns * down];
        let thumbnail = imageops::resize(frame, width, height, imageops::FilterType::Triangle);
        imageops::overlay(&mut sheet, &thumbnail, x.into(), y.into());
        label(&mut sheet, [x, y], &format!("{time:.2}s"), (width / 90).max(2));
    }
    sheet
}
