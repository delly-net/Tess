//! v0.4 M14: cross-module name resolution, `pub` visibility, canonical type
//! identity and the E3002/E3010/E3011 diagnostics.

mod common;

use common::*;

#[test]
fn private_items_are_rejected() {
    for (fixture_path, needle) in [
        ("err/private_fn/main.tess", "hidden"),
        ("err/private_field/main.tess", "hidden"),
        ("err/private_method/main.tess", "hidden"),
    ] {
        let (code, output) = check_json(&fixture(fixture_path));
        assert_eq!(code, 1, "{fixture_path}: {output}");
        assert!(has_code(&output, "E3002"), "{fixture_path}: {output}");
        assert!(output.contains(needle), "{fixture_path}: {output}");
    }
}

#[test]
fn public_declarations_may_not_expose_private_types() {
    let (code, output) = check_json(&fixture("err/private_in_pub/usemod.tess"));
    assert_eq!(code, 1, "{output}");
    assert!(has_code(&output, "E3010"), "{output}");
    assert!(output.contains("secret.tess"), "{output}");
}

#[test]
fn foreign_impls_are_rejected() {
    let (code, output) = check_json(&fixture("err/foreign_impl/main.tess"));
    assert_eq!(code, 1, "{output}");
    assert!(has_code(&output, "E3011"), "{output}");
    assert!(output.contains("model::Point"), "{output}");
}

#[test]
fn cross_module_types_constants_methods_and_aliases_run() {
    let (code, stdout) = run(&fixture("ok/types/main.tess"));
    assert_eq!(code, 0);
    // 1 + 2 (add) + 10 (MAX) + 7 (Point::norm) = 20; root Point.x = 7;
    // alias Coord = 5; enum variant keeps the program working.
    assert_eq!(stdout, "20 7 5 1\n");
}

#[test]
fn same_path_with_two_aliases_points_at_one_module() {
    let (code, stdout) = run(&fixture("ok/aliases/main.tess"));
    assert_eq!(code, 0);
    assert_eq!(stdout, "10\n");
}
