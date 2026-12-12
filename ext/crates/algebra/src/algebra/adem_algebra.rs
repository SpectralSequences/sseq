//! The Steenrod algebra using the Adem basis.

use std::fmt;

use fp::{
    prime::{
        Prime, ValidPrime,
        iter::{BinomialIterator, BitflagIterator},
    },
    vector::{FpSliceMut, FpVector},
};
use itertools::Itertools;
use once::OnceVec;
use rustc_hash::FxHashMap as HashMap;

#[cfg(doc)]
use crate::algebra::SteenrodAlgebra;
use crate::{
    algebra::{
        Algebra, Bialgebra, CoproductTerm, GeneratedAlgebra, UnstableAlgebra,
        combinatorics::{self, MAX_TAU},
    },
    element::AlgebraBasisElement,
};

/// An Adem basis element for the Steenrod algebra.
///
/// To encode an element
/// $$
///     \beta^{\varepsilon_0} P^{i_0}
///     \beta^{\varepsilon_1} P^{i_1}
///     \cdots
///     \beta^{\varepsilon_n} P^{i_n}
///     \beta^{\varepsilon_{n+1}},
/// $$
/// we set
/// $$ \begin{aligned}
/// \mathtt{ps}         &= [i_0, i_1, \ldots, i_n] \\\\
/// \mathtt{bocksteins} &= 000\cdots0\varepsilon_{n+1} \varepsilon_n \cdots \varepsilon_0
/// \end{aligned} $$
#[derive(Debug, Clone)]
pub struct AdemBasisElement {
    /// The degree of the element.
    pub degree: i32,
    /// A bitset of which $\beta$ Bocksteins are in the element's decomposition.
    pub bocksteins: u32,
    /// A list of which Steenrod powers are in the element's decompositions.
    pub ps: Vec<u32>,
    /// Whether to denote the generators as powers $P^i$ or squares $Sq^i$ when using string formatting;
    /// `true` denotes the former.
    pub p_or_sq: bool,
}

/// A Steenrod power $P^i$, or a Bockstein $\beta^\varepsilon$.
#[derive(Debug)]
pub enum PorBockstein {
    P(u32),
    Bockstein(bool),
}

impl AdemBasisElement {
    /// Returns an iterator over the element's decomposition.
    ///
    /// This returns alternating Bocksteins and Ps, but skipping any
    /// `\beta^0` factors.
    fn iter_filtered(&self) -> impl Iterator<Item = PorBockstein> + '_ {
        BitflagIterator::new(self.bocksteins as u64)
            .map(PorBockstein::Bockstein)
            .interleave(self.ps.iter().map(|b| PorBockstein::P(*b)))
            .filter(|b| !matches!(b, PorBockstein::Bockstein(false)))
    }

    fn excess(&self, p: ValidPrime) -> u32 {
        if self.degree < 2 {
            self.degree as u32 // special case these so that self.ps[0] is defined
        } else if p == 2 {
            2 * self.ps[0] - self.ps.iter().sum::<u32>()
        } else {
            2 * (p * self.ps[0] - (p - 1) * self.ps.iter().sum::<u32>()) + 2 * (self.bocksteins & 1)
                - self.bocksteins.count_ones()
        }
    }
}

impl PartialEq for AdemBasisElement {
    fn eq(&self, other: &Self) -> bool {
        self.ps == other.ps && self.bocksteins == other.bocksteins
    }
}

impl Eq for AdemBasisElement {}

impl std::hash::Hash for AdemBasisElement {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.bocksteins.hash(state);
        self.ps.hash(state);
    }
}

impl fmt::Display for AdemBasisElement {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let p_or_sq = if self.p_or_sq { "P" } else { "Sq" };
        let result = self
            .iter_filtered()
            .map(|e| match e {
                PorBockstein::P(exp) => format!("{p_or_sq}{exp}"),
                PorBockstein::Bockstein(_) => "b".to_string(),
            })
            .format(" ");

        write!(f, "{result}")?;
        Ok(())
    }
}

/// Shifts a `Vec`'s elements back by `offset`.
///
/// # Safety
///
/// This function leaves `v` in an invalid state, since `ptr` does not point to
/// the beginning of an allocation after this function completes. Operations
/// which may trigger resizing *must* be avoided, since the allocator will
/// otherwise get extremely confused.
///
/// The sum of `offset`s to calls to this function for a particular `v` must
/// always be positive (i.e., to avoid pointing before the allocation), less
/// than the `v`'s capacity (to avoid pointing after), and zero when `v` is
/// destroyed or resized (for the reasons described above)
unsafe fn shift_vec<T>(v: &mut Vec<T>, offset: isize) {
    let ptr = v.as_ptr();
    let len = v.len();
    let cap = v.capacity();
    let w = std::mem::replace(v, unsafe {
        Vec::from_raw_parts(
            (ptr as *mut T).offset(offset),
            (len as isize - offset) as usize,
            (cap as isize - offset) as usize,
        )
    });
    std::mem::forget(w);
}

/// An [`Algebra`] implementing the Steenrod algebra, using the Adem basis.
pub struct AdemAlgebra {
    p: ValidPrime,
    generic: bool,
    unstable_enabled: bool,

    even_basis_table: OnceVec<Vec<AdemBasisElement>>,
    /// degree -> index -> AdemBasisElement
    basis_table: OnceVec<Vec<AdemBasisElement>>,
    /// degree -> AdemBasisElement -> index
    basis_element_to_index_map: OnceVec<HashMap<AdemBasisElement, usize>>,
    /// degree -> first square -> admissible sequence idx -> result
    multiplication_table: OnceVec<Vec<Vec<FpVector>>>,
    excess_table: OnceVec<Vec<usize>>,
}

impl fmt::Display for AdemAlgebra {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "AdemAlgebra(p={})", self.prime())
    }
}

impl Algebra for AdemAlgebra {
    fn prefix(&self) -> &str {
        "adem"
    }

    fn magic(&self) -> u32 {
        if self.unstable_enabled {
            1 + (self.prime() << 16)
        } else {
            self.prime() << 16
        }
    }

    fn prime(&self) -> ValidPrime {
        self.p
    }

    fn default_filtration_one_products(&self) -> Vec<(String, AlgebraBasisElement)> {
        let mut products = Vec::with_capacity(4);
        let max_degree = if self.generic {
            products.push((
                "a_0".to_string(),
                AdemBasisElement {
                    degree: 1,
                    bocksteins: 1,
                    ps: vec![],
                    p_or_sq: self.prime() != 2,
                },
            ));
            products.push((
                "h_0".to_string(),
                AdemBasisElement {
                    degree: (2 * self.prime() - 2) as i32,
                    bocksteins: 0,
                    ps: vec![1],
                    p_or_sq: self.prime() != 2,
                },
            ));
            (2 * self.prime() - 2) as i32
        } else {
            for i in 0..4 {
                let degree = 1 << i; // degree is 2^hi
                let ps = vec![degree as u32];
                products.push((
                    format!("h_{i}"),
                    AdemBasisElement {
                        degree,
                        bocksteins: 0,
                        ps,
                        p_or_sq: self.prime() != 2,
                    },
                ));
            }
            1 << 3
        };

        self.compute_basis(max_degree);
        products
            .into_iter()
            .map(|(name, b)| {
                let idx = self.basis_element_to_index(&b);
                (name, AlgebraBasisElement::new(b.degree, idx))
            })
            .collect()
    }

