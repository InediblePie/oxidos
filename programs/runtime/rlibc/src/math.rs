//! `<math.h>` over the pure-Rust `libm` crate (double and `f`-suffixed float versions).
use core::ffi::{c_double, c_float, c_int};

macro_rules! unary {
    ($($name:ident / $namef:ident => $f:path, $ff:path),* $(,)?) => {$(
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(x: c_double) -> c_double { $f(x) }
        #[unsafe(no_mangle)]
        pub extern "C" fn $namef(x: c_float) -> c_float { $ff(x) }
    )*};
}
macro_rules! binary {
    ($($name:ident / $namef:ident => $f:path, $ff:path),* $(,)?) => {$(
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(x: c_double, y: c_double) -> c_double { $f(x, y) }
        #[unsafe(no_mangle)]
        pub extern "C" fn $namef(x: c_float, y: c_float) -> c_float { $ff(x, y) }
    )*};
}

unary! {
    sin / sinf => libm::sin, libm::sinf,
    cos / cosf => libm::cos, libm::cosf,
    tan / tanf => libm::tan, libm::tanf,
    asin / asinf => libm::asin, libm::asinf,
    acos / acosf => libm::acos, libm::acosf,
    atan / atanf => libm::atan, libm::atanf,
    sinh / sinhf => libm::sinh, libm::sinhf,
    cosh / coshf => libm::cosh, libm::coshf,
    tanh / tanhf => libm::tanh, libm::tanhf,
    exp / expf => libm::exp, libm::expf,
    exp2 / exp2f => libm::exp2, libm::exp2f,
    expm1 / expm1f => libm::expm1, libm::expm1f,
    log / logf => libm::log, libm::logf,
    log2 / log2f => libm::log2, libm::log2f,
    log10 / log10f => libm::log10, libm::log10f,
    log1p / log1pf => libm::log1p, libm::log1pf,
    sqrt / sqrtf => libm::sqrt, libm::sqrtf,
    cbrt / cbrtf => libm::cbrt, libm::cbrtf,
    fabs / fabsf => libm::fabs, libm::fabsf,
    floor / floorf => libm::floor, libm::floorf,
    ceil / ceilf => libm::ceil, libm::ceilf,
    trunc / truncf => libm::trunc, libm::truncf,
    round / roundf => libm::round, libm::roundf,
    rint / rintf => libm::rint, libm::rintf,
}

binary! {
    pow / powf => libm::pow, libm::powf,
    atan2 / atan2f => libm::atan2, libm::atan2f,
    fmod / fmodf => libm::fmod, libm::fmodf,
    hypot / hypotf => libm::hypot, libm::hypotf,
    copysign / copysignf => libm::copysign, libm::copysignf,
    fmin / fminf => libm::fmin, libm::fminf,
    fmax / fmaxf => libm::fmax, libm::fmaxf,
}

