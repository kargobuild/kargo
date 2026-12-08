//! Gradle Module Metadata: the `.module` file published beside a POM.
//!
//! A POM says what an artifact depends on. A `.module` says which artifact a
//! consumer should take: it lists the module's *variants* -- JVM api, JVM
//! runtime, iOS arm64, and so on -- each with the attributes that decide
//! whether a given consumer can use it, and most of them pointing at a
//! per-platform coordinate. That is how one line in a manifest,
//! `io.ktor:ktor-client-core`, serves every Kotlin platform.
//!
//! [`select`] is the matching; [`store`] is where the files come from.

mod select;
mod store;

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

pub use select::Criteria;
use select::{CATEGORY, LIBRARY};
pub use store::{cached, resolve};

/// The extension a Gradle Module Metadata file is published under.
pub const EXTENSION: &str = "module";

/// A parsed Gradle Module Metadata document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Module {
    /// The format the file was written in, e.g. `1.1`. Read but not enforced:
    /// the fields this uses have not changed across the 1.x series.
    pub format_version: String,
    /// The coordinate the file describes.
    pub component: Component,
    /// The variants a consumer chooses between.
    #[serde(default)]
    pub variants: Vec<Variant>,
}

/// The coordinate a `.module` file describes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Component {
    /// Maven group id.
    pub group: String,
    /// Maven artifact id, which Gradle calls the module.
    pub module: String,
    /// The version.
    pub version: String,
}

/// One consumable form of a module.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Variant {
    /// The variant's name, which is what a diagnostic and `Kargo.lock` quote.
    pub name: String,
    /// The attributes a consumer matches against.
    #[serde(default)]
    pub attributes: BTreeMap<String, Attribute>,
    /// Where this variant's files actually live, when they are published
    /// under a coordinate of their own.
    #[serde(rename = "available-at")]
    pub available_at: Option<Redirect>,
    /// What this variant provides. Absent means the module's own coordinate,
    /// and a variant that names something else is a different library sharing
    /// the coordinate -- `kotlin-test`'s JUnit integrations, for instance.
    pub capabilities: Option<Vec<Capability>>,
    /// The files the variant publishes.
    #[serde(default)]
    pub files: Vec<File>,
}

/// An attribute value, which Gradle Module Metadata allows to be a string, a
/// boolean or a number.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Attribute {
    /// The common case, e.g. `"org.gradle.usage": "java-api"`.
    Text(String),
    /// A flag, e.g. `"org.jetbrains.kotlin.native.enableEndorsedLibs": false`.
    Flag(bool),
    /// A number, e.g. `"org.gradle.jvm.version": 8`.
    Number(i64),
}

/// The coordinate a variant's files were published under.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Redirect {
    /// Maven group id of the module holding the files.
    pub group: String,
    /// Maven artifact id of the module holding the files.
    pub module: String,
    /// Its version, which need not match the module that points at it.
    pub version: String,
}

/// A capability a variant provides.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capability {
    /// The capability's group.
    pub group: String,
    /// The capability's name.
    pub name: String,
    /// Its version, which plays no part in matching here.
    pub version: Option<String>,
}

/// A file a variant publishes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct File {
    /// The name the file is published under.
    pub name: String,
    /// Where to fetch it, relative to the module's directory.
    pub url: String,
}

impl fmt::Display for Attribute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(value) => f.write_str(value),
            Self::Flag(value) => write!(f, "{value}"),
            Self::Number(value) => write!(f, "{value}"),
        }
    }
}

impl Module {
    /// `group:module`, the coordinate the file describes.
    pub fn coordinate(&self) -> String {
        format!(
            "{}:{}:{}",
            self.component.group, self.component.module, self.component.version
        )
    }

    /// The variants a consumer could take, which is every variant providing
    /// the module's own coordinate as a library.
    ///
    /// A module with none of these is not a variant-aware artifact: a BOM
    /// publishes `org.gradle.category` `platform`, and a documentation-only
    /// module publishes sources and javadoc. Both resolve from their POM.
    pub fn library_variants(&self) -> impl Iterator<Item = &Variant> {
        self.variants
            .iter()
            .filter(|variant| variant.provides(&self.component) && variant.is_library())
    }

    /// The variant names a diagnostic lists, comma-separated.
    pub fn variant_names(&self) -> String {
        self.variants
            .iter()
            .map(|variant| variant.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Variant {
    /// The value of one attribute, whatever JSON type it was written as.
    pub fn attribute(&self, name: &str) -> Option<String> {
        self.attributes.get(name).map(ToString::to_string)
    }

    /// Whether this variant provides the module's own coordinate.
    ///
    /// A variant declaring capabilities that do not include it belongs to a
    /// different library published under the same coordinate, and taking it
    /// would resolve the wrong artifact.
    pub fn provides(&self, component: &Component) -> bool {
        match self.capabilities.as_ref() {
            None => true,
            Some(capabilities) => capabilities
                .iter()
                .any(|cap| cap.group == component.group && cap.name == component.module),
        }
    }

    /// Whether this variant publishes a library, as opposed to documentation
    /// or a platform. An absent `org.gradle.category` means library.
    pub fn is_library(&self) -> bool {
        self.attribute(CATEGORY).is_none_or(|category| category == LIBRARY)
    }
}

/// Parse a `.module` file.
///
/// # Errors
///
/// `KargoError::MavenMetadata` if the JSON is malformed, is not Gradle Module
/// Metadata, or redirects a variant to a coordinate that addresses a path of
/// its own. Unrecognised fields are ignored, so a newer format version still
/// reads.
pub fn parse(json: &str) -> miette::Result<Module> {
    let module: Module = serde_json::from_str(json).map_err(|e| kargo_util::errors::KargoError::MavenMetadata {
        message: format!("failed to parse Gradle Module Metadata: {e}"),
    })?;
    addressable_redirects(&module)?;
    Ok(module)
}

// A redirect is the coordinate a later request and cache write are built from,
// so one that addresses a path of its own makes the whole file unusable --
// which is the POM fallback, the same answer a file that does not parse gets.
fn addressable_redirects(module: &Module) -> miette::Result<()> {
    for at in module
        .variants
        .iter()
        .filter_map(|variant| variant.available_at.as_ref())
    {
        if let Some(part) = crate::repository::escapes_layout(&at.group, &at.module, &at.version) {
            return Err(kargo_util::errors::KargoError::MavenMetadata {
                message: format!(
                    "{}: the redirect to {}:{}:{} addresses a path outside the repository \
                     layout at `{part}`",
                    module.coordinate(),
                    at.group,
                    at.module,
                    at.version
                ),
            }
            .into());
        }
    }
    Ok(())
}