    fn compute_basis(&self, max_degree: i32) {
        if self.generic {
            self.generate_basis_generic(max_degree);
            self.generate_basis_element_to_index_map(max_degree);
            self.generate_multiplication_table_generic(max_degree);
        } else {
            self.generate_basis2(max_degree);
            self.generate_basis_element_to_index_map(max_degree);
            self.generate_multiplication_table_2(max_degree);
        }

        if self.unstable_enabled {
            self.generate_excess_table(max_degree);
        }
    }

    fn dimension(&self, degree: i32) -> usize {
        if degree < 0 {
            0
        } else {
            self.basis_table[degree as usize].len()
        }
    }

    fn multiply_basis_elements(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraBasisElement,
    ) {
        self.multiply_inner(result, coeff, r, s, i32::MAX);
    }

    fn basis_element_to_string(&self, b: AlgebraBasisElement) -> String {
        format!("{}", self.basis_element_from_index(b))
    }

    fn basis_element_from_string(&self, mut elt: &str) -> Option<AlgebraBasisElement> {
        use nom::{Parser, sequence::preceded};

        use crate::steenrod_parser::{digits, p_or_sq};

        let q = self.q();

        let mut bocksteins = 0;
        let mut ps = Vec::new();
        let mut degree = 0;
        let mut bockstein_count = 0;

        loop {
            if elt.starts_with('b') {
                elt = &elt[std::cmp::min(2, elt.len())..];
                degree += 1;
                bocksteins += 1 << bockstein_count;
            }
            if elt.is_empty() {
                break;
            }
            let (rem, sqn) = preceded(p_or_sq, digits).parse(elt).ok()?;
            elt = rem;

            ps.push(sqn);
            degree += sqn as i32 * q;

            bockstein_count += 1;
        }

        self.compute_basis(degree);
        self.try_basis_element_to_index(&AdemBasisElement {
            ps,
            bocksteins,
            degree,
            p_or_sq: self.generic,
        })
        .map(|idx| AlgebraBasisElement::new(degree, idx))
    }
}

impl GeneratedAlgebra for AdemAlgebra {
    fn generator_to_string(&self, b: AlgebraBasisElement) -> String {
        let degree = b.degree();
        if self.generic {
            if degree == 1 {
                "b".to_string()
            } else {
                format!("P{}", degree as u32 / (2 * self.prime() - 2))
            }
        } else {
            format!("Sq{degree}")
        }
    }

    fn generators(&self, degree: i32) -> Vec<AlgebraBasisElement> {
        let p = self.prime();
        if degree <= 0 {
            return vec![];
        }
        if self.generic {
            if degree == 1 {
                return vec![AlgebraBasisElement::new(1, 0)];
            }
            // Test if degree is q*p^k.
            let mut temp_degree = degree as u32;
            if !temp_degree.is_multiple_of(2 * (p - 1)) {
                return vec![];
            }
            temp_degree /= 2 * (p - 1);
            while temp_degree.is_multiple_of(p.as_u32()) {
                temp_degree /= p;
            }
            if temp_degree != 1 {
                return vec![];
            }
            let idx = self.basis_element_to_index(&AdemBasisElement {
                degree,
                bocksteins: 0,
                ps: vec![degree as u32 / (2 * p - 2)],
                p_or_sq: self.prime() != 2,
            });
            vec![AlgebraBasisElement::new(degree, idx)]
        } else {
            // I guess we're assuming here that not generic ==> p == 2. There's probably tons of places we assume that though.
            if degree.count_ones() != 1 {
                return vec![];
            }
            let idx = self.basis_element_to_index(&AdemBasisElement {
                degree,
                bocksteins: 0,
                ps: vec![degree as u32],
                p_or_sq: self.prime() != 2,
            });
            vec![AlgebraBasisElement::new(degree, idx)]
        }
    }

    fn decompose_basis_element(
        &self,
        b: AlgebraBasisElement,
    ) -> Vec<(u32, AlgebraBasisElement, AlgebraBasisElement)> {
        if self.generic {
            self.decompose_basis_element_generic(b.degree(), b.idx())
        } else {
            self.decompose_basis_element_2(b.degree(), b.idx())
        }
    }

    /// We return Adem relations $b^2 = 0$, $P^i P^j = \cdots$ for $i < pj$, and $P^i b P^j = \cdots$ for $i < pj + 1$. It suffices to check these because
    /// they generate all relations.
    fn generating_relations(
        &self,
        degree: i32,
    ) -> Vec<Vec<(u32, AlgebraBasisElement, AlgebraBasisElement)>> {
        if self.generic && degree == 2 {
            // beta^2 = 0 is an edge case
            let beta = AlgebraBasisElement::new(1, 0);
            return vec![vec![(1, beta, beta)]];
        }

        let p = self.prime();
        let inadmissible_pairs =
            combinatorics::inadmissible_pairs(p, self.generic, self.q(), degree);
        let mut result = Vec::new();

        for (x, b, y) in inadmissible_pairs {
            let mut relation = Vec::new();
            // Adem relation
            let first_sq = self.beps_pn(0, x);
            let second_sq = self.beps_pn(b, y);
            relation.push((p - 1, first_sq, second_sq));
            for e1 in 0..=b {
                let e2 = b - e1;
                // e1 and e2 determine where a bockstein shows up.
                // e1 determines if a bockstein shows up in front
                // e2 determines if a bockstein shows up in middle
                // So our output term looks like b^{e1} P^{x+y-j} b^{e2} P^{j}
                for j in 0..=x / p {
                    let c = combinatorics::adem_relation_coefficient(p, x, y, j, e1, e2);
                    if c == 0 {
                        continue;
                    }
                    let idx = self.basis_element_to_index(&AdemBasisElement {
                        degree,
                        ps: if j == 0 {
                            vec![x + y]
                        } else {
                            vec![x + y - j, j]
                        },
                        bocksteins: e1 | (e2 << 1),
                        p_or_sq: self.prime() != 2,
                    });
                    relation.push((
                        c,
                        AlgebraBasisElement::new(degree, idx),
                        AlgebraBasisElement::new(0, 0),
                    ));
                }
            }
            result.push(relation);
        }
        result
    }
}

impl UnstableAlgebra for AdemAlgebra {
    fn dimension_unstable(&self, degree: i32, excess: i32) -> usize {
        if degree < 0 || excess < 0 {
            0
        } else if excess < degree {
            self.excess_table[degree as usize][excess as usize]
        } else {
            self.basis_table[degree as usize].len()
        }
    }

