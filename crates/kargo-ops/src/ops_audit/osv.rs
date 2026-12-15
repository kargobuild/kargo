//! Talking to OSV: the wire shapes, the batch request, and what an answer
//! means.
//!
//! Split from the command because the two change for different reasons -- a new
//! severity field here, a new `--fail-on` there -- and because the command was
//! at the file-length limit.

use reqwest::Client;
use serde::{Deserialize, Serialize};

use super::{Finding, Scanned};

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

pub(super) async fn query_osv_batch(
    client: &Client,
    osv_url: &str,
    artifacts: &[Scanned],
) -> miette::Result<Vec<Finding>> {
    let batch = OsvBatchQuery {
        queries: artifacts
            .iter()
            .map(|a| OsvQuery {
                package: OsvPackage {
                    name: format!("{}:{}", a.group, a.artifact),
                    ecosystem: "Maven".to_string(),
                },
                version: a.version.clone(),
            })
            .collect(),
    };

    let resp = client
        .post(osv_url)
        .json(&batch)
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
fn findings_from_response(body: &OsvBatchResponse, artifacts: &[Scanned]) -> Vec<Finding> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> OsvBatchResponse {
        serde_json::from_str(json).expect("the fixture is a valid OSV batch response")
    }

    fn artifact(group: &str, name: &str, version: &str) -> Scanned {
        Scanned {
            group: group.to_string(),
            artifact: name.to_string(),
            version: version.to_string(),
        }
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
}
