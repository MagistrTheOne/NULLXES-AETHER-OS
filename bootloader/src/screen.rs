use crate::graphics::Surface;
use core::fmt::{self, Write};

const BACKGROUND: &[u8] = include_bytes!("../assets/background.aimg");
const BLACK: [u8; 3] = [0x08, 0x0b, 0x0d];
const GOLD: [u8; 3] = [0xd4, 0xaf, 0x37];
const CHAMPAGNE: [u8; 3] = [0xf5, 0xd7, 0xbc];

struct Image<'a> {
    pixels: &'a [u8],
    width: usize,
    height: usize,
    channels: usize,
}

impl<'a> Image<'a> {
    fn decode(bytes: &'a [u8]) -> Option<Self> {
        let (header, pixels) = bytes.split_at_checked(16)?;
        if &header[..4] != b"AIMG" {
            return None;
        }
        let width = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
        let height = u32::from_le_bytes(header[8..12].try_into().ok()?) as usize;
        let channels = match u32::from_le_bytes(header[12..16].try_into().ok()?) {
            1 => 3,
            2 => 4,
            _ => return None,
        };
        let expected = width.checked_mul(height)?.checked_mul(channels)?;
        if width == 0 || height == 0 || pixels.len() != expected {
            return None;
        }
        Some(Self {
            pixels,
            width,
            height,
            channels,
        })
    }

    fn sample(&self, x: usize, y: usize, width: usize, height: usize) -> [u8; 4] {
        let source_x = (x as u64 * self.width as u64 / width as u64) as usize;
        let source_y = (y as u64 * self.height as u64 / height as u64) as usize;
        let index = (source_y * self.width + source_x) * self.channels;
        [
            self.pixels[index],
            self.pixels[index + 1],
            self.pixels[index + 2],
            if self.channels == 4 {
                self.pixels[index + 3]
            } else {
                255
            },
        ]
    }

    fn fit(&self, area: Rect) -> Rect {
        let scaled_height = area.w as u64 * self.height as u64 / self.width as u64;
        let (w, h) = if scaled_height <= area.h as u64 {
            (area.w, scaled_height as usize)
        } else {
            ((area.h as u64 * self.width as u64 / self.height as u64) as usize, area.h)
        };
        Rect {
            x: area.x + (area.w - w) / 2,
            y: area.y + (area.h - h) / 2,
            w,
            h,
        }
    }
}

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    fn sample(self, image: &Image<'_>, x: usize, y: usize) -> Option<[u8; 4]> {
        if x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h {
            Some(image.sample(x - self.x, y - self.y, self.w, self.h))
        } else {
            None
        }
    }
}

fn over(base: [u8; 3], [r, g, b, alpha]: [u8; 4]) -> [u8; 3] {
    let alpha = u16::from(alpha);
    let channel = |back, front| {
        ((u16::from(back) * (255 - alpha) + u16::from(front) * alpha + 127) / 255) as u8
    };
    [channel(base[0], r), channel(base[1], g), channel(base[2], b)]
}

