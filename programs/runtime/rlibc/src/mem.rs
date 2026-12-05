//! `memcpy` & co. in assembly: Rust loops here would be turned back into calls to the very
//! function being defined, and `compiler_builtins`' copies are hidden (not exported from
//! `libc.so`). `rep movsb`/`stosb` are fast on CPUs with ERMS and fine elsewhere. Naked functions
//! rather than `global_asm!` so rustc knows them and exports them from the `cdylib` (libc.so).
use core::ffi::{c_int, c_void};

#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(_d: *mut c_void, _s: *const c_void, _n: usize) -> *mut c_void {
    core::arch::naked_asm!(
        "mov rax, rdi",
        "mov rcx, rdx",
        "rep movsb",
        "ret",
    )
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(_d: *mut c_void, _s: *const c_void, _n: usize) -> *mut c_void {
    core::arch::naked_asm!(
        "mov rax, rdi",
        "mov rcx, rdx",
        "cmp rdi, rsi",
        "jbe 2f",
        "lea r8, [rsi + rdx]",
        "cmp rdi, r8",
        "jae 2f",
        "lea rdi, [rdi + rdx - 1]",
        "lea rsi, [rsi + rdx - 1]",
        "std",
        "rep movsb",
        "cld",
        "ret",
        "2:",
        "rep movsb",
        "ret",
    )
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(_d: *mut c_void, _c: c_int, _n: usize) -> *mut c_void {
    core::arch::naked_asm!(
        "mov r8, rdi",
        "mov eax, esi",
        "mov rcx, rdx",
        "rep stosb",
        "mov rax, r8",
        "ret",
    )
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(_a: *const c_void, _b: *const c_void, _n: usize) -> c_int {
    core::arch::naked_asm!(
        "xor eax, eax",
        "test rdx, rdx",
        "jz 3f",
        "4:",
        "movzx eax, byte ptr [rdi]",
        "movzx ecx, byte ptr [rsi]",
        "sub eax, ecx",
        "jnz 3f",
        "inc rdi",
        "inc rsi",
        "dec rdx",
        "jnz 4b",
        "3:",
        "ret",
    )
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bcmp(_a: *const c_void, _b: *const c_void, _n: usize) -> c_int {
    core::arch::naked_asm!(
        "jmp {f}",
        f = sym memcmp,
    )
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strlen(_s: *const core::ffi::c_char) -> usize {
    core::arch::naked_asm!(
        "mov rsi, rdi",
        "xor eax, eax",
        "mov rcx, -1",
        "repne scasb",
        "mov rax, rdi",
        "sub rax, rsi",
        "dec rax",
        "ret",
    )
}
