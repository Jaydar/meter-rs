use std::io::Read;
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};

pub const MAGIC: &[u8; 8] = b"MNXDLT01";
const LIMIT: usize = 256 * 1024 * 1024;
const RECORD: usize = 3 * 8 + 32;
const FOOTER: usize = 8 + 32 + RECORD * 2 + 32 + MAGIC.len();

pub fn restore(file: &[u8]) -> Result<[Vec<u8>; 2]> {
    ensure!(file.len() >= FOOTER && file.ends_with(MAGIC), "Invalid Monix package");
    let (payload, footer) = file.split_at(file.len() - FOOTER);
    let signed = file.len() - 32 - MAGIC.len();
    ensure!(Sha256::digest(&file[..signed])[..] == file[signed..signed + 32], "Damaged package");
    let size = |bytes: &[u8]| -> Result<usize> {
        let n = u64::from_le_bytes(bytes[..8].try_into()?) as usize;
        ensure!(n > 0 && n <= LIMIT, "Invalid length");
        Ok(n)
    };
    let base_len = size(footer)?;
    ensure!(base_len <= payload.len(), "Invalid base");
    let (base, mut patches) = payload.split_at(base_len);
    ensure!(Sha256::digest(base)[..] == footer[8..40], "Invalid base digest");
    let mut result = [Vec::new(), Vec::new()];
    for (out, entry) in result.iter_mut().zip(footer[40..].chunks_exact(RECORD)) {
        let packed = size(entry)?;
        let raw = size(&entry[8..])?;
        let target = size(&entry[16..])?;
        ensure!(packed <= patches.len(), "Truncated patch");
        let mut delta = Vec::new();
        brotli_decompressor::Decompressor::new(&patches[..packed], 65536)
            .take(raw as u64 + 1).read_to_end(&mut delta)?;
        ensure!(delta.len() == raw, "Invalid patch length");
        // Validate BSDiff control lengths before the decoder can allocate output.
        let mut remaining = target;
        let mut input = delta.as_slice();
        while !input.is_empty() {
            ensure!(input.len() >= 24, "Truncated control");
            let mix = u64::from_le_bytes(input[..8].try_into()?) as usize;
            let copy = u64::from_le_bytes(input[8..16].try_into()?) as usize;
            ensure!(mix <= remaining && copy <= remaining - mix, "Invalid output length");
            remaining -= mix + copy;
            ensure!(24 + mix + copy <= input.len(), "Truncated patch data");
            input = &input[24 + mix + copy..];
        }
        ensure!(remaining == 0, "Incomplete patch");
        bsdiff::patch(base, &mut delta.as_slice(), out)?;
        ensure!(out.len() == target && Sha256::digest(&out[..])[..] == entry[24..], "Target digest mismatch");
        patches = &patches[packed..];
    }
    ensure!(patches.is_empty(), "Unexpected trailing data");
    Ok(result)
}
