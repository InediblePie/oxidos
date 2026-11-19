//! `free [-h]`: memory use (from `/sys/mem`), in KiB or human-readable.
use utils::{Opts, human, outln};

pub fn main() {
    let o = Opts::parse("free", &[]);
    let text = std::fs::read_to_string("/sys/mem").unwrap_or_else(|e| utils::fail("free", &utils::msg(&e)));
    let get = |k: &str| -> u64 { text.lines().find_map(|l| l.strip_prefix(k)?.trim().parse().ok()).unwrap_or(0) };
    let (total, free) = (get("total_kib"), get("free_kib"));
    let cache = get("page_cache_kib") + get("block_cache_kib") + get("tmpfs_kib");
    let used = total.saturating_sub(free).saturating_sub(cache);
    let f = |k: u64| if o.has(&["h"]) { human(k * 1024) } else { k.to_string() };
    outln(&format!("{:>8} {:>10} {:>10} {:>10} {:>10}", "", "total", "used", "free", "cache"));
    outln(&format!("{:>8} {:>10} {:>10} {:>10} {:>10}", "Mem:", f(total), f(used), f(free), f(cache)));
}
