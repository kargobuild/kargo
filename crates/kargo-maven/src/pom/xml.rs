//! Reading a POM's XML into a [`Pom`].
//!
//! POMs nest, so this is a streaming parse rather than a deserialization: an
//! element's meaning depends on the path to it, and `<version>` means four
//! different things depending on whether it sits under `<project>`,
//! `<parent>`, a `<dependency>`, or a managed dependency.
//!
//! The parser therefore tracks the open element path and matches on it. Each
//! container it can be inside -- a dependency, an exclusion, the parent, a
//! licence -- is accumulated in an `Option` that the closing tag commits.

use quick_xml::events::Event;
use quick_xml::Reader;

use super::{Dependency, Exclusion, License, ParentRef, Pom};

// The publisher's own promise that a `.module` file sits beside this POM.
const GRADLE_METADATA_MARKER: &str = "published-with-gradle-metadata";

/// Parse a POM XML string into a [`Pom`].
///
/// # Errors
///
/// `KargoError::MavenMetadata` if the XML is malformed. Unrecognised elements
/// are ignored rather than rejected, the way Maven reads a POM.
pub fn parse(xml: &str) -> miette::Result<Pom> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut parse = Parse::default();
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => parse.open(name_of(e.name().as_ref())),
            Ok(Event::Text(ref e)) => parse.text = e.unescape().unwrap_or_default().to_string(),
            Ok(Event::End(_)) => parse.close(),
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(kargo_util::errors::KargoError::MavenMetadata {
                    message: format!("failed to parse POM XML: {e}"),
                }
                .into());
            }
            _ => {}
        }
    }

    parse.pom.gradle_metadata = xml.contains(GRADLE_METADATA_MARKER);
    Ok(parse.pom)
}

fn name_of(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).to_string()
}

#[derive(Default)]
struct Parse {
    pom: Pom,
    /// The open elements, outermost first. `path.join(">")` is what every
    /// match below is written against.
    path: Vec<String>,
    /// Text of the innermost element, which its closing tag consumes.
    text: String,
    dependency: Option<Dependency>,
    exclusion: Option<Exclusion>,
    parent: Option<ParentRef>,
    license: Option<License>,
    /// Whether the open dependency came from `<dependencyManagement>`, which
    /// decides which list it is committed to.
    managed: bool,
}

impl Parse {
    fn at(&self) -> String {
        self.path.join(">")
    }

    fn tag(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }

    // A direct child of `<project>` is two deep: `project>thing`.
    fn under_project(&self) -> bool {
        self.path.len() == 2
    }

    fn open(&mut self, tag: String) {
        self.path.push(tag);
        self.text.clear();

        match self.at().as_str() {
            "project>dependencies>dependency" => self.dependency = Some(Dependency::default()),
            "project>dependencyManagement>dependencies>dependency" => {
                self.managed = true;
                self.dependency = Some(Dependency::default());
            }
            "project>parent" => self.parent = Some(ParentRef::default()),
            "project>licenses>license" => self.license = Some(License::default()),
            path if path.ends_with(">exclusion") && self.dependency.is_some() => {
                self.exclusion = Some(Exclusion::default());
            }
            _ => {}
        }
    }

    fn close(&mut self) {
        self.take_property();
        self.take_dependency_field();
        self.take_parent_field();
        self.take_license_field();
        self.take_project_field();

        if self.at() == "project>modules>module" {
            let module = self.text.clone();
            self.pom.modules.push(module);
        }

        self.path.pop();
        self.text.clear();
    }

    // `<project><properties><key>value</key></properties>`, where the element
    // name is the property name.
    fn take_property(&mut self) {
        if self.path.len() != 3 || self.path.get(1).map(String::as_str) != Some("properties") {
            return;
        }
        let name = self.tag().to_string();
        let value = self.text.clone();
        self.pom.properties.insert(name, value);
    }

    fn take_dependency_field(&mut self) {
        let (at, tag, text) = (self.at(), self.tag().to_string(), self.text.clone());
        let Some(dependency) = self.dependency.as_mut() else {
            return;
        };

        if let Some(exclusion) = self.exclusion.as_mut() {
            match tag.as_str() {
                "groupId" => exclusion.group_id = text,
                "artifactId" => exclusion.artifact_id = Some(text),
                _ => {}
            }
            if at.ends_with(">exclusion") {
                if let Some(exclusion) = self.exclusion.take() {
                    dependency.exclusions.push(exclusion);
                }
            }
        } else if self.path.len() >= 2 && self.path[self.path.len() - 2] == "dependency" {
            match tag.as_str() {
                "groupId" => dependency.group_id = text,
                "artifactId" => dependency.artifact_id = text,
                "version" => dependency.version = Some(text),
                "scope" => dependency.scope = Some(text),
                "optional" => dependency.optional = text.trim() == "true",
                "classifier" => dependency.classifier = Some(text),
                "type" => dependency.type_ = Some(text),
                _ => {}
            }
        }

        if at == "project>dependencies>dependency" || at == "project>dependencyManagement>dependencies>dependency" {
            if let Some(dependency) = self.dependency.take() {
                if self.managed {
                    self.pom.dependency_management.push(dependency);
                } else {
                    self.pom.dependencies.push(dependency);
                }
            }
            self.managed = false;
        }
    }

    fn take_parent_field(&mut self) {
        let (at, text) = (self.at(), self.text.clone());
        let Some(parent) = self.parent.as_mut() else {
            return;
        };

        match at.as_str() {
            "project>parent>groupId" => parent.group_id = text,
            "project>parent>artifactId" => parent.artifact_id = text,
            "project>parent>version" => parent.version = text,
            "project>parent>relativePath" => parent.relative_path = Some(text),
            "project>parent" => self.pom.parent = self.parent.take(),
            _ => {}
        }
    }

    fn take_license_field(&mut self) {
        let (at, text) = (self.at(), self.text.clone());
        let Some(license) = self.license.as_mut() else {
            return;
        };

        match at.as_str() {
            "project>licenses>license>name" => license.name = Some(text),
            "project>licenses>license>url" => license.url = Some(text),
            "project>licenses>license" => {
                if let Some(license) = self.license.take() {
                    self.pom.licenses.push(license);
                }
            }
            _ => {}
        }
    }

    fn take_project_field(&mut self) {
        if !self.under_project() {
            return;
        }
        let text = self.text.clone();
        match self.tag() {
            "groupId" => self.pom.group_id = Some(text),
            "artifactId" => self.pom.artifact_id = Some(text),
            "version" => self.pom.version = Some(text),
            "packaging" => self.pom.packaging = Some(text),
            "name" => self.pom.name = Some(text),
            "description" => self.pom.description = Some(text),
            _ => {}
        }
    }
}
