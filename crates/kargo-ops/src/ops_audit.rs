//! Operation: scan resolved dependencies for known vulnerabilities via OSV.

use std::path::Path;
use std::time::Instant;

use kargo_core::manifest::Manifest;
use kargo_maven::cache::LocalCache;
use kargo_maven::download;
use kargo_resolver::resolver;
use kargo_util::ui;
use reqwest::Client;
use serde::{Deserialize, Serialize};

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

#[derive(Serialize)]
struct OsvBatchQuery {
    queries: Vec<OsvQuery>,
}

#[derive(Serialize)]
struct OsvQuery {
    package: OsvPackage,
    version: String,
}

#[derive(Serialize)]
struct OsvPackage {
    name: String,
    ecosystem: String,
}

#[derive(Deserialize)]
struct OsvBatchResponse {
    results: Vec<OsvQueryResult>,
}

#[derive(Deserialize)]
struct OsvQueryResult {
    #[serde(default)]
    vulns: Vec<OsvVuln>,
}

#[derive(Deserialize)]
struct OsvVuln {
    id: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    severity: Vec<OsvSeverity>,
    #[serde(default)]
    affected: Vec<OsvAffected>,
    #[serde(default)]
    references: Vec<OsvReference>,
}

#[derive(Deserialize)]
struct OsvSeverity {
    #[serde(rename = "type")]
    severity_type: String,
    score: String,
}

#[derive(Deserialize)]
struct OsvAffected {
    #[serde(default)]
    ranges: Vec<OsvRange>,
}

#[derive(Deserialize)]
struct OsvRange {
    #[serde(default)]
    events: Vec<OsvEvent>,
}

#[derive(Deserialize)]
struct OsvEvent {
    #[serde(default)]
    fixed: Option<String>,
}

#[derive(Deserialize)]
struct OsvReference {
    #[serde(rename = "type")]
    ref_type: String,
    url: String,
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
    let started = Instant::now();
    let manifest_path = project_root.join("Kargo.toml");
    let manifest = Manifest::from_path(&manifest_path)?;
    let repos = resolver::build_repos(&manifest);
    let cache = LocalCache::shared(project_root);

    let existing_lock = crate::read_lockfile(project_root)?;

    let sp = ui::spinner("Resolving dependencies...");
    let client = download::build_client()?;
    let result = resolver::resolve(&resolver::Request {
        manifest: &manifest,
        repos: &repos,
        cache: &cache,
        lockfile: existing_lock.as_ref(),
        pin_versions: true,
        client: &client,
    })
    .await?;
    sp.finish_and_clear();

    let dep_count = result.artifacts.len();
    let sp = ui::spinner(&format!("Scanning {dep_count} dependencies for vulnerabilities..."));

    let all_findings = scan_artifacts(&client, OSV_BATCH_URL, &result.artifacts, &opts.ignore).await?;

    sp.finish_and_clear();

    let took = ui::elapsed(started.elapsed());

    if all_findings.is_empty() {
        ui::status(
            "Audit",
            &format!("{dep_count} dependencies resolved fresh — none vulnerable in {took}"),
        );
        return Ok(());
    }

    // The findings go to stdout for a caller to pipe; the closing line is this
    // command's own, on stderr, and carries the duration like every other. The
    // count of findings is in the report, so this line carries the scan's size.
    for line in render_report(&all_findings, dep_count) {
        ui::data(&line);
    }
    ui::status("Audit", &format!("{dep_count} resolved dependencies scanned in {took}"));

    if let Some(ref threshold) = opts.fail_on {
        if exceeds_threshold(&all_findings, threshold) {
            return Err(kargo_util::errors::KargoError::Resolution {
                message: format!("audit found vulnerabilities at or above `{threshold}` severity"),
            }
            .into());
        }
    }

    Ok(())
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
    artifacts: &[resolver::ResolvedArtifact],
    ignore: &[String],
) -> miette::Result<Vec<Finding>> {
    let mut findings: Vec<Finding> = Vec::new();

    for chunk in artifacts.chunks(BATCH_SIZE) {
        let queries: Vec<OsvQuery> = chunk
            .iter()
            .map(|a| OsvQuery {
                package: OsvPackage {
                    name: format!("{}:{}", a.group, a.artifact),
                    ecosystem: "Maven".to_string(),
                },
                version: a.version.clone(),
            })
            .collect();

        let batch = OsvBatchQuery { queries };
        findings.extend(query_osv_batch(client, osv_url, &batch, chunk).await?);
    }

    findings.retain(|f| !ignore.contains(&f.id));
    findings.sort_by_key(|a| std::cmp::Reverse(severity_rank(&a.severity)));
    Ok(findings)
}

async fn query_osv_batch(
    client: &Client,
    osv_url: &str,
    batch: &OsvBatchQuery,
    artifacts: &[resolver::ResolvedArtifact],
) -> miette::Result<Vec<Finding>> {
    let resp = client
        .post(osv_url)
        .json(batch)
        .send()
        .await
        .map_err(|e| kargo_util::errors::KargoError::Network {
            message: format!("OSV API request failed: {e}"),
        })?;

    if !resp.status().is_success() {
        return Err(kargo_util::errors::KargoError::Network {
            message: format!("OSV API returned HTTP {}", resp.status()),
        }
        .into());
    }

    let body: OsvBatchResponse = resp.json().await.map_err(|e| kargo_util::errors::KargoError::Network {
        message: format!("Failed to parse OSV response: {e}"),
    })?;

    Ok(findings_from_response(&body, artifacts))
}

