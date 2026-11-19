// rustc-test: a program that does not compile. rustc must report the error and exit with 1
// (a FatalError unwinds out of the compiler; that needs a working unwinder).
fn main() {
    let x: u32 = "not a number";
    println!("{x}");
}
