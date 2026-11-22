//! The HTTPS front's Rust side: one BearSSL server per connection
//! (tls/front.c), pumped from the poll loop. Socket bytes go in and come out
//! encrypted; between, the core reads and writes plain HTTP as on any other
//! connection, and never knows. This is the whole "reverse proxy".

use alloc::vec::Vec;

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

extern "C" {
    fn front_size() -> usize;
    fn front_init(f: *mut Raw, cert: *const u8, cert_len: usize, key: *const u8, key_len: usize, host: *const u8, seed: *const u8, seed_len: usize);
    fn front_feed(f: *mut Raw, input: *const u8, n: usize) -> usize;
    fn front_drain(f: *mut Raw, out: *mut u8, cap: usize) -> usize;
    fn front_read(f: *mut Raw, out: *mut u8, cap: usize) -> usize;
    fn front_write(f: *mut Raw, input: *const u8, n: usize) -> usize;
    fn front_state(f: *mut Raw) -> u32;
    fn front_close(f: *mut Raw);
}

/// The engine has closed (cleanly or not).
pub const CLOSED: u32 = 1;
/// It has records for the socket.
pub const SENDREC: u32 = 2;
/// It takes records from the socket.
pub const RECVREC: u32 = 4;

/// What every connection is served with: the certificate and key from the
/// bundle, and the name clients must ask for.
#[derive(Clone, Copy)]
pub struct Identity {
    pub cert: &'static [u8],
    pub key: &'static [u8],
    /// NUL-terminated; empty (just the NUL) serves any name.
    pub host: &'static [u8],
}

pub struct Front {
    /// BearSSL's context and record buffer (~13 KB), 8-byte aligned, and
    /// never moved: it holds pointers into itself.
    mem: Vec<u64>,
}

impl Front {
    /// The bytes one connection's engine takes.
    pub fn size() -> usize {
        unsafe { front_size() }
    }

    /// An engine, or none if the heap has no room for it.
    pub fn new(id: Identity, seed: &[u8; 32]) -> Option<Self> {
        let words = Self::size().div_ceil(8);
        let mut mem = Vec::new();
        mem.try_reserve_exact(words).ok()?;
        mem.resize(words, 0u64);
        unsafe {
            front_init(mem.as_mut_ptr().cast(), id.cert.as_ptr(), id.cert.len(), id.key.as_ptr(), id.key.len(), id.host.as_ptr(), seed.as_ptr(), seed.len());
        }
        Some(Self { mem })
    }

    fn raw(&mut self) -> *mut Raw {
        self.mem.as_mut_ptr().cast()
    }

    /// Socket bytes in; how many the engine took.
    pub fn feed(&mut self, input: &[u8]) -> usize {
        unsafe { front_feed(self.raw(), input.as_ptr(), input.len()) }
    }

    /// Records for the socket, into `out`; how many.
    pub fn drain(&mut self, out: &mut [u8]) -> usize {
        unsafe { front_drain(self.raw(), out.as_mut_ptr(), out.len()) }
    }

    /// Decrypted bytes for the core.
    pub fn read(&mut self, out: &mut [u8]) -> usize {
        unsafe { front_read(self.raw(), out.as_mut_ptr(), out.len()) }
    }

    /// The core's bytes, to encrypt and send; how many were taken.
    pub fn write(&mut self, input: &[u8]) -> usize {
        unsafe { front_write(self.raw(), input.as_ptr(), input.len()) }
    }

    pub fn state(&mut self) -> u32 {
        unsafe { front_state(self.raw()) }
    }

    pub fn close(&mut self) {
        unsafe { front_close(self.raw()) }
    }
}
