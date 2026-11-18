/* PlutoSAT: opus's int8 matrix-vector products (dnn/vec.h, the generic C
   cgemv8x4 / sparse_cgemv8x4) with wasm SIMD128. Included by opus's vec.h
   in place of its generic versions when compiling for wasm with SIMD (see
   opus-vec-wasm.diff, applied by fetch-sources.sh).

   Same arithmetic as the generic C: the input is quantised to signed 8 bits
   (round(127 x)), the products are summed and scaled per row. The sums are
   exact here (int32); the generic C sums in float, which is exact up to
   2^24, so the two agree except for sums beyond that, which the trained
   weights don't reach in practice. About 70 % of the RX time is spent here;
   the SIMD version is several times faster than the scalar loop. */
#ifndef PLUTOSAT_RADE_VEC_WASM_H
#define PLUTOSAT_RADE_VEC_WASM_H
#include <wasm_simd128.h>

static inline void plutosat_quant8(opus_int8 *x, const float *_x, int cols)
{
   int i;
   for (i=0;i<cols;i++) x[i] = (int)floor(.5+127*_x[i]);
}

/* one 8-row x 4-column block: acc01 += rows 0,1 ... (pairs of partial sums) */
#define PLUTOSAT_BLOCK8x4(w, xq) do { \
      int32_t xi_; memcpy(&xi_, (xq), 4); \
      v128_t x16_ = wasm_i16x8_extend_low_i8x16(wasm_i32x4_splat(xi_)); \
      v128_t w0_ = wasm_v128_load(w); \
      v128_t w1_ = wasm_v128_load((w)+16); \
      a01 = wasm_i32x4_add(a01, wasm_i32x4_dot_i16x8(wasm_i16x8_extend_low_i8x16(w0_), x16_)); \
      a23 = wasm_i32x4_add(a23, wasm_i32x4_dot_i16x8(wasm_i16x8_extend_high_i8x16(w0_), x16_)); \
      a45 = wasm_i32x4_add(a45, wasm_i32x4_dot_i16x8(wasm_i16x8_extend_low_i8x16(w1_), x16_)); \
      a67 = wasm_i32x4_add(a67, wasm_i32x4_dot_i16x8(wasm_i16x8_extend_high_i8x16(w1_), x16_)); \
   } while (0)

/* rows i..i+7 = pairwise sums of a01..a67, times scale */
static inline void plutosat_store8(float *out, const float *scale, v128_t a01, v128_t a23, v128_t a45, v128_t a67)
{
   v128_t s0 = wasm_i32x4_add(wasm_i32x4_shuffle(a01, a23, 0, 2, 4, 6), wasm_i32x4_shuffle(a01, a23, 1, 3, 5, 7));
   v128_t s1 = wasm_i32x4_add(wasm_i32x4_shuffle(a45, a67, 0, 2, 4, 6), wasm_i32x4_shuffle(a45, a67, 1, 3, 5, 7));
   wasm_v128_store(out, wasm_f32x4_mul(wasm_f32x4_convert_i32x4(s0), wasm_v128_load(scale)));
   wasm_v128_store(out+4, wasm_f32x4_mul(wasm_f32x4_convert_i32x4(s1), wasm_v128_load(scale+4)));
}

static inline void sparse_cgemv8x4(float *out, const opus_int8 *w, const int *idx, const float *scale, int rows, int cols, const float *_x)
{
   int i, j;
   opus_int8 x[MAX_INPUTS];
   plutosat_quant8(x, _x, cols);
   for (i=0;i<rows;i+=8)
   {
      int colblocks = *idx++;
      v128_t a01 = wasm_i32x4_splat(0), a23 = a01, a45 = a01, a67 = a01;
      for (j=0;j<colblocks;j++)
      {
         int pos = *idx++;
         PLUTOSAT_BLOCK8x4(w, &x[pos]);
         w += 32;
      }
      plutosat_store8(&out[i], &scale[i], a01, a23, a45, a67);
   }
}

static inline void cgemv8x4(float *out, const opus_int8 *w, const float *scale, int rows, int cols, const float *_x)
{
   int i, j;
   opus_int8 x[MAX_INPUTS];
   plutosat_quant8(x, _x, cols);
   for (i=0;i<rows;i+=8)
   {
      v128_t a01 = wasm_i32x4_splat(0), a23 = a01, a45 = a01, a67 = a01;
      for (j=0;j<cols;j+=4)
      {
         PLUTOSAT_BLOCK8x4(w, &x[j]);
         w += 32;
      }
      plutosat_store8(&out[i], &scale[i], a01, a23, a45, a67);
   }
}
#endif
