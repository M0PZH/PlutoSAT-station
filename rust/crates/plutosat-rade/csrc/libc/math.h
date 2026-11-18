#ifndef PLUTOSAT_MATH_H
#define PLUTOSAT_MATH_H
/* float/double maths: sqrt, fabs, floor, ceil, trunc, rint are wasm
   instructions (clang builtins); the rest link to compiler-builtins. */
#define M_PI 3.14159265358979323846
#define M_SQRT2 1.41421356237309504880
#define M_LN2 0.69314718055994530942
#define M_LN10 2.30258509299404568402
#define HUGE_VAL (__builtin_huge_val())
#define HUGE_VALF (__builtin_huge_valf())
#define INFINITY (__builtin_inff())
#define NAN (__builtin_nanf(""))
#define isnan(x) __builtin_isnan(x)
#define isinf(x) __builtin_isinf(x)
#define isfinite(x) __builtin_isfinite(x)
#define signbit(x) __builtin_signbit(x)
#define fpclassify(x) __builtin_fpclassify(0, 1, 4, 3, 2, x)

#define PLUTOSAT_M1(n) double n(double); float n##f(float);
#define PLUTOSAT_M2(n) double n(double, double); float n##f(float, float);
PLUTOSAT_M1(sqrt) PLUTOSAT_M1(fabs) PLUTOSAT_M1(floor) PLUTOSAT_M1(ceil) PLUTOSAT_M1(trunc)
PLUTOSAT_M1(rint) PLUTOSAT_M1(round) PLUTOSAT_M1(exp) PLUTOSAT_M1(exp2) PLUTOSAT_M1(expm1)
PLUTOSAT_M1(log) PLUTOSAT_M1(log2) PLUTOSAT_M1(log10) PLUTOSAT_M1(log1p)
PLUTOSAT_M1(sin) PLUTOSAT_M1(cos) PLUTOSAT_M1(tan) PLUTOSAT_M1(asin) PLUTOSAT_M1(acos) PLUTOSAT_M1(atan)
PLUTOSAT_M1(sinh) PLUTOSAT_M1(cosh) PLUTOSAT_M1(tanh) PLUTOSAT_M1(cbrt)
PLUTOSAT_M2(pow) PLUTOSAT_M2(atan2) PLUTOSAT_M2(fmod) PLUTOSAT_M2(hypot) PLUTOSAT_M2(fmin) PLUTOSAT_M2(fmax)
PLUTOSAT_M2(copysign)
#undef PLUTOSAT_M1
#undef PLUTOSAT_M2
double ldexp(double, int); float ldexpf(float, int);
double frexp(double, int *); float frexpf(float, int *);
static inline long lrint(double x) { return (long)__builtin_rint(x); }
static inline long lrintf(float x) { return (long)__builtin_rintf(x); }
static inline long lround(double x) { return (long)__builtin_round(x); }
static inline long lroundf(float x) { return (long)__builtin_roundf(x); }
#endif
