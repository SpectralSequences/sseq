//! This module provides convenience wrappers around the contents of [`crate::vector::inner`] in the
//! special case where the field is a prime field. The main purpose is to put [`FqVector`] for
//! different fields `Fp<P>` into a single enum, and to simplify scalars to just `u32`s instead of
//! rather unwieldy `FieldElement<Fp<P>>`s. It does the same for the various slice structs.
//!
//! The main magic occurs in the macros, such as `dispatch_vector_inner`, which we use to provide
//! wrapper functions around the `FqVector` functions. To maintain consistency, we define the API
//! in this file irrespective of whether the `odd-primes` feature is enabled or not, and it is the
//! macros that will take care of making the distinction.
//!
//! Note: Since we still want to have scalars simply be `u32`s, even when `odd-primes` is disabled,
//! we can't simply define `type FpVector = FqVector<Fp<2>>` like we previously did: we need to use
//! a transparent wrapper.

use std::{borrow::Cow, convert::TryInto, io};

use itertools::Itertools;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{
    FqSlice, FqSliceMut, FqVector, FqVectorBase, Repr, ReprMut,
    iter::{FqVectorIterator, FqVectorNonZeroIterator},
};
use crate::{
    field::{Fp, field_internal::FieldInternal},
    limb::Limb,
    prime::Prime,
};

mod helpers;

#[cfg(feature = "odd-primes")]
#[macro_use]
mod macros_generic;
#[cfg(feature = "odd-primes")]
#[allow(unused_imports)] // Nightly regression
use macros_generic::{dispatch_struct, dispatch_vector, impl_try_into, use_primes};

#[cfg(not(feature = "odd-primes"))]
#[macro_use]
mod macros_2;
#[cfg(not(feature = "odd-primes"))]
#[allow(unused_imports)] // Nightly regression
use macros_2::{dispatch_struct, dispatch_vector, impl_try_into, use_primes};

use_primes!();

#[derive(Debug, Copy, Clone)]
pub enum FpVectorBase<R> {
    _2(FqVectorBase<R, Fp<P2>>),
    #[cfg(feature = "odd-primes")]
    _3(FqVectorBase<R, Fp<P3>>),
    #[cfg(feature = "odd-primes")]
    _5(FqVectorBase<R, Fp<P5>>),
    #[cfg(feature = "odd-primes")]
    _7(FqVectorBase<R, Fp<P7>>),
    #[cfg(feature = "odd-primes")]
    Big(FqVectorBase<R, Fp<ValidPrime>>),
}

/// Vectors are equal when they are over the same prime and have the same entries, whatever their
/// storage.
impl<R1: Repr, R2: Repr> PartialEq<FpVectorBase<R2>> for FpVectorBase<R1> {
    fn eq(&self, other: &FpVectorBase<R2>) -> bool {
        match (self, other) {
            (Self::_2(x), FpVectorBase::_2(y)) => x == y,
            #[cfg(feature = "odd-primes")]
            (Self::_3(x), FpVectorBase::_3(y)) => x == y,
            #[cfg(feature = "odd-primes")]
            (Self::_5(x), FpVectorBase::_5(y)) => x == y,
            #[cfg(feature = "odd-primes")]
            (Self::_7(x), FpVectorBase::_7(y)) => x == y,
            #[cfg(feature = "odd-primes")]
            (Self::Big(x), FpVectorBase::Big(y)) => x == y,
            #[cfg(feature = "odd-primes")]
            _ => false,
        }
    }
}

impl<R: Repr> Eq for FpVectorBase<R> {}

/// Consistent with [`PartialEq`]: equal vectors are over the same prime, so share a variant.
impl<R: Repr> std::hash::Hash for FpVectorBase<R> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            Self::_2(x) => x.hash(state),
            #[cfg(feature = "odd-primes")]
            Self::_3(x) => x.hash(state),
            #[cfg(feature = "odd-primes")]
            Self::_5(x) => x.hash(state),
            #[cfg(feature = "odd-primes")]
            Self::_7(x) => x.hash(state),
            #[cfg(feature = "odd-primes")]
            Self::Big(x) => x.hash(state),
        }
    }
}

