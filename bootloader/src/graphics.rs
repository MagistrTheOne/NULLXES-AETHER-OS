use crate::boot_protocol::{
    AetherBootInfo, CAP_GOP, CAP_LINEAR_FRAMEBUFFER, PIXEL_BGR, PIXEL_BITMASK, PIXEL_BLT_ONLY,
    PIXEL_RGB, VALID_DISPLAY_MODE, VALID_FRAMEBUFFER,
};
use uefi::Status;
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams};
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};

pub(crate) fn discover(info: &mut AetherBootInfo) -> uefi::Result {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>()?;
    // SAFETY: UEFI application execution is synchronous here. While the protocol
    // is open, this code only reads mode metadata and calls no firmware services
    // that could change or uninstall GOP. No protocol reference escapes.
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
            return Ok(());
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
    Ok(())
}
