use algebra::{AlgebraSpec, AlgebraType};
use ext::{
    chain_complex::{ChainComplex, FreeChainComplex},
    utils::{construct, load_module_json},
};
use rstest::rstest;
use sseq::coordinates::Bidegree;

/// Resolving in uneven increments gives the same result as resolving in one go.
#[rstest]
#[trace]
fn test_iterate(
    #[values("S_2", "Ceta", "Joker")] module_name: &str,
    #[values(AlgebraType::Adem, AlgebraType::Milnor)] algebra: AlgebraType,
) {
    check_iterate(module_name, algebra);
}

/// [`test_iterate`] for modules over odd primes.
#[cfg(feature = "odd-primes")]
#[rstest]
#[trace]
fn test_iterate_odd(
    #[values("S_3", "Calpha", "C3")] module_name: &str,
    #[values(AlgebraType::Adem, AlgebraType::Milnor)] algebra: AlgebraType,
) {
    check_iterate(module_name, algebra);
}

/// Resolve `module_name` over `algebra` through a fixed bidegree, once directly and once in
/// uneven increments, and check that the two agree.
fn check_iterate(module_name: &str, algebra: AlgebraType) {
    let json = load_module_json(module_name).unwrap();

    // Asking for a basis the module cannot be built in is an error, not a silent switch.
    if !AlgebraSpec::from_json(&json).unwrap().supports(algebra) {
        assert!(construct((json, algebra), None).is_err());
        return;
    }

    let first = construct((json.clone(), algebra), None).unwrap();
    let second = construct((json, algebra), None).unwrap();

    first.compute_through_bidegree(Bidegree::s_t(20, 20));

    second.compute_through_bidegree(Bidegree::s_t(0, 0));
    second.compute_through_bidegree(Bidegree::s_t(5, 5));
    second.compute_through_bidegree(Bidegree::s_t(10, 7));
    second.compute_through_bidegree(Bidegree::s_t(7, 10));
    second.compute_through_bidegree(Bidegree::s_t(18, 18));
    second.compute_through_bidegree(Bidegree::s_t(14, 14));
    second.compute_through_bidegree(Bidegree::s_t(15, 15));
    second.compute_through_bidegree(Bidegree::s_t(20, 20));

    assert_eq!(
        first.graded_dimension_string(),
        second.graded_dimension_string()
    );
}
