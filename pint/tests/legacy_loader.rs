//! The legacy loader against `tests/projects/*`: golden models, and the round trip through
//! `pint migrate`, in place.
//!
//! Golden files live in `tests/golden/`; regenerate them with `PINT_BLESS=1 cargo test -p pint`.
//! Projects are loaded from copies with `tests/fixtures/<project>` added (see its README).

mod common;

use common::{golden, normalized, project_copy};
use pint::load::{LoadOptions, load};
use pint::model::Origin;

/// The golden model of a legacy project.
fn model_matches_golden(name: &str) {
    let (_dir, root) = project_copy(name);
    let model = load(&root, &LoadOptions::default())
        .unwrap_or_else(|e| panic!("{name}: {e}"))
        .model;
    assert!(matches!(model.origin, Origin::Legacy { .. }), "{name}");
    golden(&format!("{name}.model.json"), &normalized(&model, &root));
}

/// Legacy load, then `pint migrate` in place, then v3 load: the same model.
fn model_round_trips(name: &str) {
    let (_dir, root) = project_copy(name);
    let legacy = load(&root, &LoadOptions::default())
        .unwrap_or_else(|e| panic!("{name}: {e}"))
        .model;
    let out = tempfile::tempdir().unwrap();
    let validated = legacy.validate(pint::model::ValidateOptions {
        require_lock: false,
    });
    let migrated = if validated.is_ok() {
        pint::migrate::migrate(&root, &Default::default())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        root.clone()
    } else {
        // `pint migrate` refuses a project that does not validate; the writer still round-trips
        // its model.
        let err = pint::migrate::migrate(&root, &Default::default()).unwrap_err();
        assert!(err.to_string().contains("failed to load"), "{name}: {err}");
        pint::migrate::write_v3(&legacy, out.path()).unwrap_or_else(|e| panic!("{name}: {e}"));
        out.path().to_path_buf()
    };
    let v3 = load(&migrated, &LoadOptions::default())
        .unwrap_or_else(|e| panic!("{name}: the migrated project does not load: {e}"))
        .model;
    assert_eq!(v3.origin, Origin::V3, "{name}");
    // The writer restamps the lock with the v3 requirements digest; the images carry over.
    let (mut legacy, mut v3) = (legacy.normalized(), v3.normalized());
    for lock in [&mut legacy.lock, &mut v3.lock].into_iter().flatten() {
        lock.digest.clear();
    }
    assert_eq!(legacy, v3, "{name}");
}

macro_rules! project_tests {
    ($($module:ident => $name:literal),* $(,)?) => {$(
        mod $module {
            #[test]
            fn model_matches_golden() {
                super::model_matches_golden($name);
            }

            #[test]
            fn model_round_trips() {
                super::model_round_trips($name);
            }
        }
    )*};
}

project_tests! {
    project1 => "project1",
    local_kit => "local-kit",
    external_kit => "external-kit",
    guest_images_kit => "guest-images-kit",
    guest_images_graph => "guest-images-graph",
}