    fn multiply_basis_elements_unstable(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraBasisElement,
        excess: i32,
    ) {
        self.multiply_inner(result.copy(), coeff, r, s, excess);
    }
}
// static void AdemAlgebra__initializeFields(AdemAlgebraInternal *algebra, uint p, bool generic, bool unstable);
// uint AdemAlgebra__generateName(AdemAlgebra *algebra); // defined in adem_io
impl AdemAlgebra {
    /// Constructs a new [`AdemAlgebra`].
    pub fn new(p: ValidPrime, unstable_enabled: bool) -> Self {
        let even_basis_table = OnceVec::new();
        let basis_table = OnceVec::new();
        let basis_element_to_index_map = OnceVec::new();
        let multiplication_table = OnceVec::new();
        let excess_table = OnceVec::new();
        Self {
            p,
            generic: p != 2,
            unstable_enabled,
            even_basis_table,
            basis_table,
            basis_element_to_index_map,
            multiplication_table,
            excess_table,
        }
    }

    pub fn generic(&self) -> bool {
        self.generic
    }

    pub fn q(&self) -> i32 {
        if self.generic {
            2 * (self.prime().as_i32() - 1)
        } else {
            1
        }
    }

    fn generate_basis_even(&self, max_degree: i32) {
        let p = self.prime();

        self.even_basis_table.extend(0, |_| {
            vec![AdemBasisElement {
                degree: 0,
                bocksteins: if self.generic { u32::MAX << 1 } else { 0 },
                ps: vec![],
                p_or_sq: p != 2,
            }]
        });

        self.even_basis_table.extend(max_degree as usize, |n| {
            let n = n as i32;

            let mut basis = Vec::new();
            // Put Sqn into the list.
            basis.push(AdemBasisElement {
                degree: n,
                bocksteins: if self.generic { u32::MAX << 2 } else { 0 },
                ps: vec![n as u32],
                p_or_sq: self.prime() != 2,
            });

            // last = last term. We append (last,) to the end of
            // elements of degree n - last whose own last square is
            // at least p * last.
            // In order for this to be possible, this means that p last <= n - last,
            // or (p+1) * last <= n or last <= n/(p+1). We order the squares in decreasing
            // order of their last element so that as we walk over the previous basis
            // when we find a square whose end is too small, we can break.
            for last in (1..=n / (p.as_i32() + 1)).rev() {
                let previous_basis = &self.even_basis_table[(n - last) as usize];
                for prev_elt in previous_basis {
                    let prev_elt_p_len = prev_elt.ps.len();
                    let old_last_sq = prev_elt.ps[prev_elt_p_len - 1] as i32;
                    if old_last_sq < p.as_i32() * last {
                        break;
                    }
                    // Write new basis element to basis element buffer

                    let degree = prev_elt.degree + last;
                    // We're using bocksteins as a bit mask:
                    // A bit in bocksteins shall be set if it's illegal for a bockstein to occur there.
                    let mut bocksteins = prev_elt.bocksteins;
                    if self.generic {
                        bocksteins |= if old_last_sq == p.as_i32() * last {
                            1 << prev_elt_p_len
                        } else {
                            0
                        };
                        bocksteins &= !(1 << (prev_elt_p_len + 1));
                    }
                    let mut ps: Vec<u32> = Vec::with_capacity(prev_elt_p_len + 1);
                    ps.extend_from_slice(&prev_elt.ps);
                    ps.push(last as u32);
                    basis.push(AdemBasisElement {
                        degree,
                        bocksteins,
                        ps,
                        p_or_sq: p != 2,
                    });
                }
            }
            basis
        });
    }

    fn generate_basis2(&self, max_degree: i32) {
        self.generate_basis_even(max_degree);
        self.basis_table.extend(max_degree as usize, |n| {
            let mut table = self.even_basis_table[n].clone();
            if self.unstable_enabled {
                table.sort_by_cached_key(|e| e.excess(fp::prime::TWO));
            }
            table
        });
    }

    // Our approach is to pick the bocksteins and the P's separately and merge.
    fn generate_basis_generic(&self, max_degree: i32) {
        self.generate_basis_even(max_degree);

        let p = self.prime();
        let q = 2 * (p.as_i32() - 1);
        self.basis_table.extend(max_degree as usize, |n| {
            let n = n as i32;
            let residue = n % q;

            let mut basis: Vec<AdemBasisElement> = Vec::new();
            // First we need to know how many bocksteins we'll use so we know how much degree
            // to assign to the Ps. The Ps all have degree divisible by q=2p-2, so num_bs needs to
            // be congruent to degree mod q.
            let num_bs_bound = std::cmp::min(MAX_TAU, (n + 1) as usize);
            for num_bs in (residue as usize..num_bs_bound).step_by(q as usize) {
                let even_basis = &self.even_basis_table[(n as usize - num_bs) / q as usize];

                for elt in even_basis.iter().rev() {
                    if elt.ps.len() + 1 < num_bs {
                        // Not enough space to fit the bs.
                        // Ps ordered in descending length, so none of the later ones will have space either
                        continue;
                    }
                    for bocksteins in BinomialIterator::new(num_bs) {
                        if 32 - bocksteins.leading_zeros() > elt.ps.len() as u32 + 1 {
                            // Too large of a bockstein.
                            break;
                        }
                        // elt.bocksteins contains 1 in locations where the sequence is "just
                        // barely admissible" and so adding a bockstein would make it inadmissible.
                        if bocksteins & elt.bocksteins != 0 {
                            continue;
                        }
                        basis.push(AdemBasisElement {
                            degree: n,
                            bocksteins,
                            ps: elt.ps.clone(),
                            p_or_sq: p != 2,
                        });
                        // BinomialIterator does not have a stopping condition, so we need to stop
                        // manually here
                        if num_bs == 0 {
                            break;
                        }
                    }
                }
            }
            if self.unstable_enabled {
                basis.sort_by_cached_key(|e| e.excess(p));
            }
            basis
        });
    }

    fn generate_basis_element_to_index_map(&self, max_degree: i32) {
        self.basis_element_to_index_map
            .extend(max_degree as usize, |n| {
                let basis = &self.basis_table[n];
                let mut map = HashMap::default();
                map.reserve(basis.len());
                for (i, basis) in basis.iter().enumerate() {
                    map.insert(basis.clone(), i);
                }
                map
            });
    }

    /// The Adem monomial of the basis element `b`.
    pub fn basis_element_from_index(&self, b: AlgebraBasisElement) -> &AdemBasisElement {
        &self.basis_table[b.degree() as usize][b.idx()]
    }

    pub fn try_basis_element_to_index(&self, elt: &AdemBasisElement) -> Option<usize> {
        self.basis_element_to_index_map[elt.degree as usize]
            .get(elt)
            .copied()
    }

    pub fn basis_element_to_index(&self, elt: &AdemBasisElement) -> usize {
        self.try_basis_element_to_index(elt)
            .unwrap_or_else(|| panic!("Didn't find element: {elt:?}"))
    }

