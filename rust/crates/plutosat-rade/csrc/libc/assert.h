/* Minimal libc headers for the wasm32-unknown-unknown build of RADE (no
   wasi-libc / emscripten needed). The functions are implemented in
   ../libc_shim.c, the maths functions by Rust's compiler-builtins (musl's
   libm), and malloc & co. by src/lib.rs on top of Rust's allocator. */
#ifndef PLUTOSAT_ASSERT_H
#define PLUTOSAT_ASSERT_H
#ifdef NDEBUG
#define assert(x) ((void)0)
#else
#define assert(x) ((x) ? (void)0 : __builtin_trap())
#endif
#endif
