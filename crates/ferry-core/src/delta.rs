//! rsync-style delta encoding for folder sync.
//!
//! When a peer already has an older copy of a file, it sends block *signatures*
//! (a weak rolling checksum + a strong hash per fixed-size block). The sender
//! rolls a window over its new file, finds which of the receiver's blocks it can
//! reuse, and replies with a compact op list (`Copy` the receiver's block N, or
//! insert literal `Data`). The receiver rebuilds the new file from its old file
//! plus the literals — so only the changed regions cross the network.
//!
//! Only *full* blocks are signed (the < block_size tail is always sent as a
//! literal); this keeps the rolling window a fixed size and the matcher simple,
//! at the cost of a few cheap tail bytes. Reconstruction is verified against the
//! target BLAKE3 hash by the caller, which falls back to a whole-file transfer on
//! any mismatch — so the delta path can never corrupt a file.

use crate::protocol::DeltaOp;
use std::collections::HashMap;

/// Modulus for the weak rolling checksum (rsync uses 2^16).
const M: u32 = 1 << 16;

/// rsync's weak rolling checksum (Tridgell): cheap to compute and to *roll*
/// one byte forward, used as a fast pre-filter before the strong hash.
struct Rolling {
    a: u32,
    b: u32,
    /// Window length, needed when rolling (the weight of the leaving byte).
    len: u32,
}

impl Rolling {
    /// Compute the checksum of a whole block.
    fn new(block: &[u8]) -> Self {
        let len = block.len() as u32;
        let mut a = 0u32;
        let mut b = 0u32;
        for (i, &x) in block.iter().enumerate() {
            a = a.wrapping_add(x as u32);
            b = b.wrapping_add((len - i as u32) * x as u32);
        }
        Self { a: a % M, b: b % M, len }
    }

    fn digest(&self) -> u32 {
        (self.a & 0xffff) | (self.b << 16)
    }

    /// Roll the window forward one byte: drop `old` (the byte leaving the front),
    /// add `new` (the byte entering the back).
    fn roll(&mut self, old: u8, new: u8) {
        self.a = (self.a + M - (old as u32 % M) + new as u32) % M;
        self.b = (self.b + M - (self.len * (old as u32) % M) + self.a) % M;
    }
}

/// First 16 bytes of BLAKE3 — the strong, collision-resistant block hash.
fn strong(block: &[u8]) -> [u8; 16] {
    let h = blake3::hash(block);
    let mut s = [0u8; 16];
    s.copy_from_slice(&h.as_bytes()[..16]);
    s
}

/// Pick a block size so the signature list stays bounded (~≤ 8192 blocks),
/// between 2 KiB and 64 KiB. Smaller blocks = finer matching but more signatures.
pub fn choose_block_size(file_len: u64) -> u32 {
    let mut bs: u64 = 2048;
    while file_len / bs > 8192 && bs < 65536 {
        bs *= 2;
    }
    bs as u32
}

/// Below this it isn't worth a delta round-trip; just pull the whole file.
pub const MIN_DELTA_FILE: u64 = 16 * 1024;

/// (weak, strong) signature of every full `block_size` block of `old`.
pub fn signatures(old: &[u8], block_size: u32) -> Vec<(u32, [u8; 16])> {
    let bs = block_size as usize;
    if bs == 0 {
        return Vec::new();
    }
    let nfull = old.len() / bs;
    let mut v = Vec::with_capacity(nfull);
    for i in 0..nfull {
        let block = &old[i * bs..(i + 1) * bs];
        v.push((Rolling::new(block).digest(), strong(block)));
    }
    v
}

/// Append a `Copy` of block `bi`, coalescing with a preceding run of consecutive
/// blocks into a single `Copy { index, count }`.
fn push_copy(ops: &mut Vec<DeltaOp>, bi: u32) {
    if let Some(DeltaOp::Copy { index, count }) = ops.last_mut() {
        if *index + *count == bi {
            *count += 1;
            return;
        }
    }
    ops.push(DeltaOp::Copy { index: bi, count: 1 });
}

/// Diff `new` against the receiver's block `sigs`, producing ops that rebuild
/// `new` from the receiver's old blocks plus literal data.
pub fn diff(new: &[u8], block_size: u32, sigs: &[(u32, [u8; 16])]) -> Vec<DeltaOp> {
    let bs = block_size as usize;
    let n = new.len();
    let mut ops: Vec<DeltaOp> = Vec::new();

    if bs == 0 || sigs.is_empty() || n < bs {
        if !new.is_empty() {
            ops.push(DeltaOp::Data(new.to_vec()));
        }
        return ops;
    }

    // weak checksum -> candidate block indices (collisions resolved by strong).
    let mut map: HashMap<u32, Vec<u32>> = HashMap::with_capacity(sigs.len());
    for (i, (w, _)) in sigs.iter().enumerate() {
        map.entry(*w).or_default().push(i as u32);
    }

    let mut literals: Vec<u8> = Vec::new();
    let mut pos = 0usize;
    let mut roll = Rolling::new(&new[0..bs]);

    loop {
        let mut matched: Option<u32> = None;
        if let Some(cands) = map.get(&roll.digest()) {
            let st = strong(&new[pos..pos + bs]);
            for &bi in cands {
                if sigs[bi as usize].1 == st {
                    matched = Some(bi);
                    break;
                }
            }
        }

        if let Some(bi) = matched {
            if !literals.is_empty() {
                ops.push(DeltaOp::Data(std::mem::take(&mut literals)));
            }
            push_copy(&mut ops, bi);
            pos += bs;
            if pos + bs <= n {
                roll = Rolling::new(&new[pos..pos + bs]);
            } else {
                break; // remaining tail handled after the loop
            }
        } else {
            literals.push(new[pos]);
            if pos + bs < n {
                roll.roll(new[pos], new[pos + bs]);
                pos += 1;
            } else {
                pos += 1;
                break;
            }
        }
    }

    if pos < n {
        literals.extend_from_slice(&new[pos..n]);
    }
    if !literals.is_empty() {
        ops.push(DeltaOp::Data(literals));
    }
    ops
}