    fn tail_of_basis_element_to_index(
        &self,
        elt: &mut AdemBasisElement,
        idx: u32,
        q: u32,
    ) -> usize {
        let degree = elt.degree;
        let bocksteins = elt.bocksteins;
        for i in 0..idx as usize {
            elt.degree -= (q * elt.ps[i] + (elt.bocksteins & 1)) as i32;
            elt.bocksteins >>= 1;
        }
        unsafe {
            shift_vec(&mut elt.ps, idx as isize);
        }
        let result = self.basis_element_to_index(elt);
        unsafe {
            shift_vec(&mut elt.ps, -(idx as isize));
        }
        elt.degree = degree;
        elt.bocksteins = bocksteins;
        result
    }

    fn generate_multiplication_table_2(&self, max_degree: i32) {
        self.multiplication_table.extend(0, |_| Vec::new());

        // degree -> first_square -> admissibile sequence idx -> result vector
        self.multiplication_table.extend(max_degree as usize, |n| {
            let mut table: Vec<Vec<FpVector>> = Vec::with_capacity(n + 1);
            let n = n as i32;

            table.push(Vec::with_capacity(0));
            for x in 1..=n {
                let dimension = self.dimension(n - x);
                table.push(Vec::with_capacity(dimension));
            }
            for x in (1..=n).rev() {
                for idx in 0..self.dimension(n - x) {
                    let res = self.generate_multiplication_table_2_step(&table, n, x, idx);
                    table[x as usize].push(res);
                }
            }
            table
        });
    }

    fn generate_multiplication_table_2_step(
        &self,
        table: &[Vec<FpVector>],
        n: i32,
        x: i32,
        idx: usize,
    ) -> FpVector {
        let output_dimension = self.dimension(n);
        let mut result = FpVector::new(self.prime(), output_dimension);
        let cur_basis_elt = self.basis_element_from_index(AlgebraBasisElement::new(n - x, idx));
        let x = x as u32;
        let mut working_elt = cur_basis_elt.clone();

        // Be careful to deal with the case that cur_basis_elt has length 0
        // If the length is 0 or the sequence is already admissible, we can just write a 1 in the answer
        // and continue.
        if cur_basis_elt.ps.is_empty() || x >= 2 * cur_basis_elt.ps[0] {
            working_elt.ps.insert(0, x);
            working_elt.degree = n;
            let out_idx = self.basis_element_to_index(&working_elt);
            result.add_basis_element(out_idx, 1);
            return result;
        }

        // We now want to decompose Sq^x Sq^y = \sum_j *coef* Sq^{x + y - j} Sq^j.
        let y = working_elt.ps[0];

        let tail_idx = self.tail_of_basis_element_to_index(&mut working_elt, 1, 1);

        for j in 0..=x / 2 {
            if combinatorics::adem_relation_coefficient(fp::prime::TWO, x, y, j, 0, 0) == 0 {
                continue;
            }
            if j == 0 {
                working_elt.ps[0] = x + y;
                working_elt.degree += x as i32;
                // In this case the result is guaranteed to be admissible so we can immediately add it to result
                let out_idx = self.basis_element_to_index(&working_elt);
                result.add_basis_element(out_idx, 1);
                continue;
            }
            // Now we need to reduce Sqj * (rest of Sqs)
            // The answer to this is in the table we're currently making.
            // total degree -> first sq -> idx of rest of squares
            let rest_reduced =
                &self.multiplication_table[(n as u32 - (x + y) + j) as usize][j as usize][tail_idx];
            for (i, _coeff) in rest_reduced.iter_nonzero() {
                // Reduce Sq^{x+y-j} * whatever square using the table in the same degree, larger index
                // Since we're doing the first squares in decreasing order and x + y - j > x,
                // we already calculated this.
                let source = &table[(x + y - j) as usize][i];
                result.add(source, 1);
            }
        }
        result
    }

    fn generate_multiplication_table_generic(&self, max_degree: i32) {
        self.multiplication_table.extend(0, |_| Vec::new());

        let q = 2 * self.prime().as_i32() - 2;
        self.multiplication_table.extend(max_degree as usize, |n| {
            let n = n as i32;
            let mut table: Vec<Vec<FpVector>> = Vec::with_capacity(2 * (n / q + 1) as usize);
            for i in 0..=n / q {
                for b in 0..=1 {
                    // This corresponds to x = 2i + b
                    let dimension = self.dimension(n - q * i - b);
                    table.push(Vec::with_capacity(dimension));
                }
            }
            for i in (0..=n / q).rev() {
                for idx in 0..self.dimension(n - q * i - 1) {
                    let res =
                        self.generate_multiplication_table_generic_step(&table, n, 2 * i + 1, idx);
                    table[1 + 2 * i as usize].push(res);
                }
                if i != 0 {
                    for idx in 0..self.dimension(n - q * i) {
                        let res =
                            self.generate_multiplication_table_generic_step(&table, n, 2 * i, idx);
                        table[2 * i as usize].push(res);
                    }
                }
            }
            table
        });
    }

