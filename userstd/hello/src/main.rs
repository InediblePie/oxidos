fn main() {
    println!("hello from std! args = {:?}", std::env::args().collect::<Vec<_>>());
}
