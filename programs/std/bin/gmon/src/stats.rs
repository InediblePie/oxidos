//! Reading the kernel's counters in `/sys` and turning two readings into rates.

/// The value of a `key value` line.
pub fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix([' ', ':'])).map(str::trim)
}

pub fn number(text: &str, key: &str) -> Option<u64> {
    value(text, key)?.parse().ok()
}

/// One processor of `/sys/cpustat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Processor {
    pub busy_ns: u64,
    pub idle_ns: u64,
    pub mhz: Option<u32>,
    pub temp_c: Option<u32>,
}

pub fn processors(cpustat: &str) -> Vec<Processor> {
    cpustat
        .lines()
        .filter_map(|l| l.strip_prefix("cpu "))
        .map(|l| {
            let mut p = Processor::default();
            let mut words = l.split_whitespace().skip(1);
            while let (Some(key), Some(v)) = (words.next(), words.next()) {
                match key {
                    "busy_ns" => p.busy_ns = v.parse().unwrap_or(0),
                    "idle_ns" => p.idle_ns = v.parse().unwrap_or(0),
                    "mhz" => p.mhz = v.parse().ok(),
                    "temp_c" => p.temp_c = v.parse().ok(),
                    _ => {}
                }
            }
            p
        })
        .collect()
}

/// The share of the time between two readings that the processor worked, 0 to 1.
pub fn load(before: Processor, now: Processor) -> f32 {
    let busy = now.busy_ns.saturating_sub(before.busy_ns);
    let total = busy + now.idle_ns.saturating_sub(before.idle_ns);
    busy as f32 / total.max(1) as f32
}

/// Watts, from an energy counter in microjoules read `seconds` apart. `None` when the counter
/// started again from zero in between.
pub fn watts(before: u64, now: u64, seconds: f64) -> Option<f64> {
    (now >= before && seconds > 0.0).then(|| (now - before) as f64 / 1e6 / seconds)
}

/// A line of `/sys/procstat`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub uid: u32,
    pub threads: u32,
    pub cpu_ns: u64,
    pub rss_kib: u64,
    pub virtual_kib: u64,
    pub zombie: bool,
    pub name: String,
}

pub fn processes(procstat: &str) -> Vec<Process> {
    procstat
        .lines()
        .skip(1)
        .filter_map(|l| {
            let mut f = l.splitn(9, ' ');
            let mut number = || f.next()?.parse::<u64>().ok();
            let (pid, parent, uid, threads) = (number()? as u32, number()? as u32, number()? as u32, number()? as u32);
            let (cpu_ns, rss_kib, virtual_kib) = (number()?, number()?, number()?);
            let zombie = f.next()? == "zombie";
            let name = f.next()?.to_string();
            Some(Process { pid, parent, uid, threads, cpu_ns, rss_kib, virtual_kib, zombie, name })
        })
        .collect()
}

/// The name of user `uid` in `/etc/passwd`, or the number.
pub fn user_name(passwd: &str, uid: u32) -> String {
    passwd
        .lines()
        .find_map(|l| {
            let mut f = l.split(':');
            let name = f.next()?;
            (f.nth(1)?.parse() == Ok(uid)).then(|| name.to_string())
        })
        .unwrap_or_else(|| uid.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processors_and_their_load() {
        let text = "brand X\ncpus 2\ncpu 0 busy_ns 100 idle_ns 300 mhz 1900 temp_c 51\ncpu 1 busy_ns 0 idle_ns 5\n";
        let all = processors(text);
        assert_eq!(all[0], Processor { busy_ns: 100, idle_ns: 300, mhz: Some(1900), temp_c: Some(51) });
        assert_eq!(all[1].mhz, None);
        assert_eq!(load(Processor::default(), all[0]), 0.25);
        assert_eq!(value(text, "brand"), Some("X"));
        assert_eq!(number(text, "cpus"), Some(2));
    }

    #[test]
    fn process_lines() {
        let all = processes("PID PPID UID THREADS CPU_NS RSS_KIB VM_KIB STATE NAME\n7 1 0 3 5000 120 900 running my program\n8 7 1000 0 1 0 0 zombie sh\nnonsense\n");
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].pid, all[0].threads, all[0].name.as_str(), all[0].zombie), (7, 3, "my program", false));
        assert!(all[1].zombie);
        assert_eq!(user_name("root:x:0:0:r:/root:/bin/sh\ntest:x:1000:1000::/home/test:/bin/sh\n", 1000), "test");
        assert_eq!(user_name("", 3), "3");
    }

    #[test]
    fn power_from_energy() {
        assert_eq!(watts(1_000_000, 4_000_000, 2.0), Some(1.5));
        assert_eq!(watts(5, 1, 1.0), None);
    }
}