    /// This function expresses $Sq^x$ (current) in terms of the admissible basis and returns
    /// the result as an FpVector, where (current) is the admissible monomial of degree $n - qx$
    /// (so that $Sq^x)$ (current) has degree $n$) and index `idx`.
    ///
    /// Here $Sq^x$ means $P^{x/2}$ if $x$ is even and $\beta P^{(x-1)/2}$ if $x$ is odd.
    ///
    /// Note that x is always positive.
    fn generate_multiplication_table_generic_step(
        &self,
        table: &[Vec<FpVector>],
        n: i32,
        x: i32,
        idx: usize,
    ) -> FpVector {
        let p: i32 = self.prime().as_i32(); // we use p for the i32 version and self.p for the u32 version
        let q: i32 = 2 * p - 2;

        let x: u32 = x as u32;

        let output_dimension = self.dimension(n);
        let mut result = FpVector::new(self.prime(), output_dimension);

        // If x is just \beta, this is super easy.
        if x == 1 {
            let mut elt = self
                .basis_element_from_index(AlgebraBasisElement::new(n - 1, idx))
                .clone();
            if elt.bocksteins & 1 == 0 {
                elt.bocksteins |= 1;
                elt.degree += 1;
                let index = self.basis_element_to_index(&elt);
                result.add_basis_element(index, 1);
            }
            return result;
        }

        // If x is \beta P^i, it is also easy.
        if x & 1 != 0 {
            let rest_reduced = &self.multiplication_table[n as usize - 1][x as usize - 1][idx];
            for (id, coef) in rest_reduced.iter().enumerate() {
                let mut elt = self
                    .basis_element_from_index(AlgebraBasisElement::new(n - 1, id))
                    .clone();
                // We dispose of all terms with a leading Bockstein
                if elt.bocksteins & 1 == 0 {
                    elt.bocksteins |= 1;
                    elt.degree += 1;
                    let index = self.basis_element_to_index(&elt);
                    result.add_basis_element(index, coef);
                }
            }
            return result;
        }

        // Now there is no Bockstein. We first check if the result is already admissible.
        let i: u32 = x / 2;
        let mut working_elt = self
            .basis_element_from_index(AlgebraBasisElement::new(n - (q * i as i32), idx))
            .clone();

        let b: u32 = working_elt.bocksteins & 1;
        if working_elt.ps.is_empty() || i >= self.prime() * working_elt.ps[0] + b {
            working_elt.ps.insert(0, i);
            working_elt.bocksteins <<= 1;
            working_elt.degree = n;

            let out_idx = self.basis_element_to_index(&working_elt);
            result.add_basis_element(out_idx, 1);
            return result;
        }

        // In other cases, use the Adem relations.
        let j: u32 = working_elt.ps[0];

        let tail_idx = self.tail_of_basis_element_to_index(&mut working_elt, 1, q as u32);

        if b == 0 {
            // We use P^i P^j = \sum ... P^{i + j - k} P^k
            for k in 0..=i / self.prime() {
                let c = combinatorics::adem_relation_coefficient(self.prime(), i, j, k, 0, 0);
                if c == 0 {
                    continue;
                }
                if k == 0 {
                    // We will never need working_elt in the future. We can leave it messed up
                    working_elt.ps[0] = i + j;
                    working_elt.degree = n;
                    let new_index = self.basis_element_to_index(&working_elt);
                    result.add_basis_element(new_index, c);
                    continue;
                }

                let rest_reduced = &self.multiplication_table
                    [(n - q * (i + j - k) as i32) as usize][2 * k as usize][tail_idx];
                for (id, coeff) in rest_reduced.iter().enumerate() {
                    let source = &table[2 * (i + j - k) as usize][id];
                    result.add(source, (c * coeff) % self.prime());
                }
            }
        } else {
            // First treat the k = 0 case.
            // \beta P^{i + j - k} P^i
            let c = combinatorics::adem_relation_coefficient(self.prime(), i, j, 0, 1, 0);
            working_elt.ps[0] = i + j;
            working_elt.degree = n;
            let index = self.basis_element_to_index(&working_elt);
            result.add_basis_element(index, c);

            // P^{i + j - k} \beta P^k. Check if there is \beta following P^k
            if working_elt.bocksteins & 2 == 0 {
                let c = combinatorics::adem_relation_coefficient(self.prime(), i, j, 0, 0, 1);
                working_elt.bocksteins ^= 3; // flip the first two bits, so that it now ends with 10
                let index = self.basis_element_to_index(&working_elt);
                result.add_basis_element(index, c);
            }

            for k in 1..=i / self.prime() {
                // \beta P^{i + j - k} P^k
                let c = combinatorics::adem_relation_coefficient(self.prime(), i, j, k, 1, 0);
                if c != 0 {
                    let rest_reduced = &self.multiplication_table
                        [(n - q * (i + j - k) as i32 - 1) as usize][2 * k as usize][tail_idx];
                    for (id, coeff) in rest_reduced.iter().enumerate() {
                        let source = &table[1 + 2 * (i + j - k) as usize][id];
                        result.add(source, (c * coeff) % self.prime());
                    }
                }

                // P^{i + j - k} \beta P^k
                let c = combinatorics::adem_relation_coefficient(self.prime(), i, j, k, 0, 1);
                if c != 0 {
                    let rest_reduced = &self.multiplication_table
                        [(n - q * (i + j - k) as i32) as usize][1 + 2 * k as usize][tail_idx];
                    for (id, coeff) in rest_reduced.iter().enumerate() {
                        let source = &table[2 * (i + j - k) as usize][id];
                        result.add(source, (c * coeff) % self.prime());
                    }
                }
            }
        }
        result
    }

    /// Adds `coeff` times the product `r * s` to `result`, computed as in
    /// [`UnstableAlgebra::multiply_basis_elements_unstable`] with excess `excess` (`i32::MAX` for
    /// the stable product).
    pub fn multiply_inner(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraBasisElement,
        excess: i32,
    ) {
        let (r_degree, r_index) = (r.degree(), r.idx());
        let (s_degree, s_index) = (s.degree(), s.idx());
        if coeff == 0 {
            return;
        }
        assert!(r_index < self.dimension(r_degree));
        assert!(s_index < self.dimension_unstable(s_degree, excess));

        if s_degree == 0 {
            if r_index >= self.dimension_unstable(r_degree, excess) {
                return;
            }
            result.add_basis_element(r_index, coeff);
            return;
        }
        let r = self.basis_element_from_index(r);
        let s = self.basis_element_from_index(s);
        let mut monomial = AdemBasisElement {
            degree: r.degree + s.degree,
            bocksteins: 0,
            ps: Vec::with_capacity(r.ps.len() + s.ps.len()),
            p_or_sq: self.prime() != 2,
        };
        if self.generic && (r.bocksteins >> r.ps.len()) & s.bocksteins & 1 == 1 {
            // If there is a bockstein at the end of r and one at the beginning of s, these run into each other
            // and the output is 0.
            return;
        } else if self.generic {
            monomial.bocksteins = r.bocksteins;
            monomial.bocksteins |= s.bocksteins << (r.ps.len());
        }

        monomial.ps.extend_from_slice(&r.ps);
        monomial.ps.extend_from_slice(&s.ps);

        let stop_early = true;
        let index_to_check_for_admissibility = r.ps.len() as i32 - 1;
        if self.generic {
            // If r ends in a bockstein, we need to move it over because we consider
            // the monomial from right to left in chunks like bP^i. The b from the end of r gets donated
            // to the P from the beginning of s.
            let leading_degree = r.degree - ((r.bocksteins >> r.ps.len()) & 1) as i32;
            self.make_mono_admissible_generic(
                result,
                coeff,
                &mut monomial,
                index_to_check_for_admissibility,
                leading_degree,
                excess,
                stop_early,
            );
        } else {
            let leading_degree = r.degree;
            self.make_mono_admissible_2(
                result,
                &mut monomial,
                index_to_check_for_admissibility,
                leading_degree,
                excess,
                stop_early,
            );
        }
    }

    pub fn make_mono_admissible(
        &self,
        result: FpSliceMut,
        coeff: u32,
        monomial: &mut AdemBasisElement,
        excess: i32,
    ) {
        let q = if self.generic {
            2 * self.prime() - 2
        } else {
            1
        };
        let mut leading_degree = monomial.degree - (q * monomial.ps[monomial.ps.len() - 1]) as i32;
        let idx = monomial.ps.len() as i32 - 2;
        let stop_early = false;
        if self.generic {
            leading_degree -= ((monomial.bocksteins >> (monomial.ps.len() - 1)) & 1) as i32;
            self.make_mono_admissible_generic(
                result,
                coeff,
                monomial,
                idx,
                leading_degree,
                excess,
                stop_early,
            );
        } else {
            self.make_mono_admissible_2(result, monomial, idx, leading_degree, excess, stop_early);
        }
    }

