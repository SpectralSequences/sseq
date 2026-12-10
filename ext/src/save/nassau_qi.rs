//! The encoding of a Nassau quasi-inverse as one blob.

use std::sync::Arc;

use fp::vector::FpSlice;
use sseq::coordinates::Bidegree;

use super::SaveStore;

/// The code of a [`NassauCommand::Signature`].
const CODE_SIGNATURE: i64 = -2;
/// The code of a [`NassauCommand::Fix`].
const CODE_FIX: i64 = -3;

/// One command in a Nassau quasi-inverse.
#[derive(Debug, Clone)]
pub enum NassauCommand {
    /// Switch to a new subalgebra signature; later pivots are in the masked basis under it.
    Signature(Vec<u16>),
    /// The "differential fix", emitted at most once at the end of the zero-signature section when
    /// the bidegree was resolved through a stem rather than through `t`.
    Fix,
    /// A pivot column with its lift and image, as raw `FpVector` bytes whose dimensions the
    /// reader knows from the signature state and `target_dim`.
    Pivot {
        col: u64,
        lift_bytes: Vec<u8>,
        image_bytes: Vec<u8>,
    },
}

/// Builds a Nassau quasi-inverse in memory and saves it on [`Self::finish`].
///
/// Layout, all little-endian: `target_dim: u64`, `zero_mask_dim: u64`, `profile_len: u32`, the
/// subalgebra profile bytes, `num_commands: u64`, then each command as `len: u32` and `len` bytes.
/// A command starts with an `i64` code: `CODE_SIGNATURE` followed by `u16`s, `CODE_FIX`, or a
/// non-negative pivot column followed by `lift_len: u32`, the lift bytes and the image bytes.
pub struct NassauQiWriter {
    store: SaveStore,
    b: Bidegree,
    header: Vec<u8>,
    body: Vec<u8>,
    num_commands: u64,
}

impl NassauQiWriter {
    /// Start a quasi-inverse at `b` in `store`, writing its header.
    pub(super) fn new(
        store: SaveStore,
        b: Bidegree,
        target_dim: u64,
        zero_mask_dim: u64,
        subalgebra_profile: &[u8],
    ) -> Self {
        let mut header = Vec::with_capacity(20 + subalgebra_profile.len());
        header.extend_from_slice(&target_dim.to_le_bytes());
        header.extend_from_slice(&zero_mask_dim.to_le_bytes());
        header.extend_from_slice(&(subalgebra_profile.len() as u32).to_le_bytes());
        header.extend_from_slice(subalgebra_profile);
        Self {
            store,
            b,
            header,
            body: Vec::new(),
            num_commands: 0,
        }
    }

    /// Append one command made of the concatenation of `parts`.
    fn command(&mut self, parts: &[&[u8]]) {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        self.body.extend_from_slice(&(len as u32).to_le_bytes());
        for p in parts {
            self.body.extend_from_slice(p);
        }
        self.num_commands += 1;
    }

    /// Append a signature switch.
    pub fn write_signature(&mut self, signature: &[u16]) -> anyhow::Result<()> {
        let sig: Vec<u8> = signature.iter().flat_map(|x| x.to_le_bytes()).collect();
        self.command(&[&CODE_SIGNATURE.to_le_bytes(), &sig]);
        Ok(())
    }

    /// Append the differential fix.
    pub fn write_fix(&mut self) -> anyhow::Result<()> {
        self.command(&[&CODE_FIX.to_le_bytes()]);
        Ok(())
    }

    /// Append a pivot.
    pub fn write_pivot(&mut self, col: u64, lift: FpSlice, image: FpSlice) -> anyhow::Result<()> {
        let mut lift_bytes = Vec::new();
        lift.to_owned().to_bytes(&mut lift_bytes)?;
        let mut image_bytes = Vec::new();
        image.to_owned().to_bytes(&mut image_bytes)?;
        self.write_pivot_bytes(col, &lift_bytes, &image_bytes)
    }

    /// Append a pivot whose lift and image are already `FpVector::to_bytes` serializations.
    pub fn write_pivot_bytes(
        &mut self,
        col: u64,
        lift_bytes: &[u8],
        image_bytes: &[u8],
    ) -> anyhow::Result<()> {
        self.command(&[
            &(col as i64).to_le_bytes(),
            &(lift_bytes.len() as u32).to_le_bytes(),
            lift_bytes,
            image_bytes,
        ]);
        Ok(())
    }

