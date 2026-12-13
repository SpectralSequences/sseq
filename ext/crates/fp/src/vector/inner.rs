// This generates better llvm optimization
#![allow(clippy::int_plus_one)]

use std::{
    borrow::Cow,
    ops::{Deref, DerefMut, Range},
};

use itertools::Itertools;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::iter::{FqVectorIterator, FqVectorNonZeroIterator};
use crate::{
    field::{Field, element::FieldElement},
    limb::Limb,
    prime::{Prime, ValidPrime},
};

/// Storage for the limbs of a vector.
pub trait Repr: Deref<Target = [Limb]> {
    /// Whether the limbs always hold exactly the entries, packed from the first limb, with the
    /// unused bits of the last limb zero. Such storage takes fast paths that touch every limb
    /// unmasked.
    const EXACT: bool = false;
}

/// An owned vector's limbs are exactly its entries.
impl Repr for Vec<Limb> {
    const EXACT: bool = true;
}

impl Repr for &[Limb] {}

impl Repr for &mut [Limb] {}

impl Repr for Cow<'_, [Limb]> {}

impl Repr for Box<[Limb]> {}

impl Repr for std::sync::Arc<[Limb]> {}

impl Repr for std::rc::Rc<[Limb]> {}

/// Storage whose limbs can be written.
pub trait ReprMut: Repr + DerefMut<Target = [Limb]> {}

impl<T: Repr + DerefMut<Target = [Limb]>> ReprMut for T {}

/// A vector over a finite field.
///
/// Internally, it packs entries of the vectors into limbs. However, this is an abstraction that
/// must not leave the `fp` library.
///
/// We are generic over a number of types to provide maximal flexibility:
/// - `A` determines whether the vector type is aligned, i.e. if it always starts on a limb
///   boundary. This allows a number of methods to use a fast path.
/// - `R` determines where the limbs are stored. An owned vector will own its limbs in a `Vec`, but
///   a (mutable) slice will hold a (mutable) reference, etc. This allows for more exotic storage
///   options such as `Cow` or `Arc`.
/// - `F` is the underlying field.
#[derive(Debug, Copy, Clone)]
pub struct FqVectorBase<R, F> {
    fq: F,
    limbs: R,
    start: usize,
    end: usize,
}

pub type FqVector<F> = FqVectorBase<Vec<Limb>, F>;
pub type FqSlice<'a, F> = FqVectorBase<&'a [Limb], F>;
pub type FqSliceMut<'a, F> = FqVectorBase<&'a mut [Limb], F>;
/// A vector that is either owned or borrowed, copied only when written to.
pub type FqCow<'a, F> = FqVectorBase<Cow<'a, [Limb]>, F>;

// Accessors

impl<R: Repr, F: Field> FqVectorBase<R, F> {
    pub(super) fn _new(fq: F, limbs: R, start: usize, end: usize) -> Self {
        assert!(start <= end);

        Self {
            fq,
            limbs,
            start,
            end,
        }
    }

    pub fn fq(&self) -> F {
        self.fq
    }

    pub fn prime(&self) -> ValidPrime {
        self.fq().characteristic().to_dyn()
    }

    pub fn len(&self) -> usize {
        self.end() - self.start()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn slice(&self, start: usize, end: usize) -> FqSlice<'_, F> {
        assert!(start <= end && end <= self.len());

        FqSlice::_new(
            self.fq(),
            self.limbs(),
            self.start() + start,
            self.start() + end,
        )
    }