    /// Reduce a Steenrod monomial at the prime 2.
    /// # Arguments:
    ///  * `algebra` - an Adem algebra. This would be a method of class AdemAlgebra.
    ///  * `result`  - Where we put the result
    ///  * `monomial` - a not necessarily admissible Steenrod monomial which we will reduce.
    ///    We destroy monomial->Ps.
    ///  * `idx` - the only index to check for inadmissibility in the input (we assume that we've gotten
    ///    our input as a product of two admissible sequences.)
    ///  * `leading_degree` - the degree of the squares between 0 and idx (so of length idx + 1)
    fn make_mono_admissible_2(
        &self,
        mut result: FpSliceMut,
        monomial: &mut AdemBasisElement,
        mut idx: i32,
        mut leading_degree: i32,
        excess: i32,
        stop_early: bool,
    ) {
        while idx < 0
            || idx as usize == monomial.ps.len() - 1
            || monomial.ps[idx as usize] >= 2 * monomial.ps[idx as usize + 1]
        {
            if idx < 0 || stop_early {
                // Admissible so write monomial to result.
                let idx = self.basis_element_to_index(monomial);
                // If excess is too large, quit. It's faster to check this by comparing idx to dimension
                // than to use fromIndex because fromIndex dereferences a hash map.
                if idx >= self.dimension_unstable(monomial.degree, excess) {
                    return;
                }
                result.add_basis_element(idx, 1);
                return;
            }
            leading_degree -= monomial.ps[idx as usize] as i32;
            idx -= 1;
        }
        let idx = idx as usize;
        let adm_idx = self.tail_of_basis_element_to_index(monomial, idx as u32 + 1, 1);
        let x = monomial.ps[idx] as i32;
        let tail_degree = monomial.degree - leading_degree + x;
        let reduced_tail = &self.multiplication_table[tail_degree as usize][x as usize][adm_idx];

        let mut new_monomial = AdemBasisElement {
            degree: monomial.degree,
            bocksteins: 0,
            ps: monomial.ps[0..idx].to_vec(),
            p_or_sq: self.prime() != 2,
        };

        for (it_idx, _value) in reduced_tail.iter_nonzero() {
            let cur_tail_basis_elt =
                self.basis_element_from_index(AlgebraBasisElement::new(tail_degree, it_idx));
            new_monomial.ps.truncate(idx);
            new_monomial.ps.extend_from_slice(&cur_tail_basis_elt.ps);
            self.make_mono_admissible_2(
                result.copy(),
                &mut new_monomial,
                idx as i32 - 1,
                leading_degree - x,
                excess,
                stop_early,
            );
        }
    }

    fn make_mono_admissible_generic(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        monomial: &mut AdemBasisElement,
        mut idx: i32,
        mut leading_degree: i32,
        excess: i32,
        stop_early: bool,
    ) {
        let p = self.prime();
        let q = 2 * p - 2;
        // Check for admissibility
        let b1 = if idx >= 0 {
            (monomial.bocksteins >> idx) & 1
        } else {
            0
        };
        let b2 = (monomial.bocksteins >> (idx + 1)) & 1;
        while idx < 0
            || idx == monomial.ps.len() as i32 - 1
            || monomial.ps[idx as usize] >= p * monomial.ps[idx as usize + 1] + b2
        {
            if idx < 0 || stop_early {
                // Admissible so write monomial to result.
                let idx = self.basis_element_to_index(monomial);
                if idx >= self.dimension_unstable(monomial.degree, excess) {
                    return;
                }
                result.add_basis_element(idx, coeff);
                return;
            }
            leading_degree -= (q * monomial.ps[idx as usize]) as i32;
            leading_degree -= ((monomial.bocksteins >> idx) & 1) as i32;
            idx -= 1;
        }
        let idx = idx as usize;
        let adm_idx = self.tail_of_basis_element_to_index(monomial, idx as u32 + 1, q);
        // Notice how much we avoid bockstein twiddling here. It's all hidden in multiplication_table =)
        let x = monomial.ps[idx];
        let bx = (x << 1) + b1;
        let tail_degree = monomial.degree - leading_degree + (q * x + b1) as i32;
        let reduced_tail = &self.multiplication_table[tail_degree as usize][bx as usize][adm_idx];
        let mut new_monomial = AdemBasisElement {
            degree: monomial.degree,
            bocksteins: 0,
            ps: monomial.ps[0..idx].to_vec(),
            p_or_sq: self.prime() != 2,
        };

        for (it_idx, it_value) in reduced_tail.iter_nonzero() {
            let cur_tail_basis_elt =
                self.basis_element_from_index(AlgebraBasisElement::new(tail_degree, it_idx));
            new_monomial.ps.truncate(idx);
            new_monomial.ps.extend_from_slice(&cur_tail_basis_elt.ps);
            new_monomial.bocksteins = monomial.bocksteins & ((1 << idx) - 1);
            new_monomial.bocksteins |= cur_tail_basis_elt.bocksteins << idx;
            let new_leading_degree = leading_degree - (q * x + b1) as i32;
            self.make_mono_admissible_generic(
                result.copy(),
                (coeff * it_value) % p,
                &mut new_monomial,
                idx as i32 - 1,
                new_leading_degree,
                excess,
                stop_early,
            );
        }
    }

    fn decompose_basis_element_2(
        &self,
        degree: i32,
        idx: usize,
    ) -> Vec<(u32, AlgebraBasisElement, AlgebraBasisElement)> {
        let b = self.basis_element_from_index(AlgebraBasisElement::new(degree, idx));
        if b.ps.len() > 1 {
            let degree_first = b.ps[0] as i32;
            let degree_rest = b.degree - b.ps[0] as i32;
            let ps_rest = b.ps[1..].to_vec();
            let idx_first = self.basis_element_to_index(&AdemBasisElement {
                degree: degree_first,
                bocksteins: 0,
                ps: vec![b.ps[0]],
                p_or_sq: self.prime() != 2,
            });
            let idx_rest = self.basis_element_to_index(&AdemBasisElement {
                degree: degree_rest,
                bocksteins: 0,
                ps: ps_rest,
                p_or_sq: self.prime() != 2,
            });
            return vec![(
                1,
                AlgebraBasisElement::new(degree_first, idx_first),
                AlgebraBasisElement::new(degree_rest, idx_rest),
            )];
        }
        let sq = b.ps[0];
        let tz = sq.trailing_zeros();
        let first_sq = 1 << tz;
        let second_sq = sq ^ first_sq;
        let first_degree = first_sq as i32;
        let second_degree = second_sq as i32;
        let first_idx = self.basis_element_to_index(&AdemBasisElement {
            degree: first_degree,
            bocksteins: 0,
            ps: vec![first_sq],
            p_or_sq: self.prime() != 2,
        });
        let second_idx = self.basis_element_to_index(&AdemBasisElement {
            degree: second_degree,
            bocksteins: 0,
            ps: vec![second_sq],
            p_or_sq: self.prime() != 2,
        });
        let mut out_vec = FpVector::new(fp::prime::TWO, self.dimension(degree));
        let first = AlgebraBasisElement::new(first_degree, first_idx);
        let second = AlgebraBasisElement::new(second_degree, second_idx);
        self.multiply_basis_elements(out_vec.as_slice_mut(), 1, first, second);
        out_vec.set_entry(idx, 0);
        let mut result = vec![(1, first, second)];
        for (i, _v) in out_vec.iter_nonzero() {
            result.extend(self.decompose_basis_element_2(degree, i));
        }
        result
    }

