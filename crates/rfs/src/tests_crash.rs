//! Crash-injection tests: run a random workload on a [`CrashDisk`] that loses power after a
//! random number of writes, then check that the surviving image mounts, replays, passes `fsck`
//! and holds exactly one of the states the workload went through (never a state older than the
//! last successful `flush`).

use super::*;
use blockcache::{BlockCache, CrashDisk, Rng};

#[derive(Clone, PartialEq, Eq, Debug)]
enum Node {
    File { id: u32, data: Vec<u8> },
    Dir,
    Link { id: u32, target: String },
}

/// What the file system should contain: path -> node. Hard links share an id (and the data).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
struct Model {
    nodes: BTreeMap<String, Node>,
}

impl Model {
    /// Canonical form: ids replaced by the order of first appearance.
    fn canon(&self) -> Vec<(String, String)> {
        let mut ids: BTreeMap<u32, usize> = BTreeMap::new();
        let mut out = Vec::new();
        for (p, n) in &self.nodes {
            let d = match n {
                Node::Dir => "dir".into(),
                Node::File { id, data } => {
                    let k = ids.len();
                    let k = *ids.entry(*id).or_insert(k);
                    alloc::format!("file#{k} {} {:x?}", data.len(), &data[..data.len().min(16)])
                }
                Node::Link { target, .. } => alloc::format!("link {target}"),
            };
            out.push((p.clone(), d));
        }
        out
    }
}

fn dump<D: BlockDevice>(fs: &mut Rfs<D>) -> Vec<(String, String)> {
    let mut m = Model::default();
    let mut stack = vec![(String::new(), ROOT_INO)];
    while let Some((path, dir)) = stack.pop() {
        let mut i = 0;
        while let Some(e) = fs.readdir(dir, i).unwrap() {
            i += 1;
            let p = alloc::format!("{path}/{}", e.name);
            match e.kind {
                Kind::Dir => {
                    m.nodes.insert(p.clone(), Node::Dir);
                    stack.push((p, e.ino));
                }
                Kind::File => {
                    let st = fs.stat(e.ino).unwrap();
                    let mut data = vec![0u8; st.size as usize];
                    fs.read(e.ino, 0, &mut data).unwrap();
                    m.nodes.insert(p, Node::File { id: e.ino, data });
                }
                Kind::Symlink => {
                    let t = fs.readlink(e.ino).unwrap();
                    m.nodes.insert(p, Node::Link { id: e.ino, target: t });
                }
            }
        }
    }
    m.canon()
}

struct Workload {
    rng: Rng,
    model: Model,
    next_id: u32,
    names: u32,
}

fn split(path: &str) -> (&str, &str) {
    let i = path.rfind('/').unwrap();
    (&path[..i], &path[i + 1..])
}

impl Workload {
    fn new(seed: u64) -> Self {
        Workload { rng: Rng::new(seed), model: Model::default(), next_id: 1, names: 0 }
    }

    fn pick(&mut self, pred: impl Fn(&Node) -> bool) -> Option<String> {
        let c: Vec<&String> = self.model.nodes.iter().filter(|(_, n)| pred(n)).map(|(p, _)| p).collect();
        if c.is_empty() { None } else { Some(c[self.rng.below(c.len() as u64) as usize].clone()) }
    }

    fn pick_dir(&mut self) -> String {
        let mut c: Vec<String> = vec![String::new()];
        c.extend(self.model.nodes.iter().filter(|(_, n)| **n == Node::Dir).map(|(p, _)| p.clone()));
        c[self.rng.below(c.len() as u64) as usize].clone()
    }

    fn fresh_name(&mut self) -> String {
        self.names += 1;
        alloc::format!("n{}", self.names)
    }

    fn content(&mut self) -> Vec<u8> {
        let len = match self.rng.below(4) {
            0 => 1 + self.rng.below(100),
            1 => 1 + self.rng.below(5000),
            2 => 4096 * (1 + self.rng.below(3)),
            _ => 1 + self.rng.below(20000),
        } as usize;
        let tag = self.rng.next() as u8;
        (0..len).map(|i| (i as u8).wrapping_mul(7).wrapping_add(tag)).collect()
    }

    fn resolve<D: BlockDevice>(fs: &mut Rfs<D>, path: &str) -> Result<Ino> {
        let mut ino = ROOT_INO;
        for c in path.split('/').filter(|c| !c.is_empty()) {
            ino = fs.lookup(ino, c)?;
        }
        Ok(ino)
    }

    fn release<D: BlockDevice>(fs: &mut Rfs<D>, r: (Ino, u16)) -> Result<()> {
        if r.1 == 0 { fs.reap(r.0) } else { Ok(()) }
    }

    /// Record that the file system is about to move to `m` (the call that does it may or may not
    /// get to commit before a crash, so `m` becomes an allowed outcome).
    fn goto(&mut self, m: Model, snaps: &mut Vec<Model>) {
        self.model = m.clone();
        snaps.push(m);
    }

