//! From 8 to 6 bits per colour, for outputs that only take the upper 6.

/// Added before the lower 2 bits are cut off. Four neighbours together keep the exact brightness.
const THRESHOLDS: [[u8; 2]; 2] = [[0, 2], [3, 1]];

/// Prepares a line of 0x00RRGGBB pixels whose lower 2 bits per colour will be lost. The pattern stands still, and in
/// interlaced modes each field has a whole one, or the picture would flicker.
pub fn dither(line: &mut [u32], y: usize, interlaced: bool) {
    let row = THRESHOLDS[(y >> interlaced as usize) & 1];
    // Green, the brightest, the other way round than red and blue: that hides the pattern.
    let add: [u8; 16] = core::array::from_fn(|i| {
        let t = row[i / 4 % 2];
        [3 - t, t, 3 - t, 0][i % 4]
    });
    // Four pixels at a time compile to a few vector instructions.
    let (fours, rest) = line.as_chunks_mut::<4>();
    for four in fours {
        let bytes: [u8; 16] = core::array::from_fn(|i| (four[i / 4] >> (i % 4 * 8)) as u8);
        let sum: [u8; 16] = core::array::from_fn(|i| bytes[i].saturating_add(add[i]));
        *four = core::array::from_fn(|i| u32::from_le_bytes([sum[i * 4], sum[i * 4 + 1], sum[i * 4 + 2], sum[i * 4 + 3]]));
    }
    for (i, pixel) in rest.iter_mut().enumerate() {
        let p = pixel.to_le_bytes();
        *pixel = u32::from_le_bytes(core::array::from_fn(|c| p[c].saturating_add(add[i * 4 + c])));
    }
}
