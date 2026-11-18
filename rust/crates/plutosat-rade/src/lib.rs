//! # plutosat-rade
//!
//! RADE V1 (the FreeDV 2.0 radio autoencoder, `freedv/rade_c`) and opus's
//! FARGAN vocoder / LPCNet feature extractor, compiled to WebAssembly for
//! the station web UI, and (feature `native`) for plutosatd's recorder:
//! [`native`]. The C code (`csrc/rade_wasm.c` and the sources
//! `fetch-sources.sh` downloads) is built by `build.rs` with clang for
//! `wasm32-unknown-unknown`; this crate adds what the C code needs from a
//! libc and has no wasi-libc / emscripten for: `malloc` & co. (Rust's
//! allocator). The maths functions come from Rust's compiler-builtins.
//!
//! The JavaScript side is `js/rade.js` (the module wrapper) and
//! `js/rade-worker.js`. On other targets without `native` this crate is
//! empty.

#[cfg(all(feature = "native", not(target_arch = "wasm32")))]
pub mod native;

#[cfg(target_arch = "wasm32")]
mod libc_alloc {
    use std::alloc::{alloc, dealloc, realloc as re, Layout};

    // Every block carries its size in a 16-byte header (16: the alignment
    // malloc guarantees, enough for v128).
    const HDR: usize = 16;

    unsafe fn layout(size: usize) -> Layout {
        Layout::from_size_align_unchecked(size + HDR, HDR)
    }

    #[no_mangle]
    pub unsafe extern "C" fn malloc(size: usize) -> *mut u8 {
        let p = alloc(layout(size));
        if p.is_null() {
            return p;
        }
        (p as *mut usize).write(size);
        p.add(HDR)
    }

    #[no_mangle]
    pub unsafe extern "C" fn calloc(n: usize, size: usize) -> *mut u8 {
        let Some(total) = n.checked_mul(size) else {
            return std::ptr::null_mut();
        };
        let p = malloc(total);
        if !p.is_null() {
            p.write_bytes(0, total);
        }
        p
    }

    #[no_mangle]
    pub unsafe extern "C" fn free(p: *mut u8) {
        if p.is_null() {
            return;
        }
        let base = p.sub(HDR);
        dealloc(base, layout((base as *const usize).read()));
    }

    #[no_mangle]
    pub unsafe extern "C" fn realloc(p: *mut u8, size: usize) -> *mut u8 {
        if p.is_null() {
            return malloc(size);
        }
        let base = p.sub(HDR);
        let old = (base as *const usize).read();
        let q = re(base, layout(old), size + HDR);
        if q.is_null() {
            return q;
        }
        (q as *mut usize).write(size);
        q.add(HDR)
    }
}
