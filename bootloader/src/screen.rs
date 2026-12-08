use crate::graphics::Surface;

const BACKGROUND: &[u8] = include_bytes!("../assets/background.aimg");
const MARGIN_COLOR: [u8; 3] = [0x08, 0x0b, 0x0d];
const SPLASH_SCALING: Scaling = Scaling::Cover;

// The build-time selection above can use any of these modes.
#[allow(dead_code)]
enum Scaling {
    Cover,
    Contain,
    Stretch,
}

struct Image<'a> {
    pixels: &'a [u8],
    width: u32,
    height: u32,
}

impl<'a> Image<'a> {
    fn decode(bytes: &'a [u8]) -> Option<Self> {
        let (header, pixels) = bytes.split_at_checked(16)?;
        if &header[..4] != b"AIMG" || u32::from_le_bytes(header[12..16].try_into().ok()?) != 1 {
            return None;
        }
        let width = u32::from_le_bytes(header[4..8].try_into().ok()?);
        let height = u32::from_le_bytes(header[8..12].try_into().ok()?);
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(3)?;
        if width == 0 || height == 0 || pixels.len() != expected {
            return None;
        }
        Some(Self {
            pixels,
            width,
            height,
        })
    }

    fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        // Both coordinates are bounded by the projection and decode validated
        // the complete RGB8 payload.
        let offset = (y * self.width as usize + x) * 3;
        [
            self.pixels[offset],
            self.pixels[offset + 1],
            self.pixels[offset + 2],
        ]
    }
}

/// Inverse projection on one axis. The scale is numerator / denominator.
struct Axis {
    source_len: u64,
    numerator: u64,
    denominator: u64,
    crop: u64,
    margin: u64,
}

impl Axis {
    fn centered(source: u32, destination: u32, scale: (u32, u32)) -> Self {
        let (numerator, denominator) = (u64::from(scale.0), u64::from(scale.1));
        let image_span = u64::from(source) * numerator;
        let screen_span = u64::from(destination) * denominator;
        Self {
            source_len: u64::from(source),
            numerator,
            denominator,
            crop: image_span.saturating_sub(screen_span) / 2,
            margin: screen_span.saturating_sub(image_span) / 2,
        }
    }

    fn sample(&self, position: usize) -> Option<usize> {
        // Position is below the destination extent. In denominator units its
        // center is below screen_span; adding crop stays below image_span
        // when cropped. Both spans are products of two u32 values.
        let center = position as u64 * self.denominator + self.denominator / 2;
        let source = (center + self.crop).checked_sub(self.margin)? / self.numerator;
        (source < self.source_len).then_some(source as usize)
    }
}

fn projection(image: &Image<'_>, width: u32, height: u32, mode: Scaling) -> (Axis, Axis) {
    let horizontal = (width, image.width);
    let vertical = (height, image.height);
    let horizontal_is_larger =
        u64::from(width) * u64::from(image.height) >= u64::from(height) * u64::from(image.width);
    let (x_scale, y_scale) = match mode {
        Scaling::Stretch => (horizontal, vertical),
        Scaling::Cover if horizontal_is_larger => (horizontal, horizontal),
        Scaling::Contain if !horizontal_is_larger => (horizontal, horizontal),
        Scaling::Cover | Scaling::Contain => (vertical, vertical),
    };
    (
        Axis::centered(image.width, width, x_scale),
        Axis::centered(image.height, height, y_scale),
    )
}

pub(crate) fn render(surface: &mut Surface<'_>) -> bool {
    let Some(image) = Image::decode(BACKGROUND) else {
        return false;
    };
    let (Ok(width), Ok(height)) = (u32::try_from(surface.width), u32::try_from(surface.height)) else {
        return false;
    };
    if width == 0 || height == 0 {
        return false;
    }
    let (horizontal, vertical) = projection(&image, width, height, SPLASH_SCALING);

    for y in 0..surface.height {
        let Some(source_y) = vertical.sample(y) else {
            surface.fill(0, y, surface.width, 1, MARGIN_COLOR);
            continue;
        };
        for x in 0..surface.width {
            let color = horizontal.sample(x).map_or(MARGIN_COLOR, |source_x| {
                image.pixel(source_x, source_y)
            });
            surface.pixel(x, y, color);
        }
    }
    true
}
