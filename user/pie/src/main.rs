//! Static-PIE test program (M17): built with `-pie`, so the kernel loads it at a random base
//! and `libsys::_start` must apply its relative relocations before `main` runs.
#![no_std]
#![no_main]

use libsys::{Args, println};

// Both tables hold absolute addresses, so they only work if the relocations were applied.
static NAMES: [&str; 3] = ["alpha", "beta", "gamma"];
static HANDLERS: [fn(u32) -> u32; 2] = [double, square];

fn double(x: u32) -> u32 {
    x * 2
}
fn square(x: u32) -> u32 {
    x * x
}

fn main(_args: Args) -> i32 {
    let base = libsys::load_base();
    let sum: usize = NAMES.iter().map(|s| s.len()).sum();
    let ok = base != 0 && sum == 14 && HANDLERS[0](21) == 42 && HANDLERS[1](7) == 49 && NAMES[1] == "beta";
    println!("base={base:#x} ok={ok}");
    if ok { 7 } else { 1 }
}

libsys::entry!(main);
