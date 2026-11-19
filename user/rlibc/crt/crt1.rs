//! `crt1.o`, the entry point of C programs (compiled on its own with `rustc --emit obj`, see
//! xtask `build_rlibc`; no C compiler needed). The kernel or the interpreter enters with
//! rdi=argc rsi=argv rdx=envp rcx=&StartInfo; `__libc_start(main, argc, argv, envp, info)`
//! does the rest. `__dso_handle` identifies the program for `__cxa_atexit`.
#![no_std]

core::arch::global_asm!(
    ".text",
    ".globl _start",
    ".type _start,@function",
    "_start:",
    "xor ebp, ebp",
    "mov r8, rcx",
    "mov rcx, rdx",
    "mov rdx, rsi",
    "mov rsi, rdi",
    "lea rdi, [rip + main]",
    "and rsp, -16",
    "call __libc_start@PLT",
    "ud2",
    ".data",
    ".globl __dso_handle",
    ".hidden __dso_handle",
    ".p2align 3",
    "__dso_handle:",
    ".quad 0",
    ".section .note.GNU-stack,\"\",@progbits",
);