// The API answers positionally, so `results[i]` belongs to `artifacts[i]`; a
// shorter `artifacts` slice than `results` would mean reporting a vulnerability
// against the wrong dependency, so the extra results are dropped instead.
fn findings_from_response(body: &OsvBatchResponse, artifacts: &[resolver::ResolvedArtifact]) -> Vec<Finding> {
    let mut findings = Vec::new();

    for (i, query_result) in body.results.iter().enumerate() {
        let artifact = match artifacts.get(i) {
            Some(a) => a,
            None => continue,
        };

        for vuln in &query_result.vulns {
            let severity = extract_severity(vuln);
            let fixed = extract_fixed_version(vuln);
            let url = vuln
                .references
                .iter()
                .find(|r| r.ref_type == "ADVISORY" || r.ref_type == "WEB")
                .map(|r| r.url.clone())
                .unwrap_or_else(|| format!("https://osv.dev/vulnerability/{}", vuln.id));

            findings.push(Finding {
                id: vuln.id.clone(),
                summary: vuln.summary.clone(),
                severity,
                group: artifact.group.clone(),
                artifact: artifact.artifact.clone(),
                version: artifact.version.clone(),
                fixed,
                url,
            });
        }
    }

    findings
}

fn extract_severity(vuln: &OsvVuln) -> String {
    for sev in &vuln.severity {
        if sev.severity_type == "CVSS_V3" {
            let score: f64 = sev
                .score
                .split('/')
                .next()
                .and_then(|s| {
                    // A `score` that opens with `CVSS:` is the whole vector
                    // rather than a number, so there is nothing to parse.
                    if s.starts_with("CVSS:") {
                        None
                    } else {
                        s.parse().ok()
                    }
                })
                .unwrap_or(0.0);

            if score == 0.0 {
                return cvss_to_severity(&sev.score);
            }

            return match score {
                s if s >= 9.0 => "critical".to_string(),
                s if s >= 7.0 => "high".to_string(),
                s if s >= 4.0 => "moderate".to_string(),
                _ => "low".to_string(),
            };
        }
    }

    "unknown".to_string()
}

fn cvss_to_severity(vector: &str) -> String {
    // OSV often stores the full CVSS vector rather than a score, so the
    // severity is read off the attack vector and complexity instead.
    if vector.contains("/AV:N") && vector.contains("/AC:L") && vector.contains("/PR:N") {
        "high".to_string()
    } else if vector.contains("/AV:N") {
        "moderate".to_string()
    } else {
        "low".to_string()
    }
}

fn extract_fixed_version(vuln: &OsvVuln) -> Option<String> {
    for affected in &vuln.affected {
        for range in &affected.ranges {
            for event in &range.events {
                if let Some(ref fixed) = event.fixed {
                    return Some(fixed.clone());
                }
            }
        }
    }
    None
}

