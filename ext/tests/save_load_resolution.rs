use std::sync::Arc;

use algebra::module::homomorphism::ModuleHomomorphism;
use ext::{
    chain_complex::{ChainComplex, FreeChainComplex},
    secondary::{SecondaryLift, SecondaryResolution},
    utils::construct_standard,
};
use sseq::coordinates::Bidegree;

#[test]
fn test_save_load() {
    let tempdir = tempfile::TempDir::new().unwrap();
    let mut resolution1 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();

    resolution1.compute_through_bidegree(Bidegree::s_t(10, 6));
    resolution1.compute_through_bidegree(Bidegree::s_t(6, 10));
    resolution1.should_save = false;

    let resolution2 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();

    resolution2.compute_through_bidegree(Bidegree::s_t(10, 6));
    resolution2.compute_through_bidegree(Bidegree::s_t(6, 10));

    assert_eq!(
        resolution1.graded_dimension_string(),
        resolution2.graded_dimension_string()
    );

    assert_eq!(
        resolution1.differential(5).quasi_inverse(7),
        resolution2.differential(5).quasi_inverse(7)
    );
}

/// Resolving once with the Adem algebra and then attempting to reuse the same save dir with the
/// Milnor algebra must fail loudly via the `bind_to_algebra` check, not silently mix data from
/// the two bases. Resurrected from the pre-zarr `wrong_algebra` test in master.
#[test]
#[should_panic(expected = "different algebra")]
fn test_wrong_algebra() {
    let tempdir = tempfile::TempDir::new().unwrap();
    let resolution1 =
        construct_standard::<false, _, _>("S_2@adem", Some(tempdir.path().into())).unwrap();
    resolution1.compute_through_bidegree(Bidegree::s_t(2, 2));

    construct_standard::<false, _, _>("S_2@milnor", Some(tempdir.path().into())).unwrap();
}

/// One save holds several complexes: resolving a different module into the same save keeps each
/// module's data apart, and each reloads its own.
#[test]
fn test_two_complexes_share_a_save() {
    let tempdir = tempfile::TempDir::new().unwrap();
    let max = Bidegree::n_s(8, 4);
    let resolve = |spec: &str| {
        let resolution =
            construct_standard::<false, _, _>(spec, Some(tempdir.path().into())).unwrap();
        resolution.compute_through_stem(max);
        resolution.graded_dimension_string()
    };

    let sphere = resolve("S_2");
    // Same Steenrod algebra at p = 2, but a different module (the mod-2 Moore complex).
    let moore = resolve("C2");
    assert_ne!(sphere, moore);

    assert_eq!(resolve("S_2"), sphere);
    assert_eq!(resolve("C2"), moore);
}

/// The stable and unstable resolutions over the Milnor algebra use different bases, so each keeps
/// its own data in a shared save.
#[test]
fn test_stable_and_unstable_share_a_save() {
    let tempdir = tempfile::TempDir::new().unwrap();
    let max = Bidegree::n_s(8, 4);
    let unstable =
        construct_standard::<true, _, _>("S_2@milnor", Some(tempdir.path().into())).unwrap();
    unstable.compute_through_stem(max);
    drop(unstable);

    let fresh = construct_standard::<false, _, _>("S_2@milnor", None).unwrap();
    fresh.compute_through_stem(max);
    for _ in 0..2 {
        let stable =
            construct_standard::<false, _, _>("S_2@milnor", Some(tempdir.path().into())).unwrap();
        stable.compute_through_stem(max);
        assert_eq!(
            stable.graded_dimension_string(),
            fresh.graded_dimension_string()
        );
    }
    assert_eq!(ext::save::list_complexes(tempdir.path()).unwrap().len(), 2);
}

/// Nassau's algorithm and the standard one resolve a module differently, so each keeps its own
/// data in a shared save, and each reloads its own.
#[test]
fn test_two_algorithms_share_a_save() {
    use ext::utils::construct_nassau;

    let tempdir = tempfile::TempDir::new().unwrap();
    let max = Bidegree::n_s(8, 4);
    for _ in 0..2 {
        let nassau = construct_nassau("S_2", Some(tempdir.path().into())).unwrap();
        nassau.compute_through_stem(max);
        let standard =
            construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
        standard.compute_through_stem(max);
        assert_eq!(
            nassau.graded_dimension_string(),
            standard.graded_dimension_string()
        );
    }
    assert_eq!(ext::save::list_complexes(tempdir.path()).unwrap().len(), 2);
}

/// A directory holding a save in the format before the zarr store is refused rather than silently
/// recomputed beside the old files.
#[test]
fn test_old_format_dir() {
    let tempdir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(tempdir.path().join("differentials")).unwrap();
    let Err(err) = construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())) else {
        panic!("opened a directory in the old format");
    };
    assert!(format!("{err:#}").contains("format before"), "{err:#}");
}

