fn main() {
    let v: Vec<u32> = (1..=5).collect();
    println!("rustc-test std ok: sum={} args={}", v.iter().sum::<u32>(), std::env::args().count());
}
