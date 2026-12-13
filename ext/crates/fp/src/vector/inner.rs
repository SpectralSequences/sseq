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

pub trait Repr: Deref<Target = [Limb]> {}

impl<T: Deref<Target = [Limb]>> Repr for T {}

pub trait ReprMut: DerefMut<Target = [Limb]> {}

impl<T: DerefMut<Target = [Limb]>> ReprMut for T {}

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
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct FqVectorBase<const A: bool, R, F> {
    fq: F,
    limbs: R,
    start: usize,
    end: usize,
}

pub type FqVector<F> = FqVectorBase<true, Vec<Limb>, F>;
pub type FqSlice<'a, F> = FqVectorBase<false, &'a [Limb], F>;
pub type FqSliceMut<'a, F> = FqVectorBase<false, &'a mut [Limb], F>;
pub type FqCow<'a, F> = FqVectorBase<false, Cow<'a, [Limb]>, F>;

// Accessors

impl<const A: bool, R: Repr, F: Field> FqVectorBase<A, R, F> {
    pub(super) fn _new(fq: F, limbs: R, start: usize, end: usize) -> Self {
        assert!(start <= end);
        if A {
            assert!(start.is_multiple_of(fq.entries_per_limb()));
        }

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
        if A {
            return self.limbs().iter().all(|&x| x == 0);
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
        let bit_mask = self.fq().bitmask();
        let limb_index = self.fq().limb_bit_index_pair(index + self.start());
        let mut result = self.limbs()[limb_index.limb];
        result >>= limb_index.bit_index;
        result &= bit_mask;
        self.fq().decode(result)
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

impl<const A: bool, R: ReprMut, F: Field> FqVectorBase<A, R, F> {
    #[inline]
    #[must_use]
    pub fn as_slice_mut(&mut self) -> FqSliceMut<'_, F> {
        self.slice_mut(0, self.len())
    }

    pub fn set_to_zero(&mut self) {
        if A {
            // This is sound because `fq.encode(fq.zero())` is always zero.
            for limb in self.limbs_mut() {
                *limb = 0;
            }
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

        if A {
            for limb in self.limbs_mut() {
                *limb = fq.fma_limb(0, *limb, c.clone());
            }
        } else {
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
        }

        self.reduce_limbs();
    }

    pub fn set_entry(&mut self, index: usize, value: FieldElement<F>) {
        assert_eq!(self.fq(), value.field());
        assert!(index < self.len());

        let bit_mask = self.fq().bitmask();
        let limb_index = self.fq().limb_bit_index_pair(index + self.start());

        let mut result = self.limbs()[limb_index.limb];
        result &= !(bit_mask << limb_index.bit_index);
        result |= self.fq().encode(value) << limb_index.bit_index;
        self.limbs_mut()[limb_index.limb] = result;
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

impl<const A: bool, R: Repr, F: Field> std::fmt::Display for FqVectorBase<A, R, F> {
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
}

impl<'a, F: Field> FqSliceMut<'a, F> {
    pub(super) fn end_mut(&mut self) -> &mut usize {
        &mut self.end
    }
}
