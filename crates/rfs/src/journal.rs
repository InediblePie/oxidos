//! The metadata journal.
//!
//! One transaction lives in the journal area at a time (physical block images, redo logging):
//!
//! ```text
//! journal_start      descriptor: magic, seq, count, count x target block number (u32)
//! journal_start+1..  count block images
//! journal_start+1+count  commit: magic, seq, count, checksum over descriptor + images
//! ```
//!
//! `commit` flushes the device (ordered mode: file data written earlier, and the previous
//! transaction's home writes, become durable first), writes descriptor, images and commit block,
//! flushes again (the transaction is now durable), and then writes the images to their home
//! locations (through the block cache; the *next* commit's first flush makes them durable).
//! Because a transaction is checkpointed before the next one starts, the area never holds more
//! than the latest transaction and recovery is just: if descriptor and commit block agree and the
//! checksum matches, copy the images home (idempotent). A torn or partial transaction fails the
//! checksum and is ignored, which is correct because its home writes had not started.

use super::*;

const DESC_MAGIC: u64 = u64::from_le_bytes(*b"RFSJDESC");
const COMMIT_MAGIC: u64 = u64::from_le_bytes(*b"RFSJCOMT");
const DESC_HEADER: usize = 24;
/// Most blocks one transaction can carry (a single descriptor block).
pub const MAX_TX_BLOCKS: usize = (BLOCK_SIZE - DESC_HEADER) / 4;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct JournalStats {
    pub commits: u64,
    pub blocks_committed: u64,
    pub replayed_txs: u64,
    pub replayed_blocks: u64,
    /// The volume was a version 1 volume upgraded at this mount.
    pub upgraded: bool,
}

fn hash_block(mut h: u64, b: &Block) -> u64 {
    for w in b.chunks_exact(8) {
        h = (h ^ u64::from_le_bytes(w.try_into().unwrap())).rotate_left(29).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    h
}

fn seed(seq: u64) -> u64 {
    seq ^ 0xA5A5_5A5A_C3C3_3C3C
}

/// Largest transaction a journal of `journal_blocks` can hold.
pub fn max_tx_for(journal_blocks: u32) -> usize {
    (journal_blocks as usize).saturating_sub(3).min(MAX_TX_BLOCKS)
}

/// Sequence number of the descriptor currently in the journal area (0 if there is none), so
/// new transactions continue numbering after it.
pub(crate) fn last_seq<D: BlockDevice>(dev: &mut D, sb: &Superblock) -> u64 {
    let mut b = [0u8; BLOCK_SIZE];
    if dev.read_block(sb.journal_start as u64, &mut b).is_ok() && get_u64(&b, 0) == DESC_MAGIC {
        return get_u64(&b, 8);
    }
    0
}

/// Apply the committed transaction in the journal, if there is one. Returns its sequence number
/// and block count.
pub(crate) fn replay<D: BlockDevice>(dev: &mut D, sb: &Superblock) -> Result<Option<(u64, usize)>> {
    let js = sb.journal_start as u64;
    let mut desc = [0u8; BLOCK_SIZE];
    dev.read_block(js, &mut desc)?;
    if get_u64(&desc, 0) != DESC_MAGIC {
        return Ok(None);
    }
    let seq = get_u64(&desc, 8);
    let count = get_u32(&desc, 16) as usize;
    if count == 0 || count > max_tx_for(sb.journal_blocks) {
        return Ok(None);
    }
    let mut commit = [0u8; BLOCK_SIZE];
    dev.read_block(js + 1 + count as u64, &mut commit)?;
    if get_u64(&commit, 0) != COMMIT_MAGIC || get_u64(&commit, 8) != seq || get_u32(&commit, 16) as usize != count {
        return Ok(None);
    }
    let mut h = hash_block(seed(seq), &desc);
    let mut img = [0u8; BLOCK_SIZE];
    for i in 0..count {
        dev.read_block(js + 1 + i as u64, &mut img)?;
        h = hash_block(h, &img);
    }
    if h != get_u64(&commit, 24) {
        return Ok(None); // torn write: the transaction never became durable
    }
    for i in 0..count {
        let target = get_u32(&desc, DESC_HEADER + i * 4) as u64;
        if target >= js {
            return Err(Error::Corrupt); // checksum matched but the target is not ours: refuse
        }
        dev.read_block(js + 1 + i as u64, &mut img)?;
        dev.write_block(target, &img)?;
    }
    dev.flush()?;
    Ok(Some((seq, count)))
}

impl<D: BlockDevice> Rfs<D> {
    /// Most metadata blocks the running transaction may hold.
    pub(crate) fn max_tx(&self) -> usize {
        if self.sb.journal_blocks == 0 { usize::MAX } else { max_tx_for(self.sb.journal_blocks) }
    }

    /// Blocks changed since the last commit.
    pub fn dirty_metadata_blocks(&self) -> usize {
        self.tx.overlay.len() + self.sb_dirty as usize
    }

    /// Write the running transaction to the journal, make it durable, then checkpoint it.
    pub fn commit(&mut self) -> Result<()> {
        if self.sb_dirty {
            let mut b = [0u8; BLOCK_SIZE];
            self.sb.encode(&mut b);
            self.tx.overlay.insert(0, Box::new(b));
            self.sb_dirty = false;
        }
        // Blocks freed in this transaction hold no live data: drop them from the cache so their
        // contents are never written (deleted temporary files cost no disk writes).
        for &b in &self.tx.freed {
            self.dev.discard(b as u64);
        }
        let n = self.tx.overlay.len();
        if n == 0 {
            self.tx.freed.clear();
            return Ok(());
        }
        if self.sb.journal_blocks == 0 || n > self.max_tx() {
            return Err(Error::TooBig);
        }
        // Ordered mode: data blocks (and the previous checkpoint) become durable before the
        // transaction that makes them reachable.
        self.dev.flush()?;
        let seq = self.tx.seq + 1;
        let js = self.sb.journal_start as u64;
        let mut desc = [0u8; BLOCK_SIZE];
        put_u64(&mut desc, 0, DESC_MAGIC);
        put_u64(&mut desc, 8, seq);
        put_u32(&mut desc, 16, n as u32);
        for (i, blk) in self.tx.overlay.keys().enumerate() {
            put_u32(&mut desc, DESC_HEADER + i * 4, *blk as u32);
        }
        let mut h = hash_block(seed(seq), &desc);
        self.dev.write_block_nocache(js, &desc)?;
        for (i, img) in self.tx.overlay.values().enumerate() {
            h = hash_block(h, img);
            self.dev.write_block_nocache(js + 1 + i as u64, img)?;
        }
        let mut commit = [0u8; BLOCK_SIZE];
        put_u64(&mut commit, 0, COMMIT_MAGIC);
        put_u64(&mut commit, 8, seq);
        put_u32(&mut commit, 16, n as u32);
        put_u64(&mut commit, 24, h);
        self.dev.write_block_nocache(js + 1 + n as u64, &commit)?;
        self.dev.flush()?; // the transaction is durable from here on
        self.tx.seq = seq;
        for (blk, img) in &self.tx.overlay {
            self.dev.write_block(*blk, img)?;
        }
        self.tx.overlay.clear();
        self.tx.freed.clear();
        self.jstats.commits += 1;
        self.jstats.blocks_committed += n as u64;
        Ok(())
    }
}