    pub fn as_slice(&self) -> FqSlice<'_, F> {
        self.slice(0, self.len())
    }

    /// TODO: implement prime 2 version
    pub fn iter(&self) -> FqVectorIterator<'_, F> {
        FqVectorIterator::new(self.as_slice())
    }

    pub fn iter_nonzero(&self) -> FqVectorNonZeroIterator<'_, F> {
        FqVectorNonZeroIterator::new(self.as_slice())
    }

    pub fn is_zero(&self) -> bool {
        if R::EXACT {
            return self.limbs().iter().all(|&x| x == 0);
        }
        if self.fq().is_bitsliced() {
            return self.iter_nonzero().next().is_none();
        }

        let limb_range = self.limb_range();
        if limb_range.is_empty() {
            return true;
        }
        let (min_mask, max_mask) = self.limb_masks();
        if self.limbs()[limb_range.start] & min_mask != 0 {
            return false;
        }

        let inner_range = self.limb_range_inner();
        if !inner_range.is_empty() && self.limbs()[inner_range].iter().any(|&x| x != 0) {
            return false;
        }
        if self.limbs()[limb_range.end - 1] & max_mask != 0 {
            return false;
        }
        true
    }

    pub fn entry(&self, index: usize) -> FieldElement<F> {
        debug_assert!(
            index < self.len(),
            "Index {} too large, length of vector is only {}.",
            index,
            self.len()
        );
        let fq = self.fq();
        let idx = index + self.start();
        let lpg = fq.limbs_per_group();
        let base = fq.group_of(idx) * lpg;
        fq.gather(&self.limbs()[base..base + lpg], fq.lane_of(idx))
    }

    // Repr accessors

    pub(super) fn start(&self) -> usize {
        self.start
    }

    pub(super) fn end(&self) -> usize {
        self.end
    }

    pub(super) fn limbs(&self) -> &[Limb] {
        &self.limbs
    }

    // Limb methods

    #[inline]
    pub(super) fn offset(&self) -> usize {
        let bit_length = self.fq().bit_length();
        let entries_per_limb = self.fq().entries_per_limb();
        (self.start() % entries_per_limb) * bit_length
    }

    #[inline]
    pub(super) fn limb_range(&self) -> Range<usize> {
        self.fq().range(self.start(), self.end())
    }

    /// This function underflows if `self.end() == 0`, which happens if and only if we are taking a
    /// slice of width 0 at the start of an `FpVector`. This should be a very rare edge case.
    /// Dealing with the underflow properly would probably require using `saturating_sub` or
    /// something of that nature, and that has a nontrivial (10%) performance hit.
    #[inline]
    pub(super) fn limb_range_inner(&self) -> Range<usize> {
        let range = self.limb_range();
        (range.start + 1)..(usize::max(range.start + 1, range.end - 1))
    }

    #[inline(always)]
    pub(super) fn min_limb_mask(&self) -> Limb {
        !0 << self.offset()
    }

    #[inline(always)]
    pub(super) fn max_limb_mask(&self) -> Limb {
        let num_entries = 1 + (self.end() - 1) % self.fq().entries_per_limb();
        let bit_max = num_entries * self.fq().bit_length();

        (!0) >> (crate::constants::BITS_PER_LIMB - bit_max)
    }

    #[inline(always)]
    pub(super) fn limb_masks(&self) -> (Limb, Limb) {
        if self.limb_range().len() == 1 {
            (
                self.min_limb_mask() & self.max_limb_mask(),
                self.min_limb_mask() & self.max_limb_mask(),
            )
        } else {
            (self.min_limb_mask(), self.max_limb_mask())
        }
    }
}

impl<R: Repr, F: Field> FqVectorBase<R, F> {
    /// Whether the first entry sits at the start of a group, so the entries are laid out in the
    /// limbs exactly as in an owned vector.
    fn starts_on_group(&self) -> bool {
        self.start().is_multiple_of(self.fq().entries_per_group())
    }

    /// The limbs holding the entries, with the lanes of the last group past the end cleared in
    /// every plane. Only meaningful when [`Self::starts_on_group`] holds.
    fn packed_limbs(&self) -> impl Iterator<Item = Limb> + '_ {
        let fq = self.fq();
        let range = self.limb_range();
        let last_group = range.end.saturating_sub(fq.limbs_per_group());
        let tail_lanes =
            self.end() - fq.group_of(self.end().saturating_sub(1)) * fq.entries_per_group();
        let mask = if tail_lanes >= crate::constants::BITS_PER_LIMB {
            !0
        } else {
            ((1 as Limb) << tail_lanes) - 1
        };
        self.limbs()[range.clone()]
            .iter()
            .zip(range)
            .map(move |(&limb, i)| if i >= last_group { limb & mask } else { limb })
    }
}

