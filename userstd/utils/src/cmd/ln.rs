pub fn main() {
    let mut symbolic = false;
    let mut a: Vec<String> = Vec::new();
    for x in std::env::args().skip(1) {
        if x == "-s" {
            symbolic = true
        } else {
            a.push(x)
        }
    }
    if a.len() != 2 {
        eprintln!("usage: ln [-s] TARGET LINK");
        std::process::exit(2);
    }
    let dst = utils::target_path(&a[0], &a[1]);
    let r = if symbolic { std::os::rustos::fs::symlink(&a[0], &dst) } else { std::fs::hard_link(&a[0], &dst) };
    if let Err(e) = r {
        eprintln!("ln: {}", utils::msg(&e));
        std::process::exit(1);
    }
}
