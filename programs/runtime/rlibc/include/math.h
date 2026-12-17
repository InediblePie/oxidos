#ifndef _MATH_H
#define _MATH_H
#ifdef __cplusplus
extern "C" {
#endif
#define M_PI 3.14159265358979323846
#define M_E 2.7182818284590452354
#define HUGE_VAL (__builtin_huge_val())
#define INFINITY (__builtin_inff())
#define NAN (__builtin_nanf(""))
#define FP_ILOGB0 (-2147483647 - 1)
#define FP_ILOGBNAN (-2147483647 - 1)
#define FP_NAN 0
#define FP_INFINITE 1
#define FP_ZERO 2
#define FP_SUBNORMAL 3
#define FP_NORMAL 4
#define fpclassify(x) __builtin_fpclassify(FP_NAN, FP_INFINITE, FP_NORMAL, FP_SUBNORMAL, FP_ZERO, x)
#define isnormal(x) __builtin_isnormal(x)
#define isgreater(a, b) __builtin_isgreater(a, b)
#define isgreaterequal(a, b) __builtin_isgreaterequal(a, b)
#define isless(a, b) __builtin_isless(a, b)
#define islessequal(a, b) __builtin_islessequal(a, b)
#define islessgreater(a, b) __builtin_islessgreater(a, b)
#define isunordered(a, b) __builtin_isunordered(a, b)
#define M_LN2 0.693147180559945309417
#define M_LN10 2.30258509299404568402
#define M_LOG2E 1.4426950408889634074
#define M_LOG10E 0.43429448190325182765
#define M_PI_2 1.57079632679489661923
#define M_PI_4 0.78539816339744830962
#define M_SQRT2 1.41421356237309504880
#define HUGE_VALF (__builtin_huge_valf())
#define isnan(x) __builtin_isnan(x)
#define isinf(x) __builtin_isinf(x)
#define isfinite(x) __builtin_isfinite(x)
#define signbit(x) __builtin_signbit(x)
#define _M1(n) double n(double); float n##f(float);
#define _M2(n) double n(double, double); float n##f(float, float);
_M1(sin) _M1(cos) _M1(tan) _M1(asin) _M1(acos) _M1(atan) _M1(sinh) _M1(cosh) _M1(tanh)
_M1(exp) _M1(exp2) _M1(expm1) _M1(log) _M1(log2) _M1(log10) _M1(log1p)
_M1(sqrt) _M1(cbrt) _M1(fabs) _M1(floor) _M1(ceil) _M1(round) _M1(trunc) _M1(rint)
_M2(pow) _M2(atan2) _M2(fmod) _M2(hypot) _M2(fmin) _M2(fmax) _M2(copysign)
_M1(asinh) _M1(acosh) _M1(atanh) _M1(erf) _M1(erfc) _M1(tgamma) _M1(lgamma) _M1(nearbyint)
/* Bessel functions (XSI). */
_M1(j0) _M1(j1) _M1(y0) _M1(y1)
_M2(remainder) _M2(nextafter) _M2(fdim)
double fma(double, double, double); float fmaf(float, float, float);
double scalbn(double, int); float scalbnf(float, int);
int ilogb(double); int ilogbf(float);
long lround(double); long long llround(double); long lroundf(float); long long llroundf(float);
long lrint(double); long long llrint(double); long lrintf(float); long long llrintf(float);
double ldexp(double, int);
double frexp(double, int *);
double modf(double, double *);
double logb(double); float logbf(float);

/* long double: the C library is written in Rust, which has no 80-bit type, so these compute in
 * double precision. */
#define _L1(n) static __inline__ long double n##l(long double x) { return (long double)n((double)x); }
#define _L2(n) static __inline__ long double n##l(long double x, long double y) { return (long double)n((double)x, (double)y); }
_L1(sin) _L1(cos) _L1(tan) _L1(asin) _L1(acos) _L1(atan) _L1(sinh) _L1(cosh) _L1(tanh)
_L1(exp) _L1(exp2) _L1(expm1) _L1(log) _L1(log2) _L1(log10) _L1(log1p) _L1(logb)
_L1(sqrt) _L1(cbrt) _L1(fabs) _L1(floor) _L1(ceil) _L1(round) _L1(trunc) _L1(rint)
_L1(asinh) _L1(acosh) _L1(atanh) _L1(erf) _L1(erfc) _L1(tgamma) _L1(lgamma) _L1(nearbyint)
_L2(pow) _L2(atan2) _L2(fmod) _L2(hypot) _L2(fmin) _L2(fmax) _L2(copysign)
_L2(remainder) _L2(nextafter) _L2(fdim)
#undef _L1
#undef _L2
static __inline__ long double fmal(long double x, long double y, long double z) { return (long double)fma((double)x, (double)y, (double)z); }
static __inline__ long double scalbnl(long double x, int e) { return (long double)scalbn((double)x, e); }
static __inline__ long double ldexpl(long double x, int e) { return (long double)ldexp((double)x, e); }
static __inline__ long double frexpl(long double x, int *e) { return (long double)frexp((double)x, e); }
static __inline__ long double modfl(long double x, long double *ip) { double i; double f = modf((double)x, &i); *ip = i; return (long double)f; }
static __inline__ int ilogbl(long double x) { return ilogb((double)x); }
static __inline__ long lroundl(long double x) { return lround((double)x); }
static __inline__ long long llroundl(long double x) { return llround((double)x); }
static __inline__ long lrintl(long double x) { return lrint((double)x); }
static __inline__ long long llrintl(long double x) { return llrint((double)x); }
#ifdef __cplusplus
}
#endif
#endif