/// Vectors are equal when they have the same field, length and entries, whatever their storage
/// and wherever their entries start.
impl<R1: Repr, R2: Repr, F: Field> PartialEq<FqVectorBase<R2, F>> for FqVectorBase<R1, F> {
    fn eq(&self, other: &FqVectorBase<R2, F>) -> bool {
        if self.fq() != other.fq() || self.len() != other.len() {
            return false;
        }
        if self.starts_on_group() && other.starts_on_group() {
            self.packed_limbs().eq(other.packed_limbs())
        } else {
            self.iter().eq(other.iter())
        }
    }
}

impl<R: Repr, F: Field> Eq for FqVectorBase<R, F> {}

/// Hashes the field, the length and the entries as packed from the start of a limb, so that
/// vectors equal under [`PartialEq`] hash alike whatever their storage.
impl<R: Repr, F: Field> std::hash::Hash for FqVectorBase<R, F> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.fq().hash(state);
        self.len().hash(state);
        if self.starts_on_group() {
            self.packed_limbs().for_each(|limb| limb.hash(state));
        } else {
            let packed = self.as_slice().to_owned();
            packed.packed_limbs().for_each(|limb| limb.hash(state));
        }
    }
}

impl<R: ReprMut, F: Field> FqVectorBase<R, F> {
    #[inline]
    #[must_use]
    pub fn as_slice_mut(&mut self) -> FqSliceMut<'_, F> {
        self.slice_mut(0, self.len())
    }

    /// Calls `f` on the limbs of each group holding entries of this vector, with the mask of the
    /// lanes of that group that are entries: all ones for a group inside the vector.
    fn for_each_group(&mut self, mut f: impl FnMut(&mut [Limb], Limb)) {
        let fq = self.fq();
        let (start, end) = (self.start(), self.end());
        if start == end {
            return;
        }
        let epg = fq.entries_per_group();
        let k = fq.limbs_per_group();
        let lane_mask = |lo: usize, hi: usize| -> Limb {
            let high: Limb = if hi >= epg { !0 } else { (1 << hi) - 1 };
            high & !((1 << lo) - 1)
        };
        let (first_g, last_g) = (start / epg, (end - 1) / epg);
        for g in first_g..=last_g {
            let lo = if g == first_g { start - g * epg } else { 0 };
            let hi = if g == last_g { end - g * epg } else { epg };
            f(&mut self.limbs_mut()[g * k..(g + 1) * k], lane_mask(lo, hi));
        }
    }

    pub fn set_to_zero(&mut self) {
        if R::EXACT {
            // This is sound because `fq.encode(fq.zero())` is always zero.
            self.limbs_mut().fill(0);
            return;
        }
        if self.fq().is_bitsliced() {
            // Zero is encoded as all planes clear.
            self.for_each_group(|group, lane_mask| {
                for limb in group {
                    *limb &= !lane_mask;
                }
            });
            return;
        }

        let limb_range = self.limb_range();
        if limb_range.is_empty() {
            return;
        }
        let (min_mask, max_mask) = self.limb_masks();
        self.limbs_mut()[limb_range.start] &= !min_mask;

        let inner_range = self.limb_range_inner();
        for limb in self.limbs_mut()[inner_range].iter_mut() {
            *limb = 0;
        }
        self.limbs_mut()[limb_range.end - 1] &= !max_mask;
    }

    pub fn scale(&mut self, c: FieldElement<F>) {
        assert_eq!(self.fq(), c.field());
        let fq = self.fq();

        if c == fq.zero() {
            self.set_to_zero();
            return;
        }

        if fq.q() == 2 {
            return;
        }

        if fq.is_bitsliced() {
            if R::EXACT {
                fq.scale_groups(self.limbs_mut(), c);
            } else {
                self.for_each_group(|group, lane_mask| {
                    if lane_mask == !0 {
                        fq.scale_groups(group, c.clone());
                    } else {
                        // Scale a copy and keep its lanes inside the slice. Lanes are independent,
                        // so the copy's other lanes never matter.
                        let mut scaled = [0; crate::constants::BITS_PER_LIMB];
                        let scaled = &mut scaled[..group.len()];
                        scaled.copy_from_slice(group);
                        fq.scale_groups(scaled, c.clone());
                        for (limb, new) in group.iter_mut().zip(scaled.iter()) {
                            *limb = (*new & lane_mask) | (*limb & !lane_mask);
                        }
                    }
                });
            }
            return;
        }

        if R::EXACT {
            for limb in self.limbs_mut() {
                *limb = fq.fma_limb(0, *limb, c.clone());
            }
            self.reduce_limbs();
            return;
        }

        let limb_range = self.limb_range();
        if limb_range.is_empty() {
            return;
        }
        let (min_mask, max_mask) = self.limb_masks();

        let limb = self.limbs()[limb_range.start];
        let masked_limb = limb & min_mask;
        let rest_limb = limb & !min_mask;
        self.limbs_mut()[limb_range.start] = fq.fma_limb(0, masked_limb, c.clone()) | rest_limb;

        let inner_range = self.limb_range_inner();
        for limb in self.limbs_mut()[inner_range].iter_mut() {
            *limb = fq.fma_limb(0, *limb, c.clone());
        }
        if limb_range.len() > 1 {
            let full_limb = self.limbs()[limb_range.end - 1];
            let masked_limb = full_limb & max_mask;
            let rest_limb = full_limb & !max_mask;
            self.limbs_mut()[limb_range.end - 1] = fq.fma_limb(0, masked_limb, c) | rest_limb;
        }

        self.reduce_limbs();
    }

    pub fn set_entry(&mut self, index: usize, value: FieldElement<F>) {
        assert_eq!(self.fq(), value.field());
        assert!(index < self.len());

        let fq = self.fq();
        let idx = index + self.start();
        let lpg = fq.limbs_per_group();
        let base = fq.group_of(idx) * lpg;
        let lane = fq.lane_of(idx);
        fq.scatter(&mut self.limbs_mut()[base..base + lpg], lane, value);
    }

    pub fn add_basis_element(&mut self, index: usize, value: FieldElement<F>) {
        assert_eq!(self.fq(), value.field());
        if self.fq().q() == 2 {
            let pair = self.fq().limb_bit_index_pair(index + self.start());
            self.limbs_mut()[pair.limb] ^= self.fq().encode(value) << pair.bit_index;
        } else {
            let mut x = self.entry(index);
            x += value;
            self.set_entry(index, x);
        }
    }

    #[must_use]
    pub fn slice_mut(&mut self, start: usize, end: usize) -> FqSliceMut<'_, F> {
        assert!(start <= end && end <= self.len());
        let orig_start = self.start();

        FqSliceMut::_new(
            self.fq(),
            self.limbs_mut(),
            orig_start + start,
            orig_start + end,
        )
    }

    pub(super) fn limbs_mut(&mut self) -> &mut [Limb] {
        &mut self.limbs
    }

    pub(super) fn reduce_limbs(&mut self) {
        let fq = self.fq();
        if fq.q() != 2 {
            let limb_range = self.limb_range();

            for limb in self.limbs_mut()[limb_range].iter_mut() {
                *limb = fq.reduce(*limb);
            }
        }
    }
}

