use crate::boot_protocol::{
    AetherBootInfo, CAP_GOP, CAP_LINEAR_FRAMEBUFFER, PIXEL_BGR, PIXEL_BITMASK, PIXEL_BLT_ONLY,
    PIXEL_RGB, VALID_DISPLAY_MODE, VALID_FRAMEBUFFER,
};
use uefi::Status;
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams};
use uefi::proto::console::gop::{FrameBuffer, GraphicsOutput, PixelFormat};

pub(crate) fn discover(
    info: &mut AetherBootInfo,
    render: impl FnOnce(&mut Surface<'_>) -> bool,
) -> uefi::Result<bool> {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>()?;
    // SAFETY: UEFI application execution is synchronous here. While the protocol
    // is open, discovery and the renderer only access mode metadata and pixel
    // memory. They call no firmware services that could change or uninstall
    // GOP. No framebuffer or protocol reference escapes.
    let mut gop = unsafe {
        boot::open_protocol::<GraphicsOutput>(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }?;
    let mode = gop.get().ok_or(Status::NOT_FOUND)?.current_mode_info();
    info.capabilities |= CAP_GOP;
    let (width, height) = mode.resolution();
    info.framebuffer_width = width as u32;
    info.framebuffer_height = height as u32;
    info.framebuffer_stride = mode.stride() as u32;

    let bytes_per_pixel = match mode.pixel_format() {
        PixelFormat::Rgb => {
            info.framebuffer_pixel_format = PIXEL_RGB;
            4
        }
        PixelFormat::Bgr => {
            info.framebuffer_pixel_format = PIXEL_BGR;
            4
        }
        PixelFormat::Bitmask => {
            info.framebuffer_pixel_format = PIXEL_BITMASK;
            let masks = mode.pixel_bitmask().ok_or(Status::COMPROMISED_DATA)?;
            info.red_mask = masks.red;
            info.green_mask = masks.green;
            info.blue_mask = masks.blue;
            info.reserved_mask = masks.reserved;
            // The UEFI GOP pixel element spans through the highest mask bit.
            let combined = masks.red | masks.green | masks.blue | masks.reserved;
            u64::from((u32::BITS - combined.leading_zeros()).div_ceil(8))
        }
        PixelFormat::BltOnly => {
            info.framebuffer_pixel_format = PIXEL_BLT_ONLY;
            if width == 0 || height == 0 {
                return Err(Status::COMPROMISED_DATA.into());
            }
            info.validity |= VALID_DISPLAY_MODE;
            return Ok(false);
        }
    };
    info.capabilities |= CAP_LINEAR_FRAMEBUFFER;
    if width == 0 || height == 0 || mode.stride() < width {
        return Err(Status::COMPROMISED_DATA.into());
    }
    info.validity |= VALID_DISPLAY_MODE;

    let required = u64::from(info.framebuffer_stride)
        .checked_mul(u64::from(info.framebuffer_height))
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
        .ok_or(Status::COMPROMISED_DATA)?;
    let mut framebuffer = gop.frame_buffer();
    // This API provides GOP's FrameBufferBase as a pointer. Copy its numeric
    // address without dereferencing it or retaining a firmware reference.
    let base = framebuffer.as_mut_ptr().addr() as u64;
    let size = framebuffer.size() as u64;
    if required == 0 || base == 0 || size < required || base.checked_add(size - 1).is_none() {
        return Err(Status::COMPROMISED_DATA.into());
    }

    info.framebuffer_address = base;
    info.framebuffer_size = size;
    info.validity |= VALID_FRAMEBUFFER;
    let bgr = match info.framebuffer_pixel_format {
        PIXEL_BGR => true,
        PIXEL_RGB => false,
        _ => return Ok(false),
    };
    let required = usize::try_from(required).map_err(|_| Status::COMPROMISED_DATA)?;
    if required > isize::MAX as usize {
        return Err(Status::COMPROMISED_DATA.into());
    }
    Ok(render(&mut Surface {
        framebuffer,
        width,
        height,
        pitch: mode.stride() * 4,
        bgr,
    }))
}

pub(crate) struct Surface<'gop> {
    framebuffer: FrameBuffer<'gop>,
    pub width: usize,
    pub height: usize,
    pitch: usize,
    bgr: bool,
}

impl Surface<'_> {
    pub(crate) fn pixel(&mut self, x: usize, y: usize, [red, green, blue]: [u8; 3]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let offset = y * self.pitch + x * 4;
        let pixel: [u8; 4] = if self.bgr {
            [blue, green, red, 0]
        } else {
            [red, green, blue, 0]
        };
        // SAFETY: Construction validates pitch * height against the live GOP
        // buffer and isize::MAX. Clipping limits the write to a visible pixel.
        // The byte array has alignment 1 and GOP supplies the RGB/BGR byte order.
        unsafe { self.framebuffer.write_value(offset, pixel) };
    }

    pub(crate) fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, color: [u8; 3]) {
        for row in y..y.saturating_add(h).min(self.height) {
            for column in x..x.saturating_add(w).min(self.width) {
                self.pixel(column, row, color);
            }
        }
    }
}
