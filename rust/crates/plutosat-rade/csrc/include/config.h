/* config.h for the RADE WebAssembly / native reference build, in place of
   the one opus's ./configure writes. The same switches as rade_c's own opus
   build (cmake/BuildOpus.cmake: ./configure --enable-osce --enable-dred on
   x86-64), whose config.h the rade_c sources also include: float build,
   FLOAT_APPROX, int8 DNN weights (DISABLE_DEBUG_FLOAT: the float copies of
   the quantised weight tables are left out). No RTCD and no intrinsics:
   generic C, auto-vectorised for wasm SIMD. */
#ifndef PLUTOSAT_RADE_CONFIG_H
#define PLUTOSAT_RADE_CONFIG_H
#define OPUS_BUILD 1
#define VAR_ARRAYS 1
#define HAVE_LRINT 1
#define HAVE_LRINTF 1
#define FLOAT_APPROX 1
#define DISABLE_DEBUG_FLOAT 1
#define ENABLE_DEEP_PLC 1
#define ENABLE_DRED 1
#define ENABLE_OSCE 1
#define PACKAGE_VERSION "plutosat-rade"
#endif