impl<R: Repr, F: Field> std::fmt::Display for FqVectorBase<R, F> {
    /// # Example
    /// ```
    /// # use fp::field::{Field, SmallFq};
    /// # use fp::prime::{P2, ValidPrime};
    /// # use fp::vector::FqVector;
    /// let fq = SmallFq::new(P2, 3);
    /// let v = FqVector::from_slice(fq, &[fq.zero(), fq.one(), fq.a(), fq.a() * fq.a()]);
    /// assert_eq!(&format!("{v}"), "[0, 1, a, a^2]");
    ///
    /// // This only looks reasonable over prime fields of order less than 10
    /// assert_eq!(&format!("{v:#}"), "01aa^2");
    /// ```
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        if f.alternate() {
            for v in self.iter() {
                // If self.p >= 11, this will look funky
                write!(f, "{v}")?;
            }
            Ok(())
        } else {
            write!(f, "[{}]", self.iter().format(", "))
        }
    }
}

// Serialization. An owned vector is written as its field, length and limbs, the format the golden
// tests pin. `Deserialize` checks `limbs.len() == fq.number(len)`, so malformed input is a serde
// error rather than a vector whose accessors later panic.

impl<F: Field + Serialize> Serialize for FqVector<F> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        let mut state = serializer.serialize_struct("FqVector", 3)?;
        state.serialize_field("fq", &self.fq)?;
        state.serialize_field("len", &self.len())?;
        state.serialize_field("limbs", &self.limbs)?;
        state.end()
    }
}

