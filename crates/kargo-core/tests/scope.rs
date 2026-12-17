//! What a package is needed for: how the scopes reduce, which target they
//! belong to, and how they are read back.

use kargo_core::lockfile::{settled, Lockfile, Need, Scopes};

fn scopes(of: &[&str]) -> Vec<String> {
    of.iter().map(|scope| (*scope).to_string()).collect()
}

fn need(scope: &str, targets: &[&str]) -> Need {
    Need {
        scope: scope.to_string(),
        targets: scopes(targets),
    }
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
fn needs_every_target_shares_collapse_to_one_list() {
    let built = Scopes::from_needs(&[
        need("compile", &["jvm", "ios-arm64"]),
        need("ksp", &["jvm", "ios-arm64"]),
    ]);

    assert_eq!(
        built,
        Scopes::Every(scopes(&["compile", "ksp"])),
        "no target needs it differently, so a table keyed by target would say the same thing twice"
    );
}

#[test]
fn a_target_that_needs_it_differently_keeps_its_own_scopes() {
    let built = Scopes::from_needs(&[need("compile", &["jvm"]), need("test", &["ios-arm64"])]);

    assert_eq!(
        built.for_target("jvm"),
        vec!["compile"],
        "the JVM declared it as a dependency"
    );
    assert_eq!(
        built.for_target("ios-arm64"),
        vec!["test"],
        "and iOS asked for it to test with, which is not the same answer"
    );
}

#[test]
fn a_target_a_wider_need_also_reaches_takes_the_wider_scope() {
    let built = Scopes::from_needs(&[need("compile", &["jvm", "ios-arm64"]), need("test", &["ios-arm64"])]);

    assert_eq!(
        built,
        Scopes::Every(scopes(&["compile"])),
        "iOS compiles against it as well as testing with it, so both targets have the same answer"
    );
}

#[test]
fn one_scope_is_written_as_a_string() {
    let one: Lockfile = toml::from_str(
        "[[package]]\nname = \"guava\"\ngroup = \"com.google.guava\"\nversion = \"33.0.0-jre\"\nscope = \"test\"\n",
    )
    .expect("a scope written as a string parses");

    assert_eq!(
        one.package[0].scope,
        Scopes::Every(scopes(&["test"])),
        "a string is one scope"
    );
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
        Scopes::Every(scopes(&["compile", "ksp"])),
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
fn scopes_that_differ_by_target_are_written_as_a_table() {
    let split: Lockfile = toml::from_str(
        "[[package]]\nname = \"core\"\ngroup = \"org.example\"\nversion = \"1.0\"\n\n[package.scope]\njvm = \"compile\"\nios-arm64 = \"test\"\n",
    )
    .expect("a table of scopes by target parses");

    assert_eq!(
        split.package[0].scopes_for("jvm"),
        vec!["compile"],
        "the JVM compiles against it"
    );
    assert_eq!(
        split.package[0].scopes_for("ios-arm64"),
        vec!["test"],
        "and iOS only tests with it"
    );

    let written = split.package[0].scope.clone();
    let round_tripped: Lockfile = toml::from_str(&split.to_toml().expect("writes")).expect("what it writes it reads");
    assert_eq!(
        round_tripped.package[0].scope, written,
        "a table survives the write, so the distinction is not lost on the next build"
    );
}

#[test]
fn a_target_the_table_does_not_name_needs_it_for_nothing() {
    let split: Lockfile = toml::from_str(
        "[[package]]\nname = \"core\"\ngroup = \"org.example\"\nversion = \"1.0\"\n\n[package.scope]\njvm = \"compile\"\n",
    )
    .expect("a table of scopes by target parses");

    assert!(
        split.package[0].scopes_for("ios-arm64").is_empty(),
        "nothing recorded it for iOS, so iOS has no classpath to put it on"
    );
    assert_eq!(
        split.package[0].scopes(),
        vec!["compile"],
        "while a reader with no target in mind still sees what it is needed for"
    );
}

#[test]
fn nothing_needed_it_anywhere_records_nothing() {
    assert_eq!(
        Scopes::from_needs(&[]),
        Scopes::Every(Vec::new()),
        "a package nothing needed is not a package every target needs for nothing"
    );
}

#[test]
fn a_table_that_names_no_target_survives_the_write() {
    let none: Lockfile = toml::from_str(
        "[[package]]
name = \"core\"
group = \"org.example\"
version = \"1.0\"
scope = {}
",
    )
    .expect("an empty table parses");

    let round_tripped: Lockfile = toml::from_str(&none.to_toml().expect("writes")).expect("what it writes it reads");
    assert!(
        round_tripped.package[0].scopes_for("jvm").is_empty(),
        "dropping the table would read back as the default compile and put the package on a          classpath it was written to stay off"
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
