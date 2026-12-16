//! What a package is needed for: the scopes it was resolved in, and how they
//! are written.

use serde::de::{SeqAccess, Visitor};
use serde::{Deserializer, Serializer};

/// The classpaths a scope puts a package on.
///
/// Scopes are not a scale. `provided` is on the compile path and `runtime` is
/// not, so neither of those two says anything about the other, and a package
/// can be needed in both. What they compare on is the set below: a scope whose
/// paths another scope already covers adds nothing to a reader.
fn paths(scope: &str) -> Option<&'static [&'static str]> {
    match scope {
        "compile" => Some(&["compile", "runtime", "test"]),
        "provided" => Some(&["compile", "test"]),
        "runtime" => Some(&["runtime", "test"]),
        "test" => Some(&["test"]),
        _ => None,
    }
}

/// The scopes worth recording, which is every one another does not already
/// cover.
///
/// A `compile` dependency is on the runtime and test paths by definition, so
/// recording those beside it says nothing. The processor scopes and
/// [`TOOL_SCOPE`](super::TOOL_SCOPE) are on their own paths and are never
/// covered: a jar that runs an annotation processor stays on the processor path
/// whatever else the code does with it.
pub fn settled(scopes: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = scopes
        .iter()
        .filter(|scope| !scopes.iter().any(|other| covers(other, scope)))
        .cloned()
        .collect();
    kept.sort();
    kept.dedup();
    kept
}

fn covers(wider: &str, scope: &str) -> bool {
    let (Some(wide), Some(covered)) = (paths(wider), paths(scope)) else {
        return false;
    };
    wider != scope && covered.iter().all(|path| wide.contains(path))
}

/// Reads a scope written as one string or as a list of them.
pub(super) fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    struct OneOrMany;

    impl<'de> Visitor<'de> for OneOrMany {
        type Value = Vec<String>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a scope, or a list of scopes")
        }

        fn visit_str<E: serde::de::Error>(self, scope: &str) -> Result<Self::Value, E> {
            Ok(vec![scope.to_string()])
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut scopes = Vec::new();
            while let Some(scope) = seq.next_element::<String>()? {
                scopes.push(scope);
            }
            Ok(scopes)
        }
    }

    deserializer.deserialize_any(OneOrMany)
}

/// Writes a single scope as a string, keeping the shape every package that is
/// needed one way has always had, and several as a list.
pub(super) fn write<S: Serializer>(scopes: &[String], serializer: S) -> Result<S::Ok, S::Error> {
    match scopes {
        [only] => serializer.serialize_str(only),
        _ => serializer.collect_seq(scopes),
    }
}
