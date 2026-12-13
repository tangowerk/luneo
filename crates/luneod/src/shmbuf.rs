//! wl_shm side of the renderer's fallback path (B-134): wl_buffers over the renderer's shared
//! files, and their release events. Also the dmabuf feedback reading shared with `app`.

use std::os::fd::AsFd;

use luneo_render::{DRM_FORMAT_ARGB8888, NewBuffer, NewImage};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::dmabuf::DmabufFeedback;
use wayland_client::protocol::{wl_buffer, wl_shm};
use wayland_client::{Connection, QueueHandle};

use crate::app::{App, GlobalData};

/// The compositor's main device and the ARGB8888 modifiers it takes there.
pub fn argb_modifiers(fb: &DmabufFeedback) -> (Option<u64>, Vec<u64>) {
    let dev = fb.main_device();
    let table = fb.format_table();
    let mut mods: Vec<u64> = fb
        .tranches()
        .iter()
        .filter(|t| t.device == dev)
        .flat_map(|t| t.formats.iter())
        .filter_map(|&i| table.get(i as usize))
        .filter(|f| f.format == DRM_FORMAT_ARGB8888)
        .map(|f| f.modifier)
        .collect();
    mods.sort_unstable();
    mods.dedup();
    (Some(dev), mods)
}

/// A wl_buffer over a shm image of the renderer (release events reach [`App::buffer_released`]).
pub fn create(shm: &wl_shm::WlShm, new: &NewImage, qh: &QueueHandle<App>) -> wl_buffer::WlBuffer {
    let NewBuffer::Shm { fd, stride, size } = &new.buf else { panic!("not a shm image") };
    let pool = shm.create_pool(fd.as_fd(), *size as i32, qh, GlobalData);
    let buffer = pool.create_buffer(0, new.w as i32, new.h as i32, *stride as i32, wl_shm::Format::Argb8888, qh, ShmRelease);
    // The buffer keeps the memory; the fd goes with `new`.
    pool.destroy();
    buffer
}

/// User data of shm buffers: their release frees the image for the next frame.
pub struct ShmRelease;

impl Dispatch2<wl_buffer::WlBuffer, App> for ShmRelease {
    fn event(&self, app: &mut App, buffer: &wl_buffer::WlBuffer, event: wl_buffer::Event, _: &Connection, _: &QueueHandle<App>) {
        if let wl_buffer::Event::Release = event {
            app.buffer_released(buffer);
        }
    }
}