/// A future canonical visor can be supplied as an AIMG RGBA8 overlay.
pub(crate) fn render(
    surface: &mut Surface<'_>,
    version: u32,
    memory_ok: bool,
    visor: Option<&[u8]>,
) -> bool {
    if surface.width < 324 || surface.height < 68 {
        return false;
    }
    let background = Image::decode(BACKGROUND);
    let visor = visor.and_then(Image::decode).filter(|image| image.channels == 4);
    let scale = (surface.width / 264).min(surface.height / 64).clamp(1, 3);
    let footer = (34 * scale).min(surface.height / 2);
    let illustration = Rect {
        x: 0,
        y: 0,
        w: surface.width,
        h: surface.height - footer,
    };
    let background = background.as_ref().map(|image| (image, image.fit(illustration)));
    let art = background.as_ref().map_or(illustration, |(_, rect)| *rect);
    let visor_area = Rect {
        x: art.x + art.w / 3,
        y: art.y,
        w: art.w / 3,
        h: art.h / 2,
    };
    let visor = visor.as_ref().map(|image| (image, image.fit(visor_area)));

    for y in 0..illustration.h {
        for x in 0..illustration.w {
            let base = match background.as_ref().and_then(|(image, rect)| rect.sample(image, x, y)) {
                Some([r, g, b, _]) => [r, g, b],
                None => BLACK,
            };
            let color = visor
                .as_ref()
                .and_then(|(image, rect)| rect.sample(image, x, y))
                .map_or(base, |pixel| over(base, pixel));
            surface.pixel(x, y, color);
        }
    }

    if background.is_none() {
        centered(surface, illustration.h / 2, scale, b"NULLXES AETHER OS", GOLD);
    }
    surface.fill(0, illustration.h, surface.width, footer, BLACK);
    let rule = surface.width / 3;
    surface.fill((surface.width - rule) / 2, illustration.h, rule, 1, GOLD);
    centered(surface, illustration.h + 4 * scale, scale, b"GOLD EDITION", GOLD);

    let mut status = Line {
        bytes: [0; 56],
        len: 0,
    };
    let memory = if memory_ok { "MEMORY READY" } else { "MEMORY ERROR" };
    if write!(status, "UEFI READY / {memory} / BOOT PROTOCOL {version}").is_ok() {
        centered(
            surface,
            illustration.h + 14 * scale,
            scale,
            &status.bytes[..status.len],
            CHAMPAGNE,
        );
    }
    centered(
        surface,
        illustration.h + 24 * scale,
        scale,
        b"PRESS ENTER TO RETURN TO UEFI",
        CHAMPAGNE,
    );
    true
}

struct Line {
    bytes: [u8; 56],
    len: usize,
}

impl Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

fn centered(surface: &mut Surface<'_>, y: usize, preferred: usize, text: &[u8], color: [u8; 3]) {
    let glyph_width = text.len() * 6 - 1;
    let scale = preferred.min((surface.width / glyph_width).max(1));
    let start = surface.width.saturating_sub(glyph_width * scale) / 2;
    for (index, &letter) in text.iter().enumerate() {
        for (row, bits) in glyph(letter).iter().enumerate() {
            for col in 0..5 {
                if *bits & (16 >> col) != 0 {
                    surface.fill(
                        start + (index * 6 + col) * scale,
                        y + row * scale,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
    }
}

fn glyph(letter: u8) -> [u8; 7] {
    match letter {
        b'A' => [14, 17, 17, 31, 17, 17, 17],
        b'B' => [30, 17, 17, 30, 17, 17, 30],
        b'C' => [14, 17, 16, 16, 16, 17, 14],
        b'D' => [30, 17, 17, 17, 17, 17, 30],
        b'E' => [31, 16, 16, 30, 16, 16, 31],
        b'F' => [31, 16, 16, 30, 16, 16, 16],
        b'G' => [14, 17, 16, 23, 17, 17, 15],
        b'H' => [17, 17, 17, 31, 17, 17, 17],
        b'I' => [14, 4, 4, 4, 4, 4, 14],
        b'L' => [16, 16, 16, 16, 16, 16, 31],
        b'M' => [17, 27, 21, 21, 17, 17, 17],
        b'N' => [17, 25, 21, 19, 17, 17, 17],
        b'O' => [14, 17, 17, 17, 17, 17, 14],
        b'P' => [30, 17, 17, 30, 16, 16, 16],
        b'R' => [30, 17, 17, 30, 20, 18, 17],
        b'S' => [15, 16, 16, 14, 1, 1, 30],
        b'T' => [31, 4, 4, 4, 4, 4, 4],
        b'U' => [17, 17, 17, 17, 17, 17, 14],
        b'X' => [17, 17, 10, 4, 10, 17, 17],
        b'Y' => [17, 17, 10, 4, 4, 4, 4],
        b'0' => [14, 17, 19, 21, 25, 17, 14],
        b'1' => [4, 12, 4, 4, 4, 4, 14],
        b'2' => [14, 17, 1, 2, 4, 8, 31],
        b'3' => [30, 1, 1, 14, 1, 1, 30],
        b'4' => [2, 6, 10, 18, 31, 2, 2],
        b'5' => [31, 16, 16, 30, 1, 1, 30],
        b'6' => [14, 16, 16, 30, 17, 17, 14],
        b'7' => [31, 1, 2, 4, 8, 8, 8],
        b'8' => [14, 17, 17, 14, 17, 17, 14],
        b'9' => [14, 17, 17, 15, 1, 1, 14],
        b'/' => [1, 1, 2, 4, 8, 16, 16],
        _ => [0; 7],
    }
}