    /// One random operation on both the file system and the model. Every state the file system
    /// can durably be in between two calls is pushed to `snaps` before the call runs.
    fn step<D: BlockDevice>(&mut self, fs: &mut Rfs<D>, snaps: &mut Vec<Model>) -> Result<()> {
        let mut m = self.model.clone();
        match self.rng.below(10) {
            0 | 1 | 2 => {
                // new file: created empty, then written in one call
                let dir = self.pick_dir();
                let name = self.fresh_name();
                let data = self.content();
                let path = alloc::format!("{dir}/{name}");
                let id = self.next_id;
                self.next_id += 1;
                m.nodes.insert(path.clone(), Node::File { id, data: Vec::new() });
                self.goto(m.clone(), snaps);
                let d = Self::resolve(fs, &dir)?;
                let f = fs.create(d, &name, Kind::File, 0o644, 0, 0)?;
                m.nodes.insert(path, Node::File { id, data: data.clone() });
                self.goto(m, snaps);
                let mut off = 0;
                while off < data.len() {
                    off += fs.write(f, off as u64, &data[off..])?;
                }
                Ok(())
            }
            3 => {
                let dir = self.pick_dir();
                let name = self.fresh_name();
                m.nodes.insert(alloc::format!("{dir}/{name}"), Node::Dir);
                self.goto(m, snaps);
                let d = Self::resolve(fs, &dir)?;
                fs.create(d, &name, Kind::Dir, 0o755, 0, 0)?;
                Ok(())
            }
            4 => {
                // append
                let Some(p) = self.pick(|n| matches!(n, Node::File { .. })) else { return Ok(()) };
                let extra = self.content();
                let Some(Node::File { id, data }) = m.nodes.get(&p).cloned() else { unreachable!() };
                let mut all = data.clone();
                all.extend_from_slice(&extra);
                for n in m.nodes.values_mut() {
                    if let Node::File { id: i2, data: d2 } = n {
                        if *i2 == id {
                            *d2 = all.clone();
                        }
                    }
                }
                self.goto(m, snaps);
                let f = Self::resolve(fs, &p)?;
                let mut done = 0;
                while done < extra.len() {
                    done += fs.write(f, (data.len() + done) as u64, &extra[done..])?;
                }
                Ok(())
            }
            5 => {
                // delete a file/link/empty dir
                let Some(p) = self.pick(|_| true) else { return Ok(()) };
                if m.nodes.get(&p) == Some(&Node::Dir) && m.nodes.keys().any(|q| q.starts_with(&alloc::format!("{p}/"))) {
                    return Ok(());
                }
                let (dir, name) = split(&p);
                m.nodes.remove(&p);
                self.goto(m, snaps);
                let d = Self::resolve(fs, dir)?;
                let r = fs.unlink(d, name, true)?;
                Self::release(fs, r)
            }
            6 => {
                // rename (file or link) possibly replacing a file
                let Some(p) = self.pick(|n| !matches!(n, Node::Dir)) else { return Ok(()) };
                let dir2 = self.pick_dir();
                let name2 = if self.rng.below(3) == 0 {
                    match self.pick(|n| !matches!(n, Node::Dir)) {
                        Some(q) if split(&q).0 == dir2 => split(&q).1.to_string(),
                        _ => self.fresh_name(),
                    }
                } else {
                    self.fresh_name()
                };
                let (dir, name) = split(&p);
                let dst = alloc::format!("{dir2}/{name2}");
                if dst == p || matches!(m.nodes.get(&dst), Some(Node::Dir)) {
                    return Ok(());
                }
                let node = m.nodes.remove(&p).unwrap();
                // Renaming onto another name of the same inode is a no-op.
                let same = matches!((&node, m.nodes.get(&dst)), (Node::File { id: x, .. }, Some(Node::File { id: y, .. })) if x == y);
                if same {
                    m.nodes.insert(p.clone(), node);
                } else {
                    m.nodes.insert(dst, node);
                }
                self.goto(m, snaps);
                let (a, b) = (Self::resolve(fs, dir)?, Self::resolve(fs, &dir2)?);
                if let Some(r) = fs.rename(a, name, b, &name2)? {
                    Self::release(fs, r)?;
                }
                Ok(())
            }
            7 => {
                let dir = self.pick_dir();
                let name = self.fresh_name();
                let target = alloc::format!("/t/{}", self.rng.below(1000));
                m.nodes.insert(alloc::format!("{dir}/{name}"), Node::Link { id: self.next_id, target: target.clone() });
                self.next_id += 1;
                self.goto(m, snaps);
                let d = Self::resolve(fs, &dir)?;
                fs.symlink(d, &name, &target, 0, 0)?;
                Ok(())
            }
            8 => {
                // hard link to a file
                let Some(p) = self.pick(|n| matches!(n, Node::File { .. })) else { return Ok(()) };
                let dir = self.pick_dir();
                let name = self.fresh_name();
                let node = m.nodes[&p].clone();
                m.nodes.insert(alloc::format!("{dir}/{name}"), node);
                self.goto(m, snaps);
                let (a, b) = (Self::resolve(fs, &p)?, Self::resolve(fs, &dir)?);
                fs.link(b, &name, a)
            }
            _ => {
                // truncate to zero
                let Some(p) = self.pick(|n| matches!(n, Node::File { .. })) else { return Ok(()) };
                let Some(Node::File { id, .. }) = m.nodes.get(&p).cloned() else { unreachable!() };
                for n in m.nodes.values_mut() {
                    if let Node::File { id: i2, data } = n {
                        if *i2 == id {
                            data.clear();
                        }
                    }
                }
                self.goto(m, snaps);
                let f = Self::resolve(fs, &p)?;
                fs.truncate(f, 0)
            }
        }
    }
}

