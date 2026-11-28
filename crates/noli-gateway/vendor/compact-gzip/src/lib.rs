//! Safe ownership boundary for the pinned, bundled libdeflate compressor.
//! No system library loading, global allocator replacement, or wire fallback.
use std::{ffi::c_void, ptr::NonNull};

unsafe extern "C" {
    fn noli_compact_alloc_compressor(level: i32) -> *mut c_void;
    fn noli_compact_free_compressor(compressor: *mut c_void);
    fn noli_compact_gzip_compress(compressor: *mut c_void, input: *const u8, input_len: usize, output: *mut u8, capacity: usize) -> usize;
}

/// A uniquely owned compressor. Concurrent calls on one instance are forbidden
/// by `&mut self`; the native state contains no thread-affine resource.
pub struct Compressor(NonNull<c_void>);
// SAFETY: libdeflate permits independent compressors on different threads.
// Ownership moves exclusively; every mutation requires &mut and Drop is unique.
unsafe impl Send for Compressor {}

impl Compressor {
    /// Returns None on allocation failure or an unsupported native level.
    pub fn new(level: i32) -> Option<Self> {
        // SAFETY: libdeflate validates the scalar level and returns null or an
        // exclusively owned initialized compressor with its matching deleter.
        NonNull::new(unsafe { noli_compact_alloc_compressor(level) }).map(Self)
    }

    /// None means output allocation failed or the native bounded writer could
    /// not fit the complete member. Partial output is never exposed.
    pub fn gzip(&mut self, input: &[u8], capacity: usize) -> Option<Vec<u8>> {
        let mut output = Vec::<u8>::new();
        output.try_reserve_exact(capacity).ok()?;
        // SAFETY: input is immutable and live for the synchronous call. The
        // output allocation has at least capacity writable bytes, does not
        // alias input, and native code only writes to it. &mut self excludes
        // concurrent use of this compressor. Pass the requested limit, not an
        // allocator-rounded capacity, so output-failure semantics stay exact.
        let written = unsafe {
            noli_compact_gzip_compress(self.0.as_ptr(), input.as_ptr(), input.len(), output.as_mut_ptr(), capacity)
        };
        if written == 0 { return None; }
        assert!(written <= capacity, "bundled compressor violated output contract");
        // SAFETY: libdeflate returns the initialized output length on success.
        unsafe { output.set_len(written); }
        Some(output)
    }
}

impl Drop for Compressor {
    fn drop(&mut self) {
        // SAFETY: new obtained this handle from the matching allocator; no
        // clone or raw handle escapes, so it is freed exactly once.
        unsafe { noli_compact_free_compressor(self.0.as_ptr()); }
    }
}