/// Rebuild the new file from the receiver's `old` bytes and the delta `ops`.
/// Returns `None` if an op references a block outside `old` (caller then falls
/// back to a full transfer).
pub fn apply(old: &[u8], ops: &[DeltaOp], block_size: u32) -> Option<Vec<u8>> {
    let bs = block_size as usize;
    let mut out: Vec<u8> = Vec::new();
    for op in ops {
        match op {
            DeltaOp::Data(d) => out.extend_from_slice(d),
            DeltaOp::Copy { index, count } => {
                for k in 0..*count {
                    let b = (*index).checked_add(k)? as usize;
                    let start = b.checked_mul(bs)?;
                    let end = start.checked_add(bs)?;
                    if end > old.len() {
                        return None;
                    }
                    out.extend_from_slice(&old[start..end]);
                }
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-trip a (old, new) pair through signatures → diff → apply.
    fn roundtrip(old: &[u8], new: &[u8]) -> (Vec<DeltaOp>, Vec<u8>) {
        let bs = choose_block_size(old.len() as u64);
        let sigs = signatures(old, bs);
        let ops = diff(new, bs, &sigs);
        let rebuilt = apply(old, &ops, bs).expect("apply");
        assert_eq!(rebuilt, new, "delta did not reconstruct the new file");
        (ops, rebuilt)
    }

    fn literal_bytes(ops: &[DeltaOp]) -> usize {
        ops.iter()
            .map(|o| match o {
                DeltaOp::Data(d) => d.len(),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn identical_files_send_only_the_tail() {
        let data: Vec<u8> =
            (0..100_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let bs = choose_block_size(data.len() as u64) as usize;
        let (ops, _) = roundtrip(&data, &data);
        // Every full block is copied; only the final partial block (< bs) is literal.
        assert!(
            literal_bytes(&ops) < bs,
            "identical files sent {} literal bytes (block {bs})",
            literal_bytes(&ops)
        );
    }

    #[test]
    fn appended_data_only_sends_the_tail() {
        let base: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(40503) >> 11) as u8).collect();
        let mut grown = base.clone();
        grown.extend_from_slice(b"newly appended log lines\n".repeat(100).as_slice());
        let (ops, _) = roundtrip(&base, &grown);
        // Only the appended region (plus maybe one boundary block) is literal.
        assert!(
            literal_bytes(&ops) < 4096,
            "append should send ~only the tail, sent {} literal bytes",
            literal_bytes(&ops)
        );
    }

    #[test]
    fn small_middle_edit_sends_little() {
        let mut new: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2246822519) >> 17) as u8).collect();
        let old = new.clone();
        // Flip a handful of bytes in the middle.
        for off in 150_000..150_010 {
            new[off] ^= 0xFF;
        }
        let (ops, _) = roundtrip(&old, &new);
        let bs = choose_block_size(old.len() as u64) as usize;
        // At most the touched block(s) need re-sending, not the whole file.
        assert!(
            literal_bytes(&ops) <= 4 * bs,
            "middle edit sent {} literal bytes (block {bs})",
            literal_bytes(&ops)
        );
    }

    #[test]
    fn totally_different_files_still_reconstruct() {
        let old: Vec<u8> = (0..50_000u32).map(|i| i as u8).collect();
        let new: Vec<u8> = (0..73_000u32).map(|i| (i ^ 0xABCD) as u8).collect();
        roundtrip(&old, &new); // asserts equality internally
    }

    #[test]
    fn empty_and_tiny_files() {
        roundtrip(b"", b"");
        roundtrip(b"", b"hello");
        roundtrip(b"hello", b"");
        roundtrip(b"abc", b"abcd");
    }

    #[test]
    fn rolling_checksum_matches_recompute_after_roll() {
        let data = b"the quick brown fox jumps over the lazy dog, repeatedly!!";
        let win = 8usize;
        let mut r = Rolling::new(&data[0..win]);
        for start in 1..(data.len() - win) {
            r.roll(data[start - 1], data[start + win - 1]);
            let fresh = Rolling::new(&data[start..start + win]);
            assert_eq!(r.digest(), fresh.digest(), "roll diverged at {start}");
        }
    }
}