#[test]
fn test_save_load_stem() {
    let tempdir = tempfile::TempDir::new().unwrap();

    let resolution1 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();

    resolution1.compute_through_stem(Bidegree::n_s(10, 10));

    let resolution2 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();

    resolution2.compute_through_stem(Bidegree::n_s(10, 10));

    assert_eq!(
        resolution1.graded_dimension_string(),
        resolution2.graded_dimension_string()
    );

    assert_eq!(
        resolution1.differential(5).quasi_inverse(7),
        resolution2.differential(5).quasi_inverse(7)
    );
}

#[test]
fn test_save_load_resume() {
    let tempdir = tempfile::TempDir::new().unwrap();

    let resolution1 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
    resolution1.compute_through_stem(Bidegree::n_s(14, 8));

    let resolution2 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
    resolution2.compute_through_stem(Bidegree::n_s(14, 8));

    resolution1.compute_through_stem(Bidegree::n_s(19, 5));
    resolution2.compute_through_stem(Bidegree::n_s(19, 5));

    assert_eq!(
        resolution1.graded_dimension_string(),
        resolution2.graded_dimension_string()
    );
}

#[test]
fn test_load_smaller() {
    let tempdir = tempfile::TempDir::new().unwrap();

    let resolution1 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
    resolution1.compute_through_stem(Bidegree::n_s(14, 8));

    let resolution2 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
    resolution2.compute_through_stem(Bidegree::n_s(8, 5));
}

#[test]
fn test_load_secondary() {
    let tempdir = tempfile::TempDir::new().unwrap();

    let mut resolution1 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
    resolution1.load_quasi_inverse = false;
    resolution1.compute_through_stem(Bidegree::n_s(10, 4));

    let lift1 = SecondaryResolution::new(Arc::new(resolution1));
    lift1.initialize_homotopies();
    lift1.compute_composites();
    lift1.compute_intermediates();
    lift1.compute_homotopies();

    // Load the resolution and extend further
    let mut resolution2 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
    resolution2.load_quasi_inverse = false;
    resolution2.compute_through_stem(Bidegree::n_s(15, 8));

    let lift2 = SecondaryResolution::new(Arc::new(resolution2));
    lift2.initialize_homotopies();
    lift2.compute_composites();
    lift2.compute_homotopies();

    // Check that we have correct result
    assert_eq!(lift2.homotopy(3).homotopies.hom_k(16), vec![vec![1]]);

    // Now try to load a smaller resolution
    let mut resolution3 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
    resolution3.load_quasi_inverse = false;
    resolution3.compute_through_stem(Bidegree::n_s(12, 5));

    let lift3 = SecondaryResolution::new(Arc::new(resolution3));
    lift3.initialize_homotopies();
    lift3.compute_composites();
    lift3.compute_homotopies();
}

/// A save directory holds one database, which records each complex's module spec (its identity,
/// and what it is rebuilt from), label and algebra.
#[test]
fn test_save_is_one_database() {
    let tempdir = tempfile::TempDir::new().unwrap();

    let mut resolution =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
    // Naming the resolution records a human-readable label on its complex, mirroring how the CLI
    // labels its resolutions.
    resolution.set_name("S_2".into());
    resolution.compute_through_bidegree(Bidegree::s_t(3, 3));

    assert!(tempdir.path().join("save.db").exists());
    let complexes = ext::save::list_complexes(tempdir.path()).unwrap();
    let [complex] = &complexes[..] else {
        panic!("expected one complex, found {complexes:?}");
    };
    assert_eq!(complex.kind, "standard");
    assert_eq!(complex.name.as_deref(), Some("S_2"));
    assert_eq!(complex.algebra_prefix, "milnor");
    assert!(!complex.spec.is_null());
}

/// A save created through `construct` is self-describing: `construct_from_save` can rebuild the
/// complex from the directory alone, without the caller re-supplying the `"S_2"` spec, and the
/// reconstructed resolution resumes the cached data.
#[test]
fn test_construct_from_save() {
    use ext::utils::{construct_from_save, construct_standard};

    let tempdir = tempfile::TempDir::new().unwrap();

    let resolution1 =
        construct_standard::<false, _, _>("S_2", Some(tempdir.path().into())).unwrap();
    resolution1.compute_through_stem(Bidegree::n_s(10, 6));

    // Reopen the directory without telling the code what module it holds.
    let resolution2 = construct_from_save(tempdir.path()).unwrap();
    resolution2.compute_through_stem(Bidegree::n_s(10, 6));

    assert_eq!(
        resolution1.graded_dimension_string(),
        resolution2.graded_dimension_string()
    );

    // Extending past the saved range still works, confirming a genuine resumable resolution
    // rather than a read-only view.
    resolution2.compute_through_stem(Bidegree::n_s(14, 8));
}

/// Pointing `construct_from_save` at a directory that was never populated (no recorded spec) is a
/// clean error, not a panic.
#[test]
fn test_construct_from_save_missing_spec() {
    use ext::utils::construct_from_save;

    let tempdir = tempfile::TempDir::new().unwrap();
    assert!(construct_from_save(tempdir.path()).is_err());
}