#[unsafe(no_mangle)]
pub extern "C" fn ldexp(x: c_double, e: c_int) -> c_double {
    libm::scalbn(x, e)
}
#[unsafe(no_mangle)]
pub extern "C" fn scalbn(x: c_double, e: c_int) -> c_double {
    libm::scalbn(x, e)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn frexp(x: c_double, e: *mut c_int) -> c_double {
    let (m, ex) = libm::frexp(x);
    // SAFETY: caller's out-pointer.
    unsafe { *e = ex };
    m
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn modf(x: c_double, ip: *mut c_double) -> c_double {
    let (f, i) = libm::modf(x);
    // SAFETY: caller's out-pointer.
    unsafe { *ip = i };
    f
}
#[unsafe(no_mangle)]
pub extern "C" fn lround(x: c_double) -> i64 {
    libm::round(x) as i64
}
#[unsafe(no_mangle)]
pub extern "C" fn lrint(x: c_double) -> i64 {
    libm::rint(x) as i64
}

unary! {
    asinh / asinhf => libm::asinh, libm::asinhf,
    acosh / acoshf => libm::acosh, libm::acoshf,
    atanh / atanhf => libm::atanh, libm::atanhf,
    j0 / j0f => libm::j0, libm::j0f,
    j1 / j1f => libm::j1, libm::j1f,
    y0 / y0f => libm::y0, libm::y0f,
    y1 / y1f => libm::y1, libm::y1f,
    erf / erff => libm::erf, libm::erff,
    erfc / erfcf => libm::erfc, libm::erfcf,
    tgamma / tgammaf => libm::tgamma, libm::tgammaf,
    lgamma / lgammaf => libm::lgamma, libm::lgammaf,
    nearbyint / nearbyintf => libm::rint, libm::rintf,
}

binary! {
    remainder / remainderf => libm::remainder, libm::remainderf,
    nextafter / nextafterf => libm::nextafter, libm::nextafterf,
    fdim / fdimf => libm::fdim, libm::fdimf,
}

#[unsafe(no_mangle)]
pub extern "C" fn fma(x: c_double, y: c_double, z: c_double) -> c_double {
    libm::fma(x, y, z)
}
#[unsafe(no_mangle)]
pub extern "C" fn fmaf(x: c_float, y: c_float, z: c_float) -> c_float {
    libm::fmaf(x, y, z)
}
#[unsafe(no_mangle)]
pub extern "C" fn scalbnf(x: c_float, e: c_int) -> c_float {
    libm::scalbnf(x, e)
}
#[unsafe(no_mangle)]
pub extern "C" fn ilogb(x: c_double) -> c_int {
    libm::ilogb(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn ilogbf(x: c_float) -> c_int {
    libm::ilogbf(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn llround(x: c_double) -> i64 {
    libm::round(x) as i64
}
#[unsafe(no_mangle)]
pub extern "C" fn lroundf(x: c_float) -> i64 {
    libm::roundf(x) as i64
}
#[unsafe(no_mangle)]
pub extern "C" fn llroundf(x: c_float) -> i64 {
    libm::roundf(x) as i64
}
#[unsafe(no_mangle)]
pub extern "C" fn llrint(x: c_double) -> i64 {
    libm::rint(x) as i64
}
#[unsafe(no_mangle)]
pub extern "C" fn lrintf(x: c_float) -> i64 {
    libm::rintf(x) as i64
}
#[unsafe(no_mangle)]
pub extern "C" fn llrintf(x: c_float) -> i64 {
    libm::rintf(x) as i64
}

// ---- <fenv.h> over MXCSR (SSE only; x87 exceptions are not tracked) ----

fn mxcsr() -> u32 {
    let mut v = 0u32;
    // SAFETY: stmxcsr stores 4 bytes.
    unsafe { core::arch::asm!("stmxcsr [{}]", in(reg) &mut v, options(nostack)) };
    v
}
fn set_mxcsr(v: u32) {
    // SAFETY: only exception flags and the rounding mode are changed by callers.
    unsafe { core::arch::asm!("ldmxcsr [{}]", in(reg) &v, options(nostack)) };
}
#[unsafe(no_mangle)]
pub extern "C" fn feclearexcept(m: c_int) -> c_int {
    set_mxcsr(mxcsr() & !(m as u32 & 0x3f));
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn fetestexcept(m: c_int) -> c_int {
    (mxcsr() & m as u32 & 0x3f) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn feraiseexcept(m: c_int) -> c_int {
    set_mxcsr(mxcsr() | (m as u32 & 0x3f));
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn fegetround() -> c_int {
    (mxcsr() & 0x6000) as c_int >> 3
}
#[unsafe(no_mangle)]
pub extern "C" fn fesetround(r: c_int) -> c_int {
    if r & !0xc00 != 0 {
        return 1;
    }
    set_mxcsr(mxcsr() & !0x6000 | (r as u32) << 3);
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn fegetenv(e: *mut u32) -> c_int {
    // SAFETY: caller passes an fenv_t.
    unsafe { *e = mxcsr() };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn fesetenv(e: *const u32) -> c_int {
    // SAFETY: caller passes an fenv_t (or FE_DFL_ENV = -1).
    let v = if e as isize == -1 { 0x1f80 } else { unsafe { *e } };
    set_mxcsr(v);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn logb(x: c_double) -> c_double {
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    if x.is_nan() {
        return x;
    }
    libm::ilogb(x) as c_double
}
#[unsafe(no_mangle)]
pub extern "C" fn logbf(x: c_float) -> c_float {
    logb(x as c_double) as c_float
}
#[unsafe(no_mangle)]
pub extern "C" fn scalbln(x: c_double, e: i64) -> c_double {
    libm::scalbn(x, e.clamp(-100000, 100000) as c_int)
}
