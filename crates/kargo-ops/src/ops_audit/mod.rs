//! Operation: scan resolved dependencies for known vulnerabilities via OSV.

use std::path::Path;
use std::time::Instant;

use kargo_core::lockfile::Lockfile;
use kargo_core::manifest::Manifest;
use kargo_maven::cache::LocalCache;
use kargo_maven::download;
use kargo_resolver::resolver;
use kargo_util::ui;
use reqwest::Client;

/// Options for `kargo audit`.
#[derive(Default)]
pub struct AuditOptions {
    /// Minimum severity to report: "low", "moderate", "high", "critical".
    pub fail_on: Option<String>,
    /// CVE IDs to ignore (from `[audit] ignore` in Kargo.toml).
    pub ignore: Vec<String>,
}

/// A single vulnerability finding.
#[derive(Debug, Clone)]
pub struct Finding {
    /// The advisory's id, which is also what `[audit] ignore` matches on.
    pub id: String,
    /// A one-line description of the vulnerability.
    pub summary: String,
    /// How bad the advisory says it is, which `--fail-on` compares against.
    pub severity: String,
    /// Maven group id of the affected package.
    pub group: String,
    /// Maven artifact id of the affected package.
    pub artifact: String,
    /// The version in this project's lockfile.
    pub version: String,
    /// The first version that fixes it, where the advisory names one. Absent
    /// means there is no upgrade to move to yet.
    pub fixed: Option<String>,
    /// Where to read the advisory in full.
    pub url: String,
}

mod osv;

/// One coordinate to ask OSV about.
///
/// Three strings per artifact is all a scan needs, and the two things it can
/// scan -- the lockfile a build would read, and a fresh resolution -- carry
/// different types around them.
pub struct Scanned {
    /// Maven group id.
    pub group: String,
    /// Maven artifact id.
    pub artifact: String,
    /// The version to ask about.
    pub version: String,
}

/// The public OSV batch endpoint `audit` queries.
pub const OSV_BATCH_URL: &str = "https://api.osv.dev/v1/querybatch";
const BATCH_SIZE: usize = 1000;

/// Scan all resolved dependencies for known vulnerabilities.
///
/// # Errors
///
/// `KargoError::Manifest` if the manifest cannot be read, whatever resolution
/// reports, `KargoError::Network` if OSV cannot be reached, and
/// `KargoError::Resolution` when a finding is at or above `--fail-on`.
pub async fn audit(project_root: &Path, opts: &AuditOptions) -> miette::Result<()> {
    audit_against(project_root, opts, OSV_BATCH_URL).await
}

async fn audit_against(project_root: &Path, opts: &AuditOptions, osv_url: &str) -> miette::Result<()> {
    let started = Instant::now();
    let manifest_path = project_root.join("Kargo.toml");
    let manifest = Manifest::from_path(&manifest_path)?;
    let repos = resolver::build_repos(&manifest);
    let cache = LocalCache::shared(project_root);

    let existing_lock = crate::read_lockfile(project_root)?;
    let client = download::build_client()?;
    let scanned = what_the_build_uses(&Project {
        root: project_root,
        manifest: &manifest,
        repos: &repos,
        cache: &cache,
        lockfile: existing_lock.as_ref(),
        client: &client,
    })
    .await?;

    let dep_count = scanned.artifacts.len();
    let sp = ui::spinner(&format!("Scanning {dep_count} dependencies for vulnerabilities..."));

    let all_findings = scan_artifacts(&client, osv_url, &scanned.artifacts, &opts.ignore).await?;

    sp.finish_and_clear();

    let took = ui::elapsed(started.elapsed());

    if all_findings.is_empty() {
        ui::status(
            "Audit",
            &format!(
                "{dep_count} dependencies {} — none vulnerable in {took}",
                scanned.origin
            ),
        );
        return Ok(());
    }

    // The findings go to stdout for a caller to pipe; the closing line is this
    // command's own, on stderr, and carries the duration like every other. The
    // count of findings is in the report, so this line carries the scan's size.
    for line in render_report(&all_findings, dep_count) {
        ui::data(&line);
    }
    // Marked, and shown even when quiet: in a CI log nothing else would say
    // that the command was never asked to judge what it printed.
    let Some(threshold) = opts.fail_on.as_deref() else {
        ui::status_warn(
            "Audit",
            &format!(
                "{dep_count} dependencies {} in {took}; no --fail-on, so the findings above did not fail it",
                scanned.origin
            ),
        );
        return Ok(());
    };

    ui::status(
        "Audit",
        &format!("{dep_count} dependencies {} in {took}", scanned.origin),
    );

    if exceeds_threshold(&all_findings, threshold) {
        return Err(kargo_util::errors::KargoError::Resolution {
            message: format!("audit found vulnerabilities at or above `{threshold}` severity"),
        }
        .into());
    }

    Ok(())
}

