//! wl_shm output (B-134): frames are rendered into a plain image, copied by the GPU into a
//! host-visible buffer and from there by the CPU into a memfd the compositor maps as wl_shm
//! pool. Used when the device can't export dmabufs the compositor takes (lavapipe, Venus) or
//! the compositor has no linux-dmabuf.

use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};

/// A shared-memory file mapped into this process: the pixels of one wl_buffer.
pub(crate) struct ShmFile {
    fd: OwnedFd,
    ptr: *mut u8,
    pub len: usize,
}

impl ShmFile {
    pub fn new(len: usize) -> Result<ShmFile, String> {
        // SAFETY: plain syscalls on a fresh fd; the mapping lives until Drop.
        unsafe {
            let raw = libc::memfd_create(c"luneo-shm".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING);
            if raw < 0 {
                return Err(format!("memfd_create: {}", std::io::Error::last_os_error()));
            }
            let fd = OwnedFd::from_raw_fd(raw);
            if libc::ftruncate(raw, len as libc::off_t) < 0 {
                return Err(format!("shm size: {}", std::io::Error::last_os_error()));
            }
            // The compositor maps the whole file: it must never shrink.
            libc::fcntl(raw, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL);
            let ptr = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, raw, 0);
            if ptr == libc::MAP_FAILED {
                return Err(format!("shm map: {}", std::io::Error::last_os_error()));
            }
            Ok(ShmFile { fd, ptr: ptr as *mut u8, len })
        }
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// Copies `len` bytes from `src` to the start of the file.
    ///
    /// # Safety
    /// `src` must be valid for `len` reads.
    pub unsafe fn write_from(&self, src: *const u8, len: usize) {
        assert!(len <= self.len);
        unsafe { std::ptr::copy_nonoverlapping(src, self.ptr, len) };
    }
}

impl Drop for ShmFile {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly the mapping made in `new`.
        unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.len) };
    }
}
