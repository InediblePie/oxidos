#![no_std]
#![no_main]

use libsys::{Args, println};

fn main(args: Args) -> i32 {
    println!("hello from userspace! pid {}, argc {}", libsys::getpid(), args.len());
    for (i, a) in args.iter().enumerate() {
        println!("  argv[{i}] = {a}");
    }
    42
}

libsys::entry!(main);