use alloc::string::ToString;

/// Run `ops` random operations on `fs` (flushing now and then); stops when an operation fails
/// (the simulated power cut). Returns whether it stopped early and the index of the last
/// snapshot known durable.
fn run<D: BlockDevice>(fs: &mut Rfs<D>, seed: u64, ops: usize, snaps: &mut Vec<Model>) -> (bool, usize) {
    let mut w = Workload::new(seed);
    let mut flush_rng = Rng::new(seed ^ 0x55);
    let mut last_flush = 0;
    for _ in 0..ops {
        if w.step(fs, snaps).is_err() {
            return (true, last_flush);
        }
        if flush_rng.below(6) == 0 {
            if fs.flush().is_err() {
                return (true, last_flush);
            }
            last_flush = snaps.len() - 1;
        }
    }
    (false, last_flush)
}

/// Run one trial: the device loses power after `die_after` writes. Returns whether it did.
fn trial(seed: u64, die_after: u64, ops: usize, cache: Option<usize>) -> bool {
    let disk = Rfs::mkfs(CrashDisk::new(2048), Some(512)).unwrap().into_device();
    let mut snaps: Vec<Model> = vec![Model::default()];
    let (died, last_flush, img) = match cache {
        None => {
            let mut fs = Rfs::mount(disk).unwrap();
            fs.device_mut().die_after(die_after);
            let (died, lf) = run(&mut fs, seed, ops, &mut snaps);
            (died, lf, fs.device().crash_image(seed ^ die_after))
        }
        Some(cap) => {
            let mut fs = Rfs::mount(BlockCache::new(disk, cap)).unwrap();
            fs.device_mut().device_mut().die_after(die_after);
            let (died, lf) = run(&mut fs, seed, ops, &mut snaps);
            (died, lf, fs.device().device().crash_image(seed ^ die_after))
        }
    };
    let mut fs = match Rfs::mount(CrashDisk::from_vec(img)) {
        Ok(f) => f,
        Err(e) => panic!("seed {seed} die_after {die_after}: mount failed: {e:?}"),
    };
    fs.reap_orphans().unwrap();
    let rep = fs.fsck().unwrap();
    assert!(rep.errors.is_empty() && rep.warnings.is_empty(), "seed {seed} die_after {die_after}: fsck {:?} {:?}", rep.errors, rep.warnings);
    let got = dump(&mut fs);
    let ok = snaps[last_flush..].iter().any(|m| m.canon() == got);
    assert!(
        ok,
        "seed {seed} die_after {die_after}: recovered state matches none of snapshots {last_flush}..={}\nrecovered: {got:#?}\nlast allowed: {:#?}",
        snaps.len() - 1,
        snaps.last().unwrap().canon()
    );
    died
}

#[test]
fn survives_power_loss_at_every_write_count() {
    // Sweep the crash point across a whole short run.
    let mut crashed = 0;
    for die_after in (0..400).step_by(3) {
        if trial(1, die_after, 100, None) {
            crashed += 1;
        }
    }
    assert!(crashed > 20, "workload ended before most crash points ({crashed})");
}

#[test]
fn survives_random_power_loss_with_many_seeds() {
    let mut crashed = 0;
    for seed in 0..120u64 {
        let mut rng = Rng::new(seed);
        let die = rng.below(600);
        if trial(seed, die, 150, None) {
            crashed += 1;
        }
    }
    assert!(crashed > 60, "{crashed}");
}

#[test]
fn survives_power_loss_through_a_small_block_cache() {
    // The cache evicts dirty data and writes metadata home at arbitrary moments.
    let mut crashed = 0;
    for seed in 0..80u64 {
        let mut rng = Rng::new(seed ^ 0xABCD);
        let die = rng.below(500);
        if trial(seed, die, 150, Some(6 + (seed as usize % 10))) {
            crashed += 1;
        }
    }
    assert!(crashed > 40, "{crashed}");
}

#[test]
fn clean_run_without_crash_ends_in_the_final_state() {
    // No power loss and a final flush: the state must be exactly the model.
    for seed in 0..10 {
        let mut fs = Rfs::mkfs(CrashDisk::new(2048), Some(512)).unwrap();
        let mut w = Workload::new(seed);
        let mut snaps = vec![Model::default()];
        for _ in 0..80 {
            w.step(&mut fs, &mut snaps).unwrap();
        }
        fs.flush().unwrap();
        let mut fs = Rfs::mount(CrashDisk::from_vec(fs.device().flushed_image())).unwrap();
        assert_eq!(dump(&mut fs), w.model.canon(), "seed {seed}");
        let rep = fs.fsck().unwrap();
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    }
}
