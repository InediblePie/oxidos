extern crate pm;

fn main() {
    let n: u32 = pm::answer!();
    println!("proc-macro ok: {}", n);
}