/// Where a scan can get its artifacts from, and what it needs to ask.
struct Project<'a> {
    root: &'a Path,
    manifest: &'a Manifest,
    repos: &'a [kargo_maven::repository::Repository],
    cache: &'a LocalCache,
    lockfile: Option<&'a Lockfile>,
    client: &'a reqwest::Client,
}

/// The artifacts to scan, and where they came from.
struct Graph {
    artifacts: Vec<Scanned>,
    /// For the closing line: a scan of a graph nobody will build is still worth
    /// having, but not worth mistaking for one of a graph that ships.
    origin: &'static str,
}

/// The artifacts a build of this project would compile against.
///
/// The lockfile when a build would read it as it stands, and a fresh resolution
/// when it would not -- the same question `kargo build` asks itself, asked here
/// so that a clean scan is evidence about what ships. Resolving regardless is
/// what made it evidence about something else: variant selection prefers live
/// module metadata, a build asks no repository at all, and the two can name
/// different artifacts for one dependency with nothing in the manifest changed.
async fn what_the_build_uses(project: &Project<'_>) -> miette::Result<Graph> {
    if let Some(lockfile) = project.lockfile.filter(|lockfile| current(project, lockfile)) {
        return Ok(Graph {
            artifacts: lockfile.dependencies().map(scanned_from_package).collect(),
            origin: "locked",
        });
    }

    let sp = ui::spinner("Resolving dependencies...");
    let result = resolver::resolve(&resolver::Request {
        manifest: project.manifest,
        repos: project.repos,
        cache: project.cache,
        lockfile: project.lockfile,
        pin_versions: true,
        client: project.client,
    })
    .await?;
    sp.finish_and_clear();

    Ok(Graph {
        artifacts: result.artifacts.iter().map(scanned_from_artifact).collect(),
        origin: "resolved fresh",
    })
}

// A lockfile a build would resolve over is not what a build uses, and the
// reasons it would -- a changed declaration, a target added, a jar missing from
// the cache -- are the setup check's to know rather than this command's.
fn current(project: &Project<'_>, lockfile: &Lockfile) -> bool {
    crate::ops_setup::lockfile_is_current(project.root, project.manifest, lockfile)
}

fn scanned_from_package(pkg: &kargo_core::lockfile::LockedPackage) -> Scanned {
    Scanned {
        group: pkg.group.clone(),
        artifact: pkg.name.clone(),
        version: pkg.version.clone(),
    }
}

fn scanned_from_artifact(artifact: &resolver::ResolvedArtifact) -> Scanned {
    Scanned {
        group: artifact.group.clone(),
        artifact: artifact.artifact.clone(),
        version: artifact.version.clone(),
    }
}

fn render_report(findings: &[Finding], dep_count: usize) -> Vec<String> {
    let mut lines = vec![
        String::new(),
        format!("Found {} vulnerabilities in {dep_count} dependencies:", findings.len()),
        String::new(),
    ];

    for f in findings {
        let sev_display = if f.severity.is_empty() {
            "UNKNOWN".to_string()
        } else {
            f.severity.to_uppercase()
        };
        let fix = f
            .fixed
            .as_deref()
            .map(|v| format!(" (fix: >= {v})"))
            .unwrap_or_default();

        lines.push(format!("  [{sev_display}] {}", f.id));
        lines.push(format!("    {}:{}:{}{fix}", f.group, f.artifact, f.version));
        if !f.summary.is_empty() {
            lines.push(format!("    {}", f.summary));
        }
        if !f.url.is_empty() {
            lines.push(format!("    {}", f.url));
        }
        lines.push(String::new());
    }

    lines
}

// `--fail-on` turns this into a non-zero exit status.
fn exceeds_threshold(findings: &[Finding], threshold: &str) -> bool {
    let threshold_rank = severity_rank(threshold);
    findings.iter().any(|f| severity_rank(&f.severity) >= threshold_rank)
}

