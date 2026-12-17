//! What a package is needed for: the scopes it was resolved in, which targets
//! each belongs to, and how they are written.

use std::collections::BTreeMap;

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// One thing a package is needed for, and by which targets.
///
/// The input [`Scopes`] is built from, never written to a file: a path through
/// the graph needs a package in one scope, for the targets that path reaches,
/// and what the file records is what those add up to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Need {
    /// `compile`, `runtime`, `provided`, `test`, `ksp` or `kapt`.
    pub scope: String,
    /// The targets this path reaches, by kebab name.
    pub targets: Vec<String>,
}

/// The scopes a package was resolved in.
///
/// One list for almost every package, because almost every package is needed
/// the same way by every target that needs it at all. A library one target
/// compiles against while another only tests with is the exception, and one
/// list for it would put a test-only jar on a compile classpath.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scopes {
    /// The same scopes whatever target needs it. Empty means `compile`.
    Every(Vec<String>),
    /// Scopes that differ between targets, by kebab name.
    PerTarget(BTreeMap<String, Vec<String>>),
}

impl Default for Scopes {
    fn default() -> Self {
        Self::Every(Vec::new())
    }
}

impl Scopes {
    /// What each path needed the package for, added up.
    ///
    /// Collapses to one list wherever the targets agree, which keeps the
    /// per-target form for the packages that actually need it.
    pub fn from_needs(needs: &[Need]) -> Self {
        let mut by_target: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for need in needs {
            for target in &need.targets {
                by_target.entry(target.clone()).or_default().push(need.scope.clone());
            }
        }
        for scopes in by_target.values_mut() {
            *scopes = settled(scopes);
        }

        match agreed(&by_target) {
            Some(shared) => Self::Every(shared),
            // Nothing needed it anywhere, which is not the same as a table that
            // names no target: the first is a package with nothing recorded,
            // and the second says every target needs it for nothing.
            None if by_target.is_empty() => Self::Every(Vec::new()),
            None => Self::PerTarget(by_target),
        }
    }

    /// Every scope the package was resolved in, for a reader that does not
    /// have one target in mind. Never empty: nothing recorded means `compile`.
    pub fn all(&self) -> Vec<&str> {
        let scopes: Vec<&str> = match self {
            Self::Every(scopes) => scopes.iter().map(String::as_str).collect(),
            Self::PerTarget(by_target) => {
                let mut found: Vec<&str> = by_target.values().flatten().map(String::as_str).collect();
                found.sort_unstable();
                found.dedup();
                found
            }
        };
        if scopes.is_empty() {
            return vec!["compile"];
        }
        scopes
    }

    /// The scopes `target` needs the package in.
    pub fn for_target(&self, target: &str) -> Vec<&str> {
        match self {
            Self::Every(_) => self.all(),
            Self::PerTarget(by_target) => by_target
                .get(target)
                .map(|scopes| scopes.iter().map(String::as_str).collect())
                .unwrap_or_default(),
        }
    }

    /// Whether nothing is recorded, which the file omits the field for.
    ///
    /// A table always counts as recorded, empty or not: dropping it would read
    /// back as the default `compile` and put the package on a classpath it was
    /// written to stay off.
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Every(scopes) if scopes.is_empty())
    }
}

/// The one list every target agrees on, where they do.
fn agreed(by_target: &BTreeMap<String, Vec<String>>) -> Option<Vec<String>> {
    let mut found = by_target.values();
    let first = found.next()?;
    found.all(|scopes| scopes == first).then(|| first.clone())
}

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

/// Whether a package recorded in `recorded` is already on every classpath
/// `wanted` would put it on.
///
/// Coverage rather than equality: a dev-dependency something else compiles
/// against records `compile`, which is on the test path too, and asking the
/// file for the literal `test` beside it would call a current lockfile stale
/// on every build.
pub fn answers(recorded: &[&str], wanted: &str) -> bool {
    recorded.iter().any(|scope| *scope == wanted || covers(scope, wanted))
}

/// One scope, or a list of them.
fn one_or_many<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    struct Read;

    impl<'de> Visitor<'de> for Read {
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

    deserializer.deserialize_any(Read)
}

impl<'de> Deserialize<'de> for Scopes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Read;

        impl<'de> Visitor<'de> for Read {
            type Value = Scopes;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a scope, a list of scopes, or a table of them by target")
            }

            fn visit_str<E: serde::de::Error>(self, scope: &str) -> Result<Self::Value, E> {
                Ok(Scopes::Every(vec![scope.to_string()]))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut scopes = Vec::new();
                while let Some(scope) = seq.next_element::<String>()? {
                    scopes.push(scope);
                }
                Ok(Scopes::Every(scopes))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut by_target = BTreeMap::new();
                while let Some(target) = map.next_key::<String>()? {
                    by_target.insert(target, map.next_value_seed(OneOrMany)?);
                }
                Ok(Scopes::PerTarget(by_target))
            }
        }

        deserializer.deserialize_any(Read)
    }
}

/// A map value read as one scope or a list of them.
struct OneOrMany;

impl<'de> serde::de::DeserializeSeed<'de> for OneOrMany {
    type Value = Vec<String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        one_or_many(deserializer)
    }
}

impl Serialize for Scopes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Every(scopes) => Written(scopes).serialize(serializer),
            Self::PerTarget(by_target) => {
                serializer.collect_map(by_target.iter().map(|(target, scopes)| (target, Written(scopes))))
            }
        }
    }
}

/// A target's scopes, written as a string where it is needed one way.
struct Written<'a>(&'a Vec<String>);

impl Serialize for Written<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0.as_slice() {
            [only] => serializer.serialize_str(only),
            scopes => serializer.collect_seq(scopes),
        }
    }
}