fn severity_rank(severity: &str) -> u8 {
    match severity.to_lowercase().as_str() {
        "critical" => 4,
        "high" => 3,
        "moderate" | "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> OsvBatchResponse {
        serde_json::from_str(json).expect("the fixture is a valid OSV batch response")
    }

    fn artifact(group: &str, name: &str, version: &str) -> resolver::ResolvedArtifact {
        resolver::ResolvedArtifact {
            group: group.into(),
            artifact: name.into(),
            version: version.into(),
            scope: "compile".into(),
            packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
            source: "central".into(),
            checksum: None,
            dependencies: vec![],
            targets: vec![],
            selection: None,
        }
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
        assert!(severity_rank("low") > severity_rank("unknown"));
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
    fn cvss_to_severity_reads_the_vector_when_there_is_no_numeric_score() {
        assert_eq!(
            cvss_to_severity("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"),
            "high",
            "remotely reachable with no privileges is the worst of the three buckets"
        );
        assert_eq!(
            cvss_to_severity("CVSS:3.1/AV:N/AC:H/PR:H/UI:R/S:U/C:L/I:N/A:N"),
            "moderate",
            "network reachable but hard to exploit sits in the middle"
        );
        assert_eq!(
            cvss_to_severity("CVSS:3.1/AV:L/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"),
            "low",
            "local-only access is the least urgent bucket"
        );
    }

    #[test]
    fn extract_severity_buckets_a_numeric_cvss_score() {
        for (score, expected) in [
            ("9.8", "critical"),
            ("7.5", "high"),
            ("5.3", "moderate"),
            ("2.1", "low"),
        ] {
            let body = parse(&format!(
                r#"{{"results":[{{"vulns":[{{"id":"GHSA-x","severity":[
                   {{"type":"CVSS_V3","score":"{score}"}}]}}]}}]}}"#
            ));
            let findings = findings_from_response(&body, &[artifact("g", "a", "1")]);
            assert_eq!(
                findings.first().map(|f| f.severity.as_str()),
                Some(expected),
                "CVSS {score} is `{expected}`"
            );
        }
    }

    #[test]
    fn extract_severity_is_unknown_without_a_cvss_v3_entry() {
        let body = parse(
            r#"{"results":[{"vulns":[{"id":"GHSA-x","severity":[
               {"type":"CVSS_V2","score":"7.5"}]}]}]}"#,
        );

        let findings = findings_from_response(&body, &[artifact("g", "a", "1")]);

        assert_eq!(
            findings.first().map(|f| f.severity.as_str()),
            Some("unknown"),
            "only CVSS v3 is scored, and guessing from v2 would misreport it"
        );
    }

    #[test]
    fn extract_severity_falls_back_to_the_vector_when_the_score_is_a_vector() {
        let body = parse(
            r#"{"results":[{"vulns":[{"id":"GHSA-x","severity":[{"type":"CVSS_V3",
               "score":"CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"}]}]}]}"#,
        );

        let findings = findings_from_response(&body, &[artifact("g", "a", "1")]);

        assert_eq!(
            findings.first().map(|f| f.severity.as_str()),
            Some("high"),
            "OSV often puts the whole vector in `score`, which is not a number"
        );
    }

    #[test]
    fn findings_from_response_carries_the_artifact_the_query_was_for() {
        let body = parse(
            r#"{"results":[
                 {"vulns":[]},
                 {"vulns":[{"id":"GHSA-two","summary":"second dep is affected",
                            "severity":[{"type":"CVSS_V3","score":"8.1"}],
                            "affected":[{"ranges":[{"events":[{"introduced":"0"},
                                                              {"fixed":"2.5.0"}]}]}],
                            "references":[{"type":"ADVISORY",
                                           "url":"https://example.test/advisory"}]}]}
               ]}"#,
        );
        let artifacts = [
            artifact("com.example", "clean", "1.0.0"),
            artifact("com.example", "affected", "2.0.0"),
        ];

        let findings = findings_from_response(&body, &artifacts);

        assert_eq!(findings.len(), 1, "only the second query had a vulnerability");
        let f = &findings[0];
        assert_eq!(f.id, "GHSA-two");
        assert_eq!(
            (f.artifact.as_str(), f.version.as_str()),
            ("affected", "2.0.0"),
            "the results are positional, so result 1 belongs to artifact 1"
        );
        assert_eq!(f.severity, "high");
        assert_eq!(
            f.fixed.as_deref(),
            Some("2.5.0"),
            "the first `fixed` event names the version to upgrade to"
        );
        assert_eq!(f.url, "https://example.test/advisory");
    }

    #[test]
    fn findings_from_response_synthesises_an_osv_url_without_a_reference() {
        let body = parse(r#"{"results":[{"vulns":[{"id":"GHSA-bare"}]}]}"#);

        let findings = findings_from_response(&body, &[artifact("g", "a", "1")]);

        assert_eq!(
            findings.first().map(|f| f.url.as_str()),
            Some("https://osv.dev/vulnerability/GHSA-bare"),
            "a finding always has somewhere to read more, even with no references"
        );
    }

    #[test]
    fn findings_from_response_ignores_a_reference_type_it_cannot_use() {
        let body = parse(
            r#"{"results":[{"vulns":[{"id":"GHSA-pkg","references":[
               {"type":"PACKAGE","url":"https://example.test/package"},
               {"type":"WEB","url":"https://example.test/write-up"}]}]}]}"#,
        );

        let findings = findings_from_response(&body, &[artifact("g", "a", "1")]);

        assert_eq!(
            findings.first().map(|f| f.url.as_str()),
            Some("https://example.test/write-up"),
            "a PACKAGE link is the registry page, not a description of the issue"
        );
    }

    #[test]
    fn findings_from_response_drops_results_with_no_matching_artifact() {
        let body = parse(r#"{"results":[{"vulns":[{"id":"GHSA-x"}]},{"vulns":[{"id":"GHSA-y"}]}]}"#);

        let findings = findings_from_response(&body, &[artifact("g", "a", "1")]);

        assert_eq!(
            findings.len(),
            1,
            "a result with no artifact to attach to must not be reported against another"
        );
    }

    #[test]
    fn findings_from_response_handles_a_response_with_no_results() {
        let body = parse(r#"{"results":[]}"#);

        assert!(
            findings_from_response(&body, &[artifact("g", "a", "1")]).is_empty(),
            "a clean scan produces no findings"
        );
    }

    #[test]
    fn extract_fixed_version_is_none_when_no_event_names_a_fix() {
        let body = parse(
            r#"{"results":[{"vulns":[{"id":"GHSA-unfixed","affected":[
               {"ranges":[{"events":[{"introduced":"0"}]}]}]}]}]}"#,
        );

        let findings = findings_from_response(&body, &[artifact("g", "a", "1")]);

        assert_eq!(
            findings.first().and_then(|f| f.fixed.as_deref()),
            None,
            "an advisory with no fixed version must not suggest an upgrade"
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
