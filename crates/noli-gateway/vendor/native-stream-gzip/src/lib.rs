//! Private, bundled zlib-ng streaming gzip. No system zlib selection or ABI
//! layout assumptions cross this safe API. See ../PROVENANCE.md.
use std::{ffi::{c_int, c_void}, ptr::NonNull};

unsafe extern "C" {
    fn noli_stream_gzip_new(level: c_int) -> *mut c_void;
    fn noli_stream_gzip_step(
        encoder: *mut c_void, input: *const u8, input_length: u32,
        output: *mut u8, output_length: u32, finish: c_int,
        consumed: *mut u32, written: *mut u32,
    ) -> c_int;
    fn noli_stream_gzip_free(encoder: *mut c_void);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error;

/// Construct and use inside the blocking worker. The input borrow remains
/// immutable for the encoder's entire lifetime; the C stream never owns it.
/// Each step is a synchronous native call, not individually interruptible.
pub struct Encoder<'a> {
    native: NonNull<c_void>,
    remaining: &'a [u8],
    output: Vec<u8>,
    logical_capacity: usize,
    output_limit: usize,
    finished: bool,
    failed: bool,
}

impl<'a> Encoder<'a> {
    pub fn new(input: &'a [u8], level: u32) -> Result<Self, Error> {
        if !(1..=9).contains(&level) { return Err(Error); }
        // A conservative bound for default-strategy DEFLATE expansion, with
        // headroom for native geometric output growth. No input-sized scratch
        // copy or worst-case allocation is made up front.
        let output_limit = input.len().checked_add(input.len() / 8)
            .and_then(|n| n.checked_add(256))
            .and_then(|n| n.checked_mul(2))
            .and_then(|n| n.checked_add(65_536)).ok_or(Error)?;
        // SAFETY: C allocates and initializes an opaque stream, or returns null.
        let native = NonNull::new(unsafe { noli_stream_gzip_new(level as c_int) }).ok_or(Error)?;
        Ok(Self { native, remaining: input, output: Vec::new(), logical_capacity: 0,
            output_limit, finished: false, failed: false })
    }

    /// Supply all remaining input (up to u32::MAX) and Z_FINISH when it fits.
    /// Output starts at 64 KiB and doubles only when full, matching the native
    /// request spill-vector sequence. Returns true only at Z_STREAM_END.
    pub fn step(&mut self) -> Result<bool, Error> {
        if self.failed || self.finished { return Err(Error); }
        let result = self.step_inner();
        if result.is_err() { self.failed = true; }
        result
    }

    fn step_inner(&mut self) -> Result<bool, Error> {
        let length = self.output.len();
        if length == self.logical_capacity {
            let capacity = self.logical_capacity.checked_mul(2).ok_or(Error)?.max(65_536);
            if capacity > self.output_limit { return Err(Error); }
            self.output.try_reserve_exact(capacity - length).map_err(|_| Error)?;
            self.logical_capacity = capacity;
        }
        let input_length = self.remaining.len().min(u32::MAX as usize) as u32;
        let output_length = (self.logical_capacity - length).min(u32::MAX as usize) as u32;
        let finish = c_int::from(self.remaining.len() <= u32::MAX as usize);
        let mut consumed = 0;
        let mut written = 0;
        // SAFETY: the immutable input and exclusive spare capacity live through
        // this call. Both lengths are clamped to their respective slice bounds.
        // The C adapter clears borrowed pointers before returning. Only the
        // reported, initialized output prefix is published below.
        let status = unsafe {
            noli_stream_gzip_step(self.native.as_ptr(), self.remaining.as_ptr(), input_length,
                self.output.spare_capacity_mut().as_mut_ptr().cast(), output_length,
                finish, &mut consumed, &mut written)
        };
        if consumed > input_length || written > output_length { return Err(Error); }
        // SAFETY: C reports exactly the initialized prefix of the bounded
        // output slice. No references into the vector survive this operation.
        unsafe { self.output.set_len(length + written as usize); }
        self.remaining = &self.remaining[consumed as usize..];
        match status {
            1 if self.remaining.is_empty() => { self.finished = true; Ok(true) }
            0 if consumed != 0 || written != 0 => Ok(false),
            _ => Err(Error),
        }
    }

    pub fn into_output(mut self) -> Result<Vec<u8>, Error> {
        if !self.finished || self.failed { return Err(Error); }
        Ok(std::mem::take(&mut self.output))
    }
}

impl Drop for Encoder<'_> {
    fn drop(&mut self) {
        // SAFETY: this unique, successfully initialized C stream is destroyed
        // exactly once on success, allocation error, cancellation, or unwind.
        unsafe { noli_stream_gzip_free(self.native.as_ptr()); }
    }
}