impl<'de, F: Field + Deserialize<'de>> Deserialize<'de> for FqVector<F> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;

        #[derive(Deserialize)]
        #[serde(bound(deserialize = "F: Deserialize<'de>"))]
        struct Raw<F> {
            fq: F,
            len: usize,
            limbs: Vec<Limb>,
        }

        let raw = Raw::<F>::deserialize(deserializer)?;
        let expected = raw.fq.number(raw.len);
        if raw.limbs.len() != expected {
            return Err(D::Error::custom(format!(
                "FqVector limbs length {} does not match expected {} for len={}",
                raw.limbs.len(),
                expected,
                raw.len,
            )));
        }
        Ok(Self::from_raw_parts(raw.fq, raw.len, raw.limbs))
    }
}

// Accessors

impl<F: Field> FqVector<F> {
    pub fn from_raw_parts(fq: F, len: usize, limbs: Vec<Limb>) -> Self {
        debug_assert_eq!(limbs.len(), fq.number(len));

        Self::_new(fq, limbs, 0, len)
    }

    pub(super) fn vec_mut(&mut self) -> &mut Vec<Limb> {
        &mut self.limbs
    }

    pub(super) fn len_mut(&mut self) -> &mut usize {
        &mut self.end
    }
}

impl<'a, F: Field> FqSlice<'a, F> {
    pub(super) fn into_limbs(self) -> &'a [Limb] {
        self.limbs
    }

    /// Borrows these entries as a copy-on-write vector, without copying.
    pub fn into_cow(self) -> FqCow<'a, F> {
        FqCow::_new(self.fq, Cow::Borrowed(self.limbs), self.start, self.end)
    }
}

impl<F: Field> FqVector<F> {
    /// This vector as a copy-on-write vector that owns its limbs, without copying.
    pub fn into_cow<'a>(self) -> FqCow<'a, F> {
        FqCow::_new(self.fq, Cow::Owned(self.limbs), self.start, self.end)
    }
}

impl<F: Field> FqCow<'_, F> {
    /// Whether this owns its limbs, packed from the first limb as in an [`FqVector`].
    fn is_owned_vector(&self) -> bool {
        matches!(self.limbs, Cow::Owned(_)) && self.start == 0
    }

    /// The entries as an owned vector. Owned limbs are reused; borrowed ones are copied, and
    /// only the limbs holding the entries.
    pub fn into_owned(self) -> FqVector<F> {
        if self.is_owned_vector() {
            FqVector::from_raw_parts(self.fq, self.end, self.limbs.into_owned())
        } else {
            self.as_slice().to_owned()
        }
    }

    /// The entries, mutably. Borrowed entries are first copied into owned limbs, and only the
    /// limbs holding them, not the whole buffer they were borrowed from.
    pub fn to_mut(&mut self) -> FqSliceMut<'_, F> {
        if !self.is_owned_vector() {
            let owned = self.as_slice().to_owned();
            *self = owned.into_cow();
        }
        let len = self.len();
        let fq = self.fq;
        let Cow::Owned(limbs) = &mut self.limbs else {
            unreachable!("made owned above")
        };
        FqSliceMut::_new(fq, limbs.as_mut_slice(), 0, len)
    }
}

impl<'a, F: Field> FqSliceMut<'a, F> {
    pub(super) fn end_mut(&mut self) -> &mut usize {
        &mut self.end
    }
}