pub type FpVector = FpVectorBase<Vec<Limb>>;
pub type FpSlice<'a> = FpVectorBase<&'a [Limb]>;
pub type FpSliceMut<'a> = FpVectorBase<&'a mut [Limb]>;
/// A vector that is either owned or borrowed, copied only when written to, as with
/// [`Cow`].
pub type FpCow<'a> = FpVectorBase<Cow<'a, [Limb]>>;

dispatch_struct! {
    pub FpVectorIterator<'a> from FqVectorIterator
}

dispatch_struct! {
    pub FpVectorNonZeroIterator<'a> from FqVectorNonZeroIterator
}

impl<R: Repr> FpVectorBase<R> {
    dispatch_vector! {
        pub fn prime(&self) -> ValidPrime;
        pub fn len(&self) -> usize;
        pub fn is_empty(&self) -> bool;
        pub fn slice(&self, start: usize, end: usize) -> (dispatch FpSlice<'_>);
        pub fn as_slice(&self) -> (dispatch FpSlice<'_>);
        pub fn iter(&self) -> (dispatch FpVectorIterator<'_>);
        pub fn iter_nonzero(&self) -> (dispatch FpVectorNonZeroIterator<'_>);
        pub fn is_zero(&self) -> bool;
        pub fn @entry(&self, index: usize) -> u32;

        pub(crate) fn limbs(&self) -> (&[Limb]);
    }
}

impl<R: ReprMut> FpVectorBase<R> {
    dispatch_vector! {
        pub fn slice_mut(&mut self, start: usize, end: usize) -> (dispatch FpSliceMut<'_>);
        pub fn as_slice_mut(&mut self) -> (dispatch FpSliceMut<'_>);
        pub fn set_to_zero(&mut self);
        pub fn @scale(&mut self, c: u32);
        pub fn @set_entry(&mut self, index: usize, value: u32);
        pub fn @add_basis_element(&mut self, index: usize, value: u32);

        pub(crate) fn limbs_mut(&mut self) -> (&mut [Limb]);
    }
}

impl FpVector {
    dispatch_vector! {
        pub fn assign(&mut self, other: &Self);
        pub fn assign_partial(&mut self, other: &Self);
        pub fn @add(&mut self, other: &Self, c: u32);
        pub fn @add_offset(&mut self, other: &Self, c: u32, offset: usize);
        pub fn extend_len(&mut self, dim: usize);
        pub fn set_scratch_vector_size(&mut self, dim: usize);
        pub fn @copy_from_slice(&mut self, slice: &[u32]);
        pub fn @add_truncate(&mut self, other: &Self, c: u32) -> (Option<()>);
        pub fn sign_rule(&self, other: &Self) -> bool;
        pub fn @add_carry(&mut self, other: &Self, c: u32, rest: &mut [Self]) -> bool;
        pub fn @first_nonzero(&self) -> (Option<(usize, u32)>);
        pub fn density(&self) -> f32;

        pub fn new<P: Prime>(p: P, len: usize) -> (from FqVector);
        pub fn new_with_capacity<P: Prime>(p: P, len: usize, capacity: usize) -> (from FqVector);

        pub fn update_from_bytes(&mut self, data: &mut impl io::Read) -> (io::Result<()>);
        pub fn from_bytes<P: Prime>(p: P, len: usize, data: &mut impl io::Read) -> (from io FqVector);
        pub fn to_bytes(&self, buffer: &mut impl io::Write) -> (io::Result<()>);
    }

    pub fn from_slice<P: Prime>(p: P, slice: &[u32]) -> Self {
        let mut v = Self::new(p, slice.len());
        v.copy_from_slice(slice);
        v
    }

    /// The number of `Limb`s required to store an [`FpVector`] of length
    /// `len` over `F_p`. Useful for sizing a buffer that holds the
    /// little-endian byte serialization of an `FpVector` (each limb is 8
    /// bytes).
    pub fn num_limbs(p: ValidPrime, len: usize) -> usize {
        Fp::new(p).number(len)
    }

    // Convenient for some matrix methods
    pub(crate) fn padded_len(p: ValidPrime, len: usize) -> usize {
        Self::num_limbs(p, len) * Fp::new(p).entries_per_limb()
    }
}

impl<'a> FpSlice<'a> {
    dispatch_vector! {
        pub(crate) fn _new<P: Prime>(p: P, limbs: &'a [Limb], start: usize, end: usize) -> (from FqSlice);
        pub fn @first_nonzero(&self) -> (Option<(usize, u32)>);
        pub fn restrict(self, start: usize, end: usize) -> (dispatch FpSlice<'a>);
        pub fn to_owned(self) -> (dispatch FpVector);
        pub fn into_cow(self) -> (dispatch FpCow<'a>);
        pub fn into_iter_nonzero(self) -> (dispatch FpVectorNonZeroIterator<'a>);
    }
}

impl FpVector {
    /// This vector as a copy-on-write vector that owns its limbs, without copying.
    #[inline]
    pub fn into_cow<'a>(self) -> FpCow<'a> {
        match self {
            Self::_2(x) => FpCow::_2(x.into_cow()),
            #[cfg(feature = "odd-primes")]
            Self::_3(x) => FpCow::_3(x.into_cow()),
            #[cfg(feature = "odd-primes")]
            Self::_5(x) => FpCow::_5(x.into_cow()),
            #[cfg(feature = "odd-primes")]
            Self::_7(x) => FpCow::_7(x.into_cow()),
            #[cfg(feature = "odd-primes")]
            Self::Big(x) => FpCow::Big(x.into_cow()),
        }
    }
}

impl<'a> FpCow<'a> {
    dispatch_vector! {
        pub fn into_owned(self) -> (dispatch FpVector);
        pub fn to_mut(&mut self) -> (dispatch FpSliceMut<'_>);
    }
}

/// The entries, borrowing the limbs for `'a` rather than the slice value, so the iterator can
/// outlive it.
impl<'a> IntoIterator for FpSlice<'a> {
    type IntoIter = FpVectorIterator<'a>;
    type Item = u32;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        match self {
            Self::_2(x) => FpVectorIterator::_2(x.into_iter()),
            #[cfg(feature = "odd-primes")]
            Self::_3(x) => FpVectorIterator::_3(x.into_iter()),
            #[cfg(feature = "odd-primes")]
            Self::_5(x) => FpVectorIterator::_5(x.into_iter()),
            #[cfg(feature = "odd-primes")]
            Self::_7(x) => FpVectorIterator::_7(x.into_iter()),
            #[cfg(feature = "odd-primes")]
            Self::Big(x) => FpVectorIterator::Big(x.into_iter()),
        }
    }
}

impl From<FpVector> for FpCow<'_> {
    #[inline]
    fn from(v: FpVector) -> Self {
        v.into_cow()
    }
}

impl<'a> From<FpSlice<'a>> for FpCow<'a> {
    #[inline]
    fn from(v: FpSlice<'a>) -> Self {
        v.into_cow()
    }
}

/// Written as the [`FpVector`] with the same entries.
impl Serialize for FpCow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_slice().to_owned().serialize(serializer)
    }
}

/// Read as an owned [`FpVector`].
impl<'de> Deserialize<'de> for FpCow<'_> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        FpVector::deserialize(deserializer).map(FpVector::into_cow)
    }
}

impl<'a> FpSliceMut<'a> {
    dispatch_vector! {
        pub(crate) fn _new<P: Prime>(p: P, limbs: &'a mut [Limb], start: usize, end: usize) -> (from FqSliceMut);
        pub fn @add(&mut self, other: FpSlice, c: u32);
        pub fn @add_offset(&mut self, other: FpSlice, c: u32, offset: usize);
        pub fn assign(&mut self, other: FpSlice);
        pub fn shl_assign(&mut self, shift: usize);
        pub fn copy(&mut self) -> (dispatch FpSliceMut<'_>);
        pub fn @add_masked(&mut self, other: FpSlice, c: u32, mask: &[usize]);
        pub fn @add_unmasked(&mut self, other: FpSlice, c: u32, mask: &[usize]);
        pub fn @add_tensor(&mut self, offset: usize, coeff: u32, @left: FpSlice, right: FpSlice);
    }
}

impl FpVectorIterator<'_> {
    dispatch_vector! {
        pub fn skip_n(&mut self, n: usize);
    }
}

impl<R: Repr> std::fmt::Display for FpVectorBase<R> {
    /// # Example
    /// ```
    /// # use fp::vector::FpVector;
    /// # use fp::prime::ValidPrime;
    /// let v = FpVector::from_slice(ValidPrime::new(2), &[0, 1, 0]);
    /// assert_eq!(&format!("{v}"), "[0, 1, 0]");
    /// assert_eq!(&format!("{v:#}"), "010");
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

impl<R: Repr> From<&FpVectorBase<R>> for Vec<u32> {
    fn from(v: &FpVectorBase<R>) -> Self {
        v.iter().collect()
    }
}

impl std::ops::AddAssign<&Self> for FpVector {
    fn add_assign(&mut self, other: &Self) {
        self.add(other, 1);
    }
}

impl Iterator for FpVectorIterator<'_> {
    type Item = u32;

    dispatch_vector! {
        fn @next(&mut self) -> (Option<u32>);
    }
}

impl Iterator for FpVectorNonZeroIterator<'_> {
    type Item = (usize, u32);

    dispatch_vector! {
        fn @next(&mut self) -> (Option<(usize, u32)>);
    }
}

impl<'a> IntoIterator for &'a FpVector {
    type IntoIter = FpVectorIterator<'a>;
    type Item = u32;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl_from!();
impl_try_into!();

// `FpVector`'s serde format routes through `FqVector<Fp<ValidPrime>>`, giving a uniform
// representation across all primes: the prime is encoded in the data, so round-tripping works
// without out-of-band context. The `ext` save relies on this for the quasi-inverses it stores.
//
// Callers whose wire format must stay a flat `Vec<u32>` (e.g. the sseq_gui web frontend, which
// reads vectors as plain JS arrays) should declare their fields as `Vec<u32>` and convert at the
// boundary rather than relying on `FpVector`'s own serde impl.
impl Serialize for FpVector {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use crate::field::Fp;
        let p = self.prime();
        let fq = Fp::new(p);
        let v = FqVector::from_raw_parts(fq, self.len(), self.limbs().to_vec());
        v.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for FpVector {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        use crate::field::{Field, Fp};
        let v: FqVector<Fp<ValidPrime>> = FqVector::deserialize(deserializer)?;
        let p = v.fq().characteristic();
        // Reconstruct an `FpVector` by round-tripping through the binary limb format. The
        // intermediate byte buffer is small and only allocated on deserialize.
        let mut bytes = Vec::new();
        v.to_bytes(&mut bytes).map_err(serde::de::Error::custom)?;
        Self::from_bytes(p, v.len(), &mut &bytes[..]).map_err(serde::de::Error::custom)
    }
}

impl<'a, R: Repr> From<&'a FpVectorBase<R>> for FpSlice<'a> {
    #[inline]
    fn from(value: &'a FpVectorBase<R>) -> Self {
        value.as_slice()
    }
}

impl<'a, R: ReprMut> From<&'a mut FpVectorBase<R>> for FpSliceMut<'a> {
    #[inline]
    fn from(value: &'a mut FpVectorBase<R>) -> Self {
        value.as_slice_mut()
    }
}

#[cfg(test)]
mod tests {
    use rand::Rng;
    use rstest::rstest;

    use crate::{prime::ValidPrime, vector::FpVector};

    fn random_vector(p: u32, dimension: usize) -> Vec<u32> {
        let mut rng = rand::rng();
        (0..dimension).map(|_| rng.random_range(0..p)).collect()
    }

    #[rstest]
    #[trace]
    fn test_add_carry(#[values(2)] p: u32, #[values(10, 20, 70, 100, 1000)] dim: usize) {
        use std::fmt::Write;

        let p = ValidPrime::new(p);
        const E_MAX: usize = 4;
        let pto_the_e_max = (p * p * p * p) * p;
        let mut v = Vec::with_capacity(E_MAX + 1);
        let mut w = Vec::with_capacity(E_MAX + 1);
        for _ in 0..=E_MAX {
            v.push(FpVector::new(p, dim));
            w.push(FpVector::new(p, dim));
        }
        let v_arr = random_vector(pto_the_e_max, dim);
        let w_arr = random_vector(pto_the_e_max, dim);
        for i in 0..dim {
            let mut ev = v_arr[i];
            let mut ew = w_arr[i];
            for e in 0..=E_MAX {
                v[e].set_entry(i, ev % p);
                w[e].set_entry(i, ew % p);
                ev /= p;
                ew /= p;
            }
        }

        println!("in  : {v_arr:?}");
        for (e, val) in v.iter().enumerate() {
            println!("in {e}: {val}");
        }
        println!();

        println!("in  : {w_arr:?}");
        for (e, val) in w.iter().enumerate() {
            println!("in {e}: {val}");
        }
        println!();

        for e in 0..=E_MAX {
            let (first, rest) = v[e..].split_at_mut(1);
            first[0].add_carry(&w[e], 1, rest);
        }

        let mut vec_result = vec![0; dim];
        for (i, entry) in vec_result.iter_mut().enumerate() {
            for e in (0..=E_MAX).rev() {
                *entry *= p;
                *entry += v[e].entry(i);
            }
        }

        for (e, val) in v.iter().enumerate() {
            println!("out{e}: {val}");
        }
        println!();

        let mut comparison_result = vec![0; dim];
        for i in 0..dim {
            comparison_result[i] = (v_arr[i] + w_arr[i]) % pto_the_e_max;
        }
        println!("out : {comparison_result:?}");

        let mut diffs = Vec::new();
        let mut diffs_str = String::new();
        for i in 0..dim {
            if vec_result[i] != comparison_result[i] {
                diffs.push((i, comparison_result[i], vec_result[i]));
                let _ = write!(
                    diffs_str,
                    "\nIn position {} expected {} got {}. v[i] = {}, w[i] = {}.",
                    i, comparison_result[i], vec_result[i], v_arr[i], w_arr[i]
                );
            }
        }
        assert!(diffs.is_empty(), "{}", diffs_str);
    }
}

#[cfg(test)]
mod equality_tests {
    use std::hash::{BuildHasher, RandomState};

    use super::*;

    /// A vector equals the same entries sitting at any offset inside a larger buffer, in both
    /// directions and with the same hash, and differs once an entry differs.
    #[test]
    fn equal_across_storage_and_offset() {
        let primes: &[u32] = if cfg!(feature = "odd-primes") {
            &[2, 3, 5, 7, 11]
        } else {
            &[2]
        };
        let hasher = RandomState::new();
        for &p in primes {
            let p = ValidPrime::new(p);
            let len = 150;
            let entries: Vec<u32> = (0..len as u32).map(|i| (i * 7 + 3) % p.as_u32()).collect();
            let v = FpVector::from_slice(p, &entries);
            for offset in [0, 1, 5, 63, 64, 70] {
                let mut big = FpVector::new(p, offset + len + 9);
                for (i, &e) in entries.iter().enumerate() {
                    big.set_entry(offset + i, e);
                }
                let s = big.slice(offset, offset + len);
                assert!(s == v && v == s, "p = {p}, offset {offset}");
                assert_eq!(
                    hasher.hash_one(s),
                    hasher.hash_one(&v),
                    "p = {p}, offset {offset}"
                );

                big.set_entry(offset + 17, (entries[17] + 1) % p.as_u32());
                assert!(
                    big.slice(offset, offset + len) != v,
                    "p = {p}, offset {offset}"
                );
            }
        }
    }

    /// An owned copy of a slice equals, and hashes like, the vector built from the same entries,
    /// from every offset. At p = 3, 21 entries of 3 bits leave bit 63 unused, and shifting a
    /// slice down used to carry an entry's bit into it.
    #[cfg(feature = "odd-primes")]
    #[test]
    fn to_owned_has_clean_padding() {
        let h = RandomState::new();
        for p in [3, 5, 7] {
            let p = ValidPrime::new(p);
            let entries: Vec<u32> = (0..300_u32)
                .map(|i| (i.wrapping_mul(2654435761) >> 7) % p.as_u32())
                .collect();
            let v = FpVector::from_slice(p, &entries);
            for start in 0..45 {
                for len in [1, 20, 21, 22, 63, 64, 100, 200] {
                    let owned = v.slice(start, start + len).to_owned();
                    let clean = FpVector::from_slice(p, &entries[start..start + len]);
                    assert_eq!(owned, clean, "p={p} start={start} len={len}");
                    assert_eq!(h.hash_one(&owned), h.hash_one(&clean));
                }
            }
        }
    }

    /// Bytes holding an entry that is not a field element are rejected, naming the entry, and
    /// the vector read into is left zero.
    #[cfg(feature = "odd-primes")]
    #[test]
    fn from_bytes_rejects_unreduced() {
        let p = ValidPrime::new(3);
        // Entry 5 (bits 15..18) holds 3.
        let bytes = (3_u64 << 15).to_le_bytes();
        let err = FpVector::from_bytes(p, 10, &mut &bytes[..]).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("entry 5"), "{err}");

        let mut v = FpVector::from_slice(p, &[1; 10]);
        assert!(v.update_from_bytes(&mut &bytes[..]).is_err());
        assert_eq!(v, FpVector::new(p, 10));
    }

    /// `from_raw_parts` trusts its limbs, checking them only in debug builds.
    #[cfg(all(feature = "odd-primes", debug_assertions))]
    #[test]
    #[should_panic(expected = "unreduced entry")]
    fn from_raw_parts_asserts_reduced() {
        use crate::{field::Fp, vector::FqVector};
        let _ = FqVector::from_raw_parts(Fp::new(ValidPrime::new(3)), 10, vec![3 << 15]);
    }

    /// A read that fails partway still leaves zero padding in the limbs it filled.
    #[cfg(feature = "odd-primes")]
    #[test]
    fn failed_read_clears_padding() {
        let p = ValidPrime::new(3);
        let mut v = FpVector::new(p, 43);
        let bytes = (1_u64 << 63).to_le_bytes();
        assert!(v.update_from_bytes(&mut &bytes[..]).is_err());
        let zero = FpVector::new(p, 43);
        assert_eq!(v, zero);
        let h = RandomState::new();
        assert_eq!(h.hash_one(&v), h.hash_one(&zero));
    }

    /// Adding a slice into a target at a different offset, shifting either way, leaves zero
    /// padding: the target equals, and hashes like, the vector built from its entries.
    #[cfg(feature = "odd-primes")]
    #[test]
    fn offset_add_has_clean_padding() {
        let h = RandomState::new();
        for p in [3, 5, 7] {
            let p = ValidPrime::new(p);
            let entries: Vec<u32> = (0..250_u32)
                .map(|i| (i.wrapping_mul(2654435761) >> 7) % p.as_u32())
                .collect();
            let v = FpVector::from_slice(p, &entries);
            for src in 0..25 {
                for dst in 0..25 {
                    for len in [1, 20, 21, 22, 42, 63, 100, 200] {
                        let mut target = FpVector::new(p, dst + len);
                        target
                            .slice_mut(dst, dst + len)
                            .add(v.slice(src, src + len), 1);
                        let mut expected = vec![0; dst];
                        expected.extend_from_slice(&entries[src..src + len]);
                        let clean = FpVector::from_slice(p, &expected);
                        assert_eq!(target, clean, "p={p} src={src} dst={dst} len={len}");
                        assert_eq!(h.hash_one(&target), h.hash_one(&clean));
                    }
                }
            }
        }
    }

    /// Limbs read from bytes lose any bits outside the entries, so the vector equals, and hashes
    /// like, the one built from its entries.
    #[test]
    fn from_bytes_clears_padding() {
        let primes: &[u32] = if cfg!(feature = "odd-primes") {
            &[2, 3, 5, 7]
        } else {
            &[2]
        };
        let h = RandomState::new();
        for &p in primes {
            let p = ValidPrime::new(p);
            // 61 entries leave the last limb short at every prime here, so bit 62 is padding.
            let entries: Vec<u32> = (0..61_u32).map(|i| (i * 7 + 3) % p.as_u32()).collect();
            let clean = FpVector::from_slice(p, &entries);
            let mut bytes = Vec::new();
            clean.to_bytes(&mut bytes).unwrap();
            // At odd primes the top bit of every limb is unused; at p = 2 every bit is an entry.
            if p != 2 {
                for chunk in bytes.chunks_mut(8) {
                    chunk[7] |= 0x80;
                }
            }
            let last = bytes.len() - 1;
            bytes[last] |= 0x40;
            let read = FpVector::from_bytes(p, entries.len(), &mut &bytes[..]).unwrap();
            assert_eq!(read, clean, "p={p}");
            assert_eq!(h.hash_one(&read), h.hash_one(&clean));
        }
    }

    /// Iterators over a slice borrow the vector, not the slice value, so they can be returned
    /// from where the slice was made.
    #[cfg(feature = "odd-primes")]
    #[test]
    fn slice_iterators_outlive_the_slice() {
        fn nonzero(v: &FpVector) -> impl Iterator<Item = (usize, u32)> + '_ {
            v.slice(1, 5).into_iter_nonzero()
        }
        fn entries(v: &FpVector) -> impl Iterator<Item = u32> + '_ {
            v.slice(1, 5).into_iter()
        }
        let v = FpVector::from_slice(ValidPrime::new(3), &[1, 0, 2, 0, 1, 2]);
        assert_eq!(nonzero(&v).collect::<Vec<_>>(), [(1, 2), (3, 1)]);
        assert_eq!(entries(&v).collect::<Vec<_>>(), [0, 2, 0, 1]);
    }

    /// Writing to a borrowed range copies just that range, leaves the source alone, and the
    /// result converts back to the right owned vector.
    #[test]
    fn cow_copies_only_on_write() {
        let p = ValidPrime::new(2);
        let entries: Vec<u32> = (0..300).map(|i| u32::from(i % 3 == 0)).collect();
        let source = FpVector::from_slice(p, &entries);
        let (start, end) = (70, 230);

        let mut cow = source.slice(start, end).into_cow();
        assert!(cow == source.slice(start, end));
        assert_eq!(
            cow.clone().into_owned(),
            source.slice(start, end).to_owned()
        );

        cow.to_mut().set_entry(5, 1 - entries[start + 5]);
        assert_eq!(cow.len(), end - start);
        assert_eq!(cow.entry(5), 1 - entries[start + 5]);
        assert_eq!(source.entry(start + 5), entries[start + 5]);
        for i in (0..end - start).filter(|&i| i != 5) {
            assert_eq!(cow.entry(i), entries[start + i]);
        }

        let owned = FpVector::from_slice(p, &entries).into_cow();
        assert_eq!(owned.into_owned(), source);
    }
}