    /// Queue the finished quasi-inverse for saving.
    pub fn finish(self) -> anyhow::Result<()> {
        let mut data = self.header;
        data.reserve(8 + self.body.len());
        data.extend_from_slice(&self.num_commands.to_le_bytes());
        data.extend_from_slice(&self.body);
        self.store.write_nassau_qi(self.b, data)
    }
}

/// Reads a saved Nassau quasi-inverse one command at a time.
pub struct NassauQiReader {
    target_dim: u64,
    zero_mask_dim: u64,
    subalgebra_profile: Vec<u8>,
    data: Arc<[u8]>,
    pos: usize,
    remaining: u64,
}

/// Split `n` bytes off the front of `data[*pos..]`.
fn take<'a>(data: &'a [u8], pos: &mut usize, n: usize) -> anyhow::Result<&'a [u8]> {
    let out = data
        .get(*pos..*pos + n)
        .ok_or_else(|| anyhow::anyhow!("Nassau quasi-inverse truncated at byte {}", *pos))?;
    *pos += n;
    Ok(out)
}

/// Read a little-endian `u64` at `*pos` and advance past it.
fn u64_at(data: &[u8], pos: &mut usize) -> anyhow::Result<u64> {
    Ok(u64::from_le_bytes(take(data, pos, 8)?.try_into().unwrap()))
}

/// Read a little-endian `u32` at `*pos` and advance past it.
fn u32_at(data: &[u8], pos: &mut usize) -> anyhow::Result<u32> {
    Ok(u32::from_le_bytes(take(data, pos, 4)?.try_into().unwrap()))
}

impl NassauQiReader {
    /// Read the header of the quasi-inverse in `data`.
    pub(super) fn new(data: Arc<[u8]>) -> anyhow::Result<Self> {
        let mut pos = 0;
        let target_dim = u64_at(&data, &mut pos)?;
        let zero_mask_dim = u64_at(&data, &mut pos)?;
        let profile_len = u32_at(&data, &mut pos)? as usize;
        let subalgebra_profile = take(&data, &mut pos, profile_len)?.to_vec();
        let remaining = u64_at(&data, &mut pos)?;
        Ok(Self {
            target_dim,
            zero_mask_dim,
            subalgebra_profile,
            data,
            pos,
            remaining,
        })
    }

    /// The dimension of the target of the lifts.
    pub fn target_dim(&self) -> u64 {
        self.target_dim
    }

    /// The dimension of the zero-signature masked source.
    pub fn zero_mask_dim(&self) -> u64 {
        self.zero_mask_dim
    }

    /// The subalgebra the quasi-inverse was computed with, as `Subalgebra::to_store_profile`.
    pub fn subalgebra_profile(&self) -> &[u8] {
        &self.subalgebra_profile
    }

    /// Decode one command, without its length prefix.
    fn parse(bytes: &[u8]) -> anyhow::Result<NassauCommand> {
        let mut pos = 0;
        let code = u64_at(bytes, &mut pos)? as i64;
        match code {
            CODE_SIGNATURE => {
                let payload = &bytes[8..];
                anyhow::ensure!(
                    payload.len().is_multiple_of(2),
                    "Nassau signature payload has odd length {}",
                    payload.len()
                );
                Ok(NassauCommand::Signature(
                    payload
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&x| u16::from_le_bytes(x))
                        .collect(),
                ))
            }
            CODE_FIX => Ok(NassauCommand::Fix),
            col if col >= 0 => {
                let lift_len = u32_at(bytes, &mut pos)? as usize;
                let lift_bytes = take(bytes, &mut pos, lift_len)?.to_vec();
                Ok(NassauCommand::Pivot {
                    col: col as u64,
                    lift_bytes,
                    image_bytes: bytes[pos..].to_vec(),
                })
            }
            _ => anyhow::bail!("Unknown Nassau command code {code}"),
        }
    }
}

impl Iterator for NassauQiReader {
    type Item = anyhow::Result<NassauCommand>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let cmd = u32_at(&self.data, &mut self.pos)
            .and_then(|len| take(&self.data, &mut self.pos, len as usize))
            .and_then(Self::parse);
        if cmd.is_err() {
            self.remaining = 0;
        }
        Some(cmd)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining as usize, Some(self.remaining as usize))
    }
}