    fn decompose_basis_element_generic(
        &self,
        degree: i32,
        idx: usize,
    ) -> Vec<(u32, AlgebraBasisElement, AlgebraBasisElement)> {
        let p = self.prime();
        let b = self.basis_element_from_index(AlgebraBasisElement::new(degree, idx));
        let leading_bockstein_idx = 1; // << (b.ps.len());
        if b.bocksteins & leading_bockstein_idx != 0 {
            let mut b_new = b.clone();
            b_new.bocksteins ^= leading_bockstein_idx;
            b_new.degree -= 1;
            let first_degree = 1;
            let first_idx = 0;
            let rest_degree = b_new.degree;
            let rest_idx = self.basis_element_to_index(&b_new);
            return vec![(
                1,
                AlgebraBasisElement::new(first_degree, first_idx),
                AlgebraBasisElement::new(rest_degree, rest_idx),
            )];
        }
        if b.bocksteins != 0 || b.ps.len() != 1 {
            let first_degree = (b.ps[0] * 2 * (p - 1)) as i32;
            let rest_degree = b.degree - first_degree;
            let ps_first = vec![b.ps[0]];
            let ps_rest = b.ps[1..].to_vec();
            let first = AdemBasisElement {
                degree: first_degree,
                bocksteins: 0,
                ps: ps_first,
                p_or_sq: self.prime() != 2,
            };
            let rest = AdemBasisElement {
                degree: rest_degree,
                bocksteins: b.bocksteins >> 1,
                ps: ps_rest,
                p_or_sq: self.prime() != 2,
            };
            let first_idx = self.basis_element_to_index(&first);
            let rest_idx = self.basis_element_to_index(&rest);
            return vec![(
                1,
                AlgebraBasisElement::new(first_degree, first_idx),
                AlgebraBasisElement::new(rest_degree, rest_idx),
            )];
        }

        let sq = b.ps[0];
        let mut pow = 1;
        {
            let mut temp_sq = sq;
            while temp_sq.is_multiple_of(p.as_u32()) {
                temp_sq /= p;
                pow *= p;
            }
        }

        let first_sq = pow;
        let second_sq = sq - first_sq;
        let first_degree = (first_sq * 2 * (p - 1)) as i32;
        let second_degree = (second_sq * 2 * (p - 1)) as i32;
        let first_idx = self.basis_element_to_index(&AdemBasisElement {
            degree: first_degree,
            bocksteins: 0,
            ps: vec![first_sq],
            p_or_sq: self.prime() != 2,
        });
        let second_idx = self.basis_element_to_index(&AdemBasisElement {
            degree: second_degree,
            bocksteins: 0,
            ps: vec![second_sq],
            p_or_sq: self.prime() != 2,
        });
        let mut out_vec = FpVector::new(p, self.dimension(degree));
        let first = AlgebraBasisElement::new(first_degree, first_idx);
        let second = AlgebraBasisElement::new(second_degree, second_idx);
        self.multiply_basis_elements(out_vec.as_slice_mut(), 1, first, second);
        let mut result = Vec::new();
        let c = out_vec.entry(idx);
        assert!(c != 0);
        let c_inv = fp::prime::inverse(p, p - c);
        result.push((((p - 1) * c_inv) % p, first, second));
        out_vec.set_entry(idx, 0);
        for (i, v) in out_vec.iter_nonzero() {
            let (c, t1, t2) = self.decompose_basis_element_generic(degree, i)[0];
            result.push(((c_inv * c * v) % p, t1, t2));
        }
        result
    }

    /// Return the basis element $\beta^e P^x$, or `None` if the element is not present.
    pub fn try_beps_pn(&self, e: u32, x: u32) -> Option<AlgebraBasisElement> {
        if x == 0 && e == 1 {
            return Some(AlgebraBasisElement::new(1, 0));
        } else if x == 0 {
            return Some(AlgebraBasisElement::new(0, 0));
        }

        let p = self.prime();
        let q = if self.generic { 2 * p - 2 } else { 1 };
        let degree = (x * q + e) as i32;
        self.try_basis_element_to_index(&AdemBasisElement {
            degree,
            bocksteins: e,
            ps: vec![x],
            p_or_sq: self.prime() != 2,
        })
        .map(|index| AlgebraBasisElement::new(degree, index))
    }

    /// The basis element $\beta^e P^x$, which must be present.
    pub fn beps_pn(&self, e: u32, x: u32) -> AlgebraBasisElement {
        self.try_beps_pn(e, x).unwrap()
    }
}

impl AdemAlgebra {
    fn generate_excess_table(&self, max_degree: i32) {
        let p = self.prime();
        self.excess_table.extend(max_degree as usize, |n| {
            let mut new_entry = Vec::with_capacity(n);
            let mut cur_excess = 0;
            for (i, elt) in self.basis_table[n].iter().enumerate() {
                let excess = elt.excess(p);
                for _ in cur_excess..excess {
                    new_entry.push(i);
                }
                cur_excess = excess;
            }
            let dim = self.dimension(n as i32);
            for _ in cur_excess..n as u32 {
                new_entry.push(dim);
            }
            new_entry
        });
    }
}

impl Bialgebra for AdemAlgebra {
    fn decompose(&self, x: AlgebraBasisElement) -> Vec<AlgebraBasisElement> {
        let elt = self.basis_element_from_index(x);
        let beta = AlgebraBasisElement::new(1, 0);
        if self.generic {
            let mut result = Vec::with_capacity(elt.ps.len() * 2 + 1);
            let mut bockstein = elt.bocksteins;
            for item in &elt.ps {
                if bockstein & 1 == 1 {
                    result.push(beta);
                }
                bockstein >>= 1;
                result.push(self.beps_pn(0, *item));
            }
            if bockstein & 1 == 1 {
                result.push(beta);
            }
            result.reverse();
            result
        } else {
            elt.ps
                .iter()
                .rev()
                .map(|i| AlgebraBasisElement::new(*i as i32, 0))
                .collect::<Vec<_>>()
        }
    }

