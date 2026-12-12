use anyhow::{Context, Result, ensure};
use std::{
    borrow::Cow,
    io,
    os::fd::AsRawFd,
    ptr::{self, NonNull},
    slice,
};
use x11rb::{
    connection::Connection,
    image::Image,
    protocol::{
        shm::{ConnectionExt as _, Seg},
        xproto::{Drawable, ImageFormat},
    },
    rust_connection::RustConnection,
};

#[derive(Default)]
pub(super) struct SharedCapture {
    segment: Option<Mapping>,
}

struct Mapping {
    id: Seg,
    pixels: NonNull<u8>,
    size: usize,
}

// Only the capture task may initiate writes from X11, and it waits for the
// matching image reply before reading from this private mapping.
unsafe impl Send for Mapping {}

impl SharedCapture {
    pub fn supported(conn: &RustConnection) -> Option<Self> {
        let version = conn.shm_query_version().ok()?.reply().ok()?;
        ((version.major_version, version.minor_version) >= (1, 2)).then(Self::default)
    }

    pub fn capture(
        &mut self,
        conn: &RustConnection,
        drawable: Drawable,
        border: i16,
        width: u16,
        height: u16,
    ) -> Result<Image<'_>> {
        let required = usize::from(width) * usize::from(height) * 4;
        if self
            .segment
            .as_ref()
            .is_none_or(|mapping| mapping.size < required)
        {
            self.release(conn);
            self.segment = Some(Mapping::new(conn, required)?);
        }
        let mapping = self.segment.as_ref().expect("initialized X11 shared image");
        let reply = conn
            .shm_get_image(
                drawable,
                border,
                border,
                width,
                height,
                u32::MAX,
                u8::from(ImageFormat::Z_PIXMAP),
                mapping.id,
                0,
            )?
            .reply()?;
        let size = reply.size as usize;
        ensure!(
            (1..=mapping.size).contains(&size),
            "invalid X11 shared image size"
        );
        let setup = conn.setup();
        let format = setup
            .pixmap_formats
            .iter()
            .find(|format| format.depth == reply.depth)
            .context("unsupported X11 image depth")?;
        // The image borrows this mapping until encoding ends. No additional
        // capture can write to it until that borrow has ended.
        let data = unsafe { slice::from_raw_parts(mapping.pixels.as_ptr(), size) };
        Ok(Image::new(
            width,
            height,
            format.scanline_pad.try_into()?,
            reply.depth,
            format.bits_per_pixel.try_into()?,
            setup.image_byte_order.try_into()?,
            Cow::Borrowed(data),
        )?)
    }

    pub fn release(&mut self, conn: &RustConnection) {
        if let Some(mapping) = self.segment.take() {
            let _ = conn.shm_detach(mapping.id);
        }
    }
}

impl Mapping {
    fn new(conn: &RustConnection, size: usize) -> Result<Self> {
        let id = conn.generate_id()?;
        let fd = conn
            .shm_create_segment(id, u32::try_from(size)?, false)?
            .reply()?
            .shm_fd;
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            let error = io::Error::last_os_error();
            let _ = conn.shm_detach(id);
            return Err(error.into());
        }
        let Some(pixels) = NonNull::new(ptr.cast()) else {
            unsafe {
                libc::munmap(ptr, size);
            }
            let _ = conn.shm_detach(id);
            anyhow::bail!("X11 shared image has no address");
        };
        Ok(Self { id, pixels, size })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.pixels.as_ptr().cast(), self.size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_xvfb_pixels_through_shared_memory() -> Result<()> {
        if std::env::var_os("SUPERFLOW_TEST_X11_SHM").is_none() {
            return Ok(());
        }
        let (conn, screen) = RustConnection::connect(None)?;
        let screen = &conn.setup().roots[screen];
        let mut shared = SharedCapture::supported(&conn).context("Xvfb did not expose MIT-SHM")?;
        let center = shared
            .capture(&conn, screen.root, 0, 64, 64)?
            .get_pixel(0, 0);
        let (comparison, _) = Image::get(&conn, screen.root, 0, 0, 64, 64)?;
        assert_eq!(center, comparison.get_pixel(0, 0));
        shared.release(&conn);
        Ok(())
    }
}