/// Query OSV for every resolved artifact, drop the ignored IDs, and order the
/// rest with the most severe first.
///
/// `osv_url` is a parameter rather than the constant so this can be driven
/// against a local server; `audit` passes [`OSV_BATCH_URL`].
///
/// # Errors
///
/// `KargoError::Network` if a batch request fails or its body does not parse.
pub async fn scan_artifacts(
    client: &Client,
    osv_url: &str,
    artifacts: &[Scanned],
    ignore: &[String],
) -> miette::Result<Vec<Finding>> {
    let mut findings: Vec<Finding> = Vec::new();

    for chunk in artifacts.chunks(BATCH_SIZE) {
        findings.extend(osv::query_osv_batch(client, osv_url, chunk).await?);
    }

    findings.retain(|f| !ignore.contains(&f.id));
    findings.sort_by_key(|a| std::cmp::Reverse(severity_rank(&a.severity)));
    Ok(findings)
}

fn severity_rank(severity: &str) -> u8 {
    match severity.to_lowercase().as_str() {
        "critical" => 4,
        "high" => 3,
        "moderate" | "medium" => 2,
        // An unscored advisory is still an advisory, and `--fail-on low` is the
        // gate that means anything at all.
        "low" | "unknown" => 1,
        // Not a severity: every finding is at or above it, so a misspelled
        // threshold fails loudly rather than gating nothing.
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A project with a lockfile whose graph a build would read as it stands.
    fn locked_project(dir: &Path) -> (Manifest, Lockfile) {
        let manifest = Manifest::parse_toml(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n\
             [dependencies]\nlib = \"com.example:lib:1.0.0\"\n",
        )
        .expect("the fixture manifest is valid TOML");
        std::fs::write(
            dir.join("Kargo.toml"),
            "[package]
name = \"demo\"
version = \"0.1.0\"
kotlin = \"2.3.0\"
             [dependencies]
lib = \"com.example:lib:1.0.0\"
",
        )
        .expect("the temp dir is writable");
        let jar = dir
            .join(".kargo")
            .join("dependencies")
            .join("com/example/lib/1.0.0")
            .join("lib-1.0.0.jar");
        std::fs::create_dir_all(jar.parent().expect("a version directory")).expect("the temp dir is writable");
        std::fs::write(&jar, b"jar!").expect("the temp dir is writable");

        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![kargo_core::lockfile::LockedPackage {
                pom_fallback: false,
                name: "lib".into(),
                group: "com.example".into(),
                version: "1.0.0".into(),
                checksum: None,
                source: None,
                scope: kargo_core::lockfile::Scopes::default(),
                targets: vec![],
                packaging: None,
                dependencies: vec![],
                selection: Vec::new(),
            }],
        };
        lockfile
            .write_to(&dir.join("Kargo.lock"))
            .expect("the temp dir is writable");
        (manifest, lockfile)
    }

    #[tokio::test]
    async fn a_current_lockfile_is_what_gets_scanned() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let (manifest, lockfile) = locked_project(tmp.path());
        let client = kargo_maven::download::build_client().expect("the client builder takes no invalid option");

        let scanned = what_the_build_uses(&Project {
            root: tmp.path(),
            manifest: &manifest,
            repos: &[],
            cache: &LocalCache::shared(tmp.path()),
            lockfile: Some(&lockfile),
            client: &client,
        })
        .await
        .expect("a lockfile a build would read needs no repository to scan");

        assert_eq!(scanned.origin, "locked", "and the closing line has to say so");
        assert_eq!(
            scanned
                .artifacts
                .iter()
                .map(|a| format!("{}:{}:{}", a.group, a.artifact, a.version))
                .collect::<Vec<_>>(),
            vec!["com.example:lib:1.0.0".to_string()],
            "a clean scan is evidence about what ships only if it scanned what ships"
        );
    }

    async fn osv_answering(results: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/querybatch"))
            .respond_with(ResponseTemplate::new(200).set_body_string(format!(r#"{{"results":[{results}]}}"#)))
            .mount(&server)
            .await;
        server
    }

    fn batch_url(server: &MockServer) -> String {
        format!("{}/v1/querybatch", server.uri())
    }

    #[tokio::test]
    async fn a_locked_project_osv_knows_nothing_about_passes() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        locked_project(tmp.path());
        let server = osv_answering(r#"{"vulns":[]}"#).await;

        audit_against(tmp.path(), &AuditOptions::default(), &batch_url(&server))
            .await
            .expect("a locked project with a clean answer needs no repository and finds nothing");
    }

    #[tokio::test]
    async fn a_finding_at_the_threshold_fails_the_command() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        locked_project(tmp.path());
        let server = osv_answering(
            r#"{"vulns":[{"id":"GHSA-xxxx","summary":"a problem","severity":[{"type":"CVSS_V3","score":"9.8"}]}]}"#,
        )
        .await;
        let opts = AuditOptions {
            fail_on: Some("high".into()),
            ignore: Vec::new(),
        };

        let err = audit_against(tmp.path(), &opts, &batch_url(&server))
            .await
            .expect_err("a critical finding is what --fail-on high is for");

        assert!(
            err.to_string().contains("at or above `high`"),
            "the failure has to name the threshold that was crossed: {err}"
        );
    }

    #[tokio::test]
    async fn an_ignored_advisory_does_not_fail_the_command() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        locked_project(tmp.path());
        let server = osv_answering(
            r#"{"vulns":[{"id":"GHSA-xxxx","summary":"a problem","severity":[{"type":"CVSS_V3","score":"9.8"}]}]}"#,
        )
        .await;
        let opts = AuditOptions {
            fail_on: Some("high".into()),
            ignore: vec!["GHSA-xxxx".into()],
        };

        audit_against(tmp.path(), &opts, &batch_url(&server))
            .await
            .expect("an advisory the project ignores cannot fail it either");
    }

    #[tokio::test]
    async fn a_finding_with_no_threshold_is_reported_and_passes() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        locked_project(tmp.path());
        let server = osv_answering(
            r#"{"vulns":[{"id":"GHSA-xxxx","summary":"a problem","severity":[{"type":"CVSS_V3","score":"9.8"}]}]}"#,
        )
        .await;

        audit_against(tmp.path(), &AuditOptions::default(), &batch_url(&server))
            .await
            .expect("a scan the command was given no gate for reports and succeeds");
    }

    #[tokio::test]
    async fn an_unscored_finding_fails_the_lowest_gate() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        locked_project(tmp.path());
        let server = osv_answering(r#"{"vulns":[{"id":"GHSA-unscored","summary":"no score"}]}"#).await;
        let opts = AuditOptions {
            fail_on: Some("low".into()),
            ignore: Vec::new(),
        };

        let err = audit_against(tmp.path(), &opts, &batch_url(&server))
            .await
            .expect_err("`--fail-on low` is the gate that means anything at all");

        assert!(
            err.to_string().contains("at or above `low`"),
            "and it has to say which gate was crossed: {err}"
        );
    }

    #[tokio::test]
    async fn a_finding_below_the_threshold_is_reported_and_passes() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        locked_project(tmp.path());
        let server = osv_answering(
            r#"{"vulns":[{"id":"GHSA-yyyy","summary":"a smaller problem","severity":[{"type":"CVSS_V3","score":"4.0"}]}]}"#,
        )
        .await;
        let opts = AuditOptions {
            fail_on: Some("critical".into()),
            ignore: Vec::new(),
        };

        audit_against(tmp.path(), &opts, &batch_url(&server))
            .await
            .expect("a moderate finding under --fail-on critical is reported, not fatal");
    }

    #[tokio::test]
    async fn nothing_locked_means_a_fresh_resolution() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let manifest = Manifest::parse_toml(
            "[package]
name = \"demo\"
version = \"0.1.0\"
kotlin = \"2.3.0\"
",
        )
        .expect("the fixture manifest is valid TOML");
        let client = kargo_maven::download::build_client().expect("the client builder takes no invalid option");

        let scanned = what_the_build_uses(&Project {
            root: tmp.path(),
            manifest: &manifest,
            repos: &[],
            cache: &LocalCache::shared(tmp.path()),
            lockfile: None,
            client: &client,
        })
        .await
        .expect("a project with nothing to resolve resolves to nothing");

        assert_eq!(
            scanned.origin, "resolved fresh",
            "a scan of a graph no build has produced must not be reported as one that ships"
        );
        assert!(scanned.artifacts.is_empty(), "there was nothing declared to resolve");
    }

    #[test]
    fn a_resolved_artifact_is_asked_about_by_coordinate() {
        let artifact = resolver::ResolvedArtifact {
            scope: kargo_core::lockfile::Scopes::default(),
            pom_fallback: false,
            group: "com.example".into(),
            artifact: "lib".into(),
            version: "1.0.0".into(),
            packaging: "jar".into(),
            source: String::new(),
            checksum: None,
            dependencies: Vec::new(),
            targets: Vec::new(),
            selection: Vec::new(),
        };

        let scanned = scanned_from_artifact(&artifact);

        assert_eq!(
            (scanned.group, scanned.artifact, scanned.version),
            ("com.example".to_string(), "lib".to_string(), "1.0.0".to_string()),
            "three strings per artifact is all OSV is asked, and the wrong three ask about              another package"
        );
    }

    fn finding(id: &str, severity: &str) -> Finding {
        Finding {
            id: id.into(),
            summary: "a summary".into(),
            severity: severity.into(),
            group: "com.example".into(),
            artifact: "lib".into(),
            version: "1.0.0".into(),
            fixed: None,
            url: String::new(),
        }
    }

    #[test]
    fn severity_rank_orders_the_levels_and_accepts_both_spellings_of_moderate() {
        assert!(severity_rank("critical") > severity_rank("high"));
        assert!(severity_rank("high") > severity_rank("moderate"));
        assert!(severity_rank("moderate") > severity_rank("low"));
        assert_eq!(
            severity_rank("unknown"),
            severity_rank("low"),
            "an advisory OSV has not scored still has to meet the gate that means anything at all"
        );
        assert!(
            severity_rank("low") > severity_rank("catastrophic"),
            "a word that is not a severity ranks below every finding, so a misspelled threshold              fails rather than gating nothing"
        );
        assert_eq!(
            severity_rank("medium"),
            severity_rank("moderate"),
            "OSV uses both words for the same level"
        );
        assert_eq!(
            severity_rank("CRITICAL"),
            severity_rank("critical"),
            "the comparison is case-insensitive, so `--fail-on HIGH` works"
        );
    }

    #[test]
    fn render_report_includes_the_fix_summary_and_url_when_present() {
        let findings = vec![Finding {
            fixed: Some("2.5.0".into()),
            url: "https://example.test/advisory".into(),
            ..finding("GHSA-full", "critical")
        }];

        let report = render_report(&findings, 12).join("\n");

        assert!(
            report.contains("Found 1 vulnerabilities in 12 dependencies"),
            "the header counts both findings and scanned dependencies: {report}"
        );
        assert!(report.contains("[CRITICAL] GHSA-full"), "got: {report}");
        assert!(
            report.contains("com.example:lib:1.0.0 (fix: >= 2.5.0)"),
            "the row has to name the upgrade target: {report}"
        );
        assert!(report.contains("a summary"), "got: {report}");
        assert!(report.contains("https://example.test/advisory"), "got: {report}");
    }

    #[test]
    fn render_report_labels_an_unscored_finding_as_unknown() {
        let findings = vec![Finding {
            summary: String::new(),
            ..finding("GHSA-unscored", "")
        }];

        let report = render_report(&findings, 1).join("\n");

        assert!(
            report.contains("[UNKNOWN] GHSA-unscored"),
            "an empty severity still has to print a legible bracket: {report}"
        );
        assert!(
            !report.contains("a summary"),
            "an empty summary is omitted rather than printed blank: {report}"
        );
    }

    #[test]
    fn exceeds_threshold_fails_at_or_above_the_requested_level() {
        let findings = vec![finding("GHSA-a", "moderate"), finding("GHSA-b", "high")];

        assert!(
            exceeds_threshold(&findings, "high"),
            "a high finding meets a `high` threshold"
        );
        assert!(
            exceeds_threshold(&findings, "moderate"),
            "a higher finding also clears a lower threshold"
        );
        assert!(
            !exceeds_threshold(&findings, "critical"),
            "nothing here is critical, so `--fail-on critical` passes"
        );
    }

    #[test]
    fn exceeds_threshold_with_an_unrecognised_level_matches_anything() {
        // An unknown word ranks 0, which every finding is at or above. Failing
        // loudly beats silently passing an audit the user asked to gate on.
        assert!(exceeds_threshold(&[finding("GHSA-a", "low")], "catastrophic"));
    }

    #[test]
    fn exceeds_threshold_with_no_findings_never_fails() {
        assert!(!exceeds_threshold(&[], "low"));
    }
}
