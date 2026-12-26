use thiserror::Error;

use crate::Rect;

const BYTES_PER_PIXEL: usize = 4;

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("frame dimensions must be nonzero and fit in memory")]
    InvalidGeometry,
    #[error("expected {expected} RGBA bytes but received {actual}")]
    InvalidLength { expected: usize, actual: usize },
    #[error("crop must be nonempty and wholly within the framebuffer")]
    InvalidCrop,
    #[error("could not encode framebuffer as PNG: {0}")]
    Png(#[from] png::EncodingError),
}

pub fn rgba_len(width: u32, height: u32) -> Result<usize, FrameError> {
    if width == 0 || height == 0 {
        return Err(FrameError::InvalidGeometry);
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(BYTES_PER_PIXEL))
        .ok_or(FrameError::InvalidGeometry)
}

pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, FrameError> {
    validate_frame(rgba, width, height)?;
    let mut output = Vec::new();
    let mut encoder = png::Encoder::new(&mut output, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgba)?;
    writer.finish()?;
    Ok(output)
}

pub fn crop_rgba(rgba: &[u8], width: u32, height: u32, crop: Rect) -> Result<Vec<u8>, FrameError> {
    validate_frame(rgba, width, height)?;
    if crop.width == 0
        || crop.height == 0
        || crop.x > width
        || crop.y > height
        || crop.width > width - crop.x
        || crop.height > height - crop.y
    {
        return Err(FrameError::InvalidCrop);
    }

    let stride = width as usize * BYTES_PER_PIXEL;
    let x = crop.x as usize * BYTES_PER_PIXEL;
    let row_len = crop.width as usize * BYTES_PER_PIXEL;
    let mut output = Vec::with_capacity(row_len * crop.height as usize);
    for row in rgba
        .chunks_exact(stride)
        .skip(crop.y as usize)
        .take(crop.height as usize)
    {
        output.extend_from_slice(&row[x..x + row_len]);
    }
    Ok(output)
}

pub fn compute_dirty_bbox(
    before: &[u8],
    after: &[u8],
    width: u32,
    height: u32,
) -> Result<Option<Rect>, FrameError> {
    validate_frame(before, width, height)?;
    validate_frame(after, width, height)?;
    let stride = width as usize * BYTES_PER_PIXEL;
    let (mut left, mut right, mut top, mut bottom) = (width, 0, height, 0);
    for (y, (old, new)) in before
        .chunks_exact(stride)
        .zip(after.chunks_exact(stride))
        .enumerate()
    {
        if old == new {
            continue;
        }
        let mut changed = old
            .as_chunks::<BYTES_PER_PIXEL>()
            .0
            .iter()
            .zip(new.as_chunks::<BYTES_PER_PIXEL>().0.iter())
            .enumerate()
            .filter(|(_, (old, new))| old != new);
        if let Some((first, _)) = changed.next() {
            let last = changed.next_back().map_or(first, |(last, _)| last);
            left = left.min(first as u32);
            right = right.max(last as u32);
            top = top.min(y as u32);
            bottom = y as u32;
        }
    }

    Ok((top < height).then(|| Rect {
        x: left,
        y: top,
        width: right - left + 1,
        height: bottom - top + 1,
    }))
}

fn validate_frame(rgba: &[u8], width: u32, height: u32) -> Result<(), FrameError> {
    let expected = rgba_len(width, height)?;
    if rgba.len() == expected {
        Ok(())
    } else {
        Err(FrameError::InvalidLength {
            expected,
            actual: rgba.len(),
        })
    }
}
