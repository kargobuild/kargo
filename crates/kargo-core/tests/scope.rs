//! What a package is needed for: how the scopes reduce, and how they are read
//! back.

use kargo_core::lockfile::{settled, Lockfile};

fn scopes(of: &[&str]) -> Vec<String> {
    of.iter().map(|scope| (*scope).to_string()).collect()
}

#[test]
fn a_scope_another_already_covers_is_dropped() {
    assert_eq!(
        settled(&scopes(&["compile", "runtime", "test"])),
        scopes(&["compile"]),
        "a compile dependency is on the runtime and test paths by definition"
    );
}

#[test]
fn two_scopes_neither_of_which_covers_the_other_both_stand() {
    assert_eq!(
        settled(&scopes(&["provided", "runtime"])),
        scopes(&["provided", "runtime"]),
        "provided is on the compile path and runtime is not, so neither answers for the other"
    );
}

#[test]
fn a_processor_scope_survives_a_library_one() {
    assert_eq!(
        settled(&scopes(&["compile", "ksp"])),
        scopes(&["compile", "ksp"]),
        "a jar that runs a processor stays on the processor path whatever else it is"
    );
}

#[test]
fn one_scope_is_written_as_a_string() {
    let one: Lockfile = toml::from_str(
        "[[package]]\nname = \"guava\"\ngroup = \"com.google.guava\"\nversion = \"33.0.0-jre\"\nscope = \"test\"\n",
    )
    .expect("a scope written as a string parses");

    assert_eq!(one.package[0].scope, scopes(&["test"]), "a string is one scope");
    assert!(
        one.to_toml().expect("writes").contains("scope = \"test\""),
        "and it is written back the way every package that is needed one way always has been"
    );
}

#[test]
fn several_scopes_are_written_as_a_list() {
    let many: Lockfile = toml::from_str("[[package]]\nname = \"room-compiler\"\ngroup = \"androidx.room\"\nversion = \"2.6.1\"\nscope = [\"compile\", \"ksp\"]\n").expect("a list of scopes parses");

    assert_eq!(
        many.package[0].scope,
        scopes(&["compile", "ksp"]),
        "the list is every scope"
    );
    assert!(
        many.to_toml()
            .expect("writes")
            .contains("scope = [\"compile\", \"ksp\"]"),
        "and a package needed more than one way keeps all of them"
    );
}

#[test]
fn no_scope_at_all_means_compile() {
    let bare: Lockfile =
        toml::from_str("[[package]]\nname = \"guava\"\ngroup = \"com.google.guava\"\nversion = \"33.0.0-jre\"\n")
            .expect("a package with no scope parses");

    assert_eq!(
        bare.package[0].scopes(),
        vec!["compile"],
        "which is what almost every package records, so the file omits it"
    );
}