    fn coproduct(&self, x: AlgebraBasisElement) -> Vec<CoproductTerm> {
        let (op_deg, op_idx) = (x.degree(), x.idx());
        let b = AlgebraBasisElement::new;
        if self.generic {
            if op_deg == 1 {
                vec![(b(1, 0), b(0, 0)), (b(0, 0), b(1, 0))]
            } else {
                let q = self.prime() * 2 - 2;
                let op_deg = op_deg as u32;
                assert_eq!(op_deg % q, 0);

                (0..=op_deg / q)
                    .map(|j| (self.beps_pn(0, j), self.beps_pn(0, op_deg / q - j)))
                    .collect::<Vec<_>>()
            }
        } else {
            assert_eq!(op_idx, 0);
            (0..=op_deg)
                .map(|j| (b(j, 0), b(op_deg - j, 0)))
                .collect::<Vec<_>>()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _; // Needed for write! macro for String

    use rstest::rstest;

    use super::*;
    use crate::element::AlgebraElementRef;

    #[rstest(p, max_degree, case(2, 32), case(3, 120))]
    #[trace]
    fn test_adem_decompose(p: u32, max_degree: i32) {
        let p = ValidPrime::new(p);
        let algebra = AdemAlgebra::new(p, false);
        algebra.compute_basis(max_degree);
        for i in 1..=max_degree {
            let dim = algebra.dimension(i);
            let gens = algebra.generators(i);
            println!("i : {i}, gens : {gens:?}");
            let mut out_vec = FpVector::new(p, dim);
            for j in 0..dim {
                let b = AlgebraBasisElement::new(i, j);
                if gens.contains(&b) {
                    continue;
                }
                for (coeff, first, second) in algebra.decompose_basis_element(b) {
                    print!(
                        "{} * {} * {}  +  ",
                        coeff,
                        algebra.basis_element_to_string(first),
                        algebra.basis_element_to_string(second)
                    );
                    algebra.multiply_basis_elements(out_vec.as_slice_mut(), coeff, first, second);
                }
                assert!(
                    out_vec.entry(j) == 1,
                    "{} != {}",
                    algebra.basis_element_to_string(b),
                    algebra.element_to_string(AlgebraElementRef::new(i, out_vec.as_slice()))
                );
                out_vec.set_entry(j, 0);
                assert!(
                    out_vec.is_zero(),
                    "\n{} != {}",
                    algebra.basis_element_to_string(b),
                    algebra.element_to_string(AlgebraElementRef::new(i, out_vec.as_slice()))
                );
            }
        }
    }

    #[test]
    fn try_beps_pn_adem() {
        let p = ValidPrime::new(2);
        let algebra = AdemAlgebra::new(p, false);
        algebra.compute_basis(32);

        // For valid inputs the non-panicking variant agrees with `beps_pn`.
        for x in 0..=32 {
            assert_eq!(algebra.try_beps_pn(0, x), Some(algebra.beps_pn(0, x)));
            assert!(algebra.try_beps_pn(0, x).is_some());
        }
        // Hard-coded special cases (x == 0).
        assert_eq!(
            algebra.try_beps_pn(0, 0),
            Some(AlgebraBasisElement::new(0, 0))
        );
        assert_eq!(
            algebra.try_beps_pn(1, 0),
            Some(AlgebraBasisElement::new(1, 0))
        );

        // At p = 2 every Sq^x is admissible, so once its degree is computed the
        // lookup always succeeds: the unrestricted Adem algebra has no genuine
        // `None` case to exhibit here (cf. the profiled Milnor test).
    }

    #[test]
    fn try_basis_element_to_string_adem() {
        let p = ValidPrime::new(2);
        let algebra = AdemAlgebra::new(p, false);
        algebra.compute_basis(8);

        let b = AlgebraBasisElement::new;

        // Valid basis elements: the non-panicking variant agrees with the
        // panicking `basis_element_to_string` and returns `Some`.
        for d in 0..=8 {
            for i in 0..algebra.dimension(d) {
                assert_eq!(
                    algebra.try_basis_element_to_string(b(d, i)),
                    Some(algebra.basis_element_to_string(b(d, i))),
                );
            }
        }

        // Negative degree returns `None` rather than panicking.
        assert_eq!(algebra.try_basis_element_to_string(b(-1, 0)), None);

        // Out-of-range index returns `None` rather than panicking (key guard).
        assert_eq!(algebra.try_basis_element_to_string(b(1, 999)), None);
    }

    #[test]
    fn basis_element_from_string_total_adem() {
        let p = ValidPrime::new(2);
        let algebra = AdemAlgebra::new(p, false);
        // Compute high enough that the degrees of all parsed candidates below
        // (including the inadmissible Sq1 Sq2 in degree 3) are available, so we
        // exercise the now-`None` lookup path rather than an uncomputed degree.
        algebra.compute_basis(8);

        // Sanity: valid admissible names round-trip through the canonical string.
        for name in ["Sq1", "Sq2", "Sq2 Sq1"] {
            let b = algebra
                .basis_element_from_string(name)
                .unwrap_or_else(|| panic!("expected Some for {name}"));
            assert_eq!(algebra.basis_element_to_string(b), name);
        }

        // Syntactically-valid names that name no basis element must return `None`
        // (they previously panicked in `basis_element_to_index`).
        //
        // "Sq0" parses to ps=[0], degree 0 -- no such basis element exists.
        assert_eq!(algebra.basis_element_from_string("Sq0"), None);
        // "Sq1 Sq2" parses to the inadmissible ps=[1,2], degree 3. Its degree is
        // computed, so this hits the basis lookup, which finds nothing.
        assert_eq!(algebra.basis_element_from_string("Sq1 Sq2"), None);
    }

    use crate::module::ModuleFailedRelationError;
    #[rstest(p, max_degree, case(2, 32), case(3, 120))]
    #[trace]
    fn test_adem_relations(p: u32, max_degree: i32) {
        let p = ValidPrime::new(p);
        let algebra = AdemAlgebra::new(p, false);
        algebra.compute_basis(max_degree);
        let mut output_vec = FpVector::new(p, 0);
        for i in 1..=max_degree {
            let output_dim = algebra.dimension(i);
            output_vec.set_scratch_vector_size(output_dim);
            let relations = algebra.generating_relations(i);
            for relation in relations {
                for &(coeff, r, s) in &relation {
                    algebra.multiply_basis_elements(output_vec.as_slice_mut(), coeff, r, s);
                }
                if !output_vec.is_zero() {
                    let mut relation_string = String::new();
                    for &(coeff, r, s) in &relation {
                        let _ = write!(
                            relation_string,
                            "{} * {} * {}  +  ",
                            coeff,
                            algebra.basis_element_to_string(r),
                            algebra.basis_element_to_string(s)
                        );
                    }
                    relation_string.pop();
                    relation_string.pop();
                    relation_string.pop();
                    relation_string.pop();
                    relation_string.pop();
                    let value_string =
                        algebra.element_to_string(AlgebraElementRef::new(i, output_vec.as_slice()));
                    panic!(
                        "{}",
                        ModuleFailedRelationError {
                            relation: relation_string,
                            value: value_string
                        }
                    );
                }
            }
        }
    }

    #[rstest]
    #[trace]
    #[case(2, 32)]
    #[case(3, 106)]
    fn test_adem_string(#[case] p: u32, #[case] max_degree: i32) {
        let p = ValidPrime::new(p);
        let algebra = AdemAlgebra::new(p, false);
        algebra.compute_basis(max_degree);
        for t in 0..max_degree {
            for i in 0..algebra.dimension(t) {
                let b = AlgebraBasisElement::new(t, i);
                let elt = algebra.basis_element_to_string(b);
                assert_eq!(
                    Some(b),
                    algebra.basis_element_from_string(&elt),
                    "Error parsing {elt}"
                );
            }
            for b in algebra.generators(t) {
                let elt = algebra.generator_to_string(b);
                assert_eq!(
                    Some(b),
                    algebra.basis_element_from_string(&elt),
                    "Error parsing {elt}"
                );
            }
        }
    }
}
