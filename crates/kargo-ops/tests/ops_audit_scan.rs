//! `kargo audit`'s OSV scan, served from a mock of the batch API.
//!
//! OSV answers a batch query *positionally*, so the mapping from result index
//! back to artifact is the part that must not drift: getting it wrong reports
//! a real vulnerability against the wrong dependency.

use kargo_maven::download::build_client;
use kargo_ops::ops_audit::scan_artifacts;
use kargo_resolver::resolver::ResolvedArtifact;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn artifact(group: &str, name: &str, version: &str) -> ResolvedArtifact {
    ResolvedArtifact {
        group: group.into(),
        artifact: name.into(),
        version: version.into(),
        scope: "compile".into(),
        packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
        source: "central".into(),
        checksum: None,
        dependencies: vec![],
        targets: vec![],
        variants: Default::default(),
    }
}

/// One `results` entry carrying a single vulnerability.
fn vuln(id: &str, summary: &str, cvss: Option<&str>, fixed: Option<&str>) -> String {
    let severity = cvss
        .map(|v| format!(r#""severity":[{{"type":"CVSS_V3","score":"{v}"}}],"#))
        .unwrap_or_default();
    let affected = fixed
        .map(|f| format!(r#""affected":[{{"ranges":[{{"events":[{{"fixed":"{f}"}}]}}]}}],"#))
        .unwrap_or_default();
    format!(
        r#"{{"vulns":[{{"id":"{id}","summary":"{summary}",{severity}{affected}"references":[{{"type":"ADVISORY","url":"https://osv.dev/{id}"}}]}}]}}"#
    )
}

const NO_VULNS: &str = r#"{"vulns":[]}"#;

async fn serve_results(server: &MockServer, results: &[&str]) {
    let body = format!(r#"{{"results":[{}]}}"#, results.join(","));
    Mock::given(method("POST"))
        .and(path("/v1/querybatch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

fn osv_url(server: &MockServer) -> String {
    format!("{}/v1/querybatch", server.uri())
}

#[tokio::test]
async fn a_clean_scan_finds_nothing() {
    let server = MockServer::start().await;
    serve_results(&server, &[NO_VULNS]).await;

    let findings = scan_artifacts(
        &build_client().unwrap(),
        &osv_url(&server),
        &[artifact("com.example", "lib", "1.0.0")],
        &[],
    )
    .await
    .expect("a 200 with no vulns is a clean scan");

    assert!(findings.is_empty());
}

#[tokio::test]
async fn a_finding_carries_the_artifact_it_was_queried_for() {
    let server = MockServer::start().await;
    serve_results(&server, &[&vuln("GHSA-xxxx", "a problem", Some("9.8"), Some("1.1.0"))]).await;

    let findings = scan_artifacts(
        &build_client().unwrap(),
        &osv_url(&server),
        &[artifact("com.example", "lib", "1.0.0")],
        &[],
    )
    .await
    .expect("a 200 is a successful scan");

    assert_eq!(findings.len(), 1);
    let f = &findings[0];
    assert_eq!(f.id, "GHSA-xxxx");
    assert_eq!(f.summary, "a problem");
    assert_eq!(
        (f.group.as_str(), f.artifact.as_str(), f.version.as_str()),
        ("com.example", "lib", "1.0.0"),
        "the coordinate comes from the artifact at the same index, not the response"
    );
    assert_eq!(f.fixed.as_deref(), Some("1.1.0"));
    assert_eq!(f.url, "https://osv.dev/GHSA-xxxx");
    assert_eq!(
        f.severity, "critical",
        "a numeric CVSS score of 9.8 buckets as critical"
    );
}

#[tokio::test]
async fn results_are_paired_with_artifacts_by_position() {
    let server = MockServer::start().await;
    // The middle artifact is the vulnerable one.
    serve_results(&server, &[NO_VULNS, &vuln("GHSA-middle", "", None, None), NO_VULNS]).await;

    let findings = scan_artifacts(
        &build_client().unwrap(),
        &osv_url(&server),
        &[
            artifact("com.example", "first", "1.0.0"),
            artifact("com.example", "second", "2.0.0"),
            artifact("com.example", "third", "3.0.0"),
        ],
        &[],
    )
    .await
    .expect("a 200 is a successful scan");

    assert_eq!(findings.len(), 1);
    assert_eq!(
        findings[0].artifact, "second",
        "pairing the wrong way round blames an innocent dependency"
    );
    assert_eq!(findings[0].version, "2.0.0");
}

#[tokio::test]
async fn more_results_than_artifacts_are_dropped() {
    let server = MockServer::start().await;
    serve_results(
        &server,
        &[&vuln("GHSA-real", "", None, None), &vuln("GHSA-extra", "", None, None)],
    )
    .await;

    let findings = scan_artifacts(
        &build_client().unwrap(),
        &osv_url(&server),
        &[artifact("com.example", "only", "1.0.0")],
        &[],
    )
    .await
    .expect("a 200 is a successful scan");

    assert_eq!(
        findings.len(),
        1,
        "a result with no artifact to pair with has nothing truthful to say"
    );
    assert_eq!(findings[0].id, "GHSA-real");
}

#[tokio::test]
async fn findings_are_ordered_most_severe_first() {
    let server = MockServer::start().await;
    serve_results(
        &server,
        &[
            &vuln(
                "GHSA-low",
                "",
                Some("CVSS:3.1/AV:N/AC:H/PR:H/UI:R/S:U/C:L/I:N/A:N"),
                None,
            ),
            &vuln(
                "GHSA-critical",
                "",
                Some("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"),
                None,
            ),
        ],
    )
    .await;

    let findings = scan_artifacts(
        &build_client().unwrap(),
        &osv_url(&server),
        &[
            artifact("com.example", "a", "1.0.0"),
            artifact("com.example", "b", "1.0.0"),
        ],
        &[],
    )
    .await
    .expect("a 200 is a successful scan");

    assert_eq!(
        findings.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
        ["GHSA-critical", "GHSA-low"],
        "the report is read top-down, so the worst has to be first"
    );
}

#[tokio::test]
async fn an_ignored_advisory_is_dropped() {
    let server = MockServer::start().await;
    serve_results(
        &server,
        &[
            &vuln("GHSA-ignored", "", None, None),
            &vuln("GHSA-kept", "", None, None),
        ],
    )
    .await;

    let findings = scan_artifacts(
        &build_client().unwrap(),
        &osv_url(&server),
        &[
            artifact("com.example", "a", "1.0.0"),
            artifact("com.example", "b", "1.0.0"),
        ],
        &["GHSA-ignored".to_string()],
    )
    .await
    .expect("a 200 is a successful scan");

    assert_eq!(
        findings.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
        ["GHSA-kept"],
        "this is what `[audit] ignore` exists to do"
    );
}

#[tokio::test]
async fn a_vulnerability_with_no_severity_still_reports() {
    let server = MockServer::start().await;
    serve_results(&server, &[&vuln("GHSA-unscored", "no score", None, None)]).await;

    let findings = scan_artifacts(
        &build_client().unwrap(),
        &osv_url(&server),
        &[artifact("com.example", "lib", "1.0.0")],
        &[],
    )
    .await
    .expect("a 200 is a successful scan");

    assert_eq!(findings.len(), 1, "an unscored advisory is still an advisory");
    assert_eq!(findings[0].fixed, None);
}

#[tokio::test]
async fn no_artifacts_means_no_request_at_all() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;

    let findings = scan_artifacts(&build_client().unwrap(), &osv_url(&server), &[], &[])
        .await
        .expect("an empty project needs no scan");

    assert!(findings.is_empty());
    // `expect(0)` is the assertion: chunks() of an empty slice yields nothing.
}

#[tokio::test]
async fn an_error_status_from_osv_fails_the_scan() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let err = scan_artifacts(
        &build_client().unwrap(),
        &osv_url(&server),
        &[artifact("com.example", "lib", "1.0.0")],
        &[],
    )
    .await
    .expect_err("a 503 from the advisory API is a failure");

    assert!(
        err.to_string().contains("503"),
        "the status belongs in the message: {err}"
    );
}

#[tokio::test]
async fn an_unparseable_response_fails_the_scan() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;

    let err = scan_artifacts(
        &build_client().unwrap(),
        &osv_url(&server),
        &[artifact("com.example", "lib", "1.0.0")],
        &[],
    )
    .await
    .expect_err("a 200 carrying nonsense cannot be trusted as 'no vulnerabilities'");

    assert!(
        err.to_string().contains("parse"),
        "the message should say the response could not be read: {err}"
    );
}

#[tokio::test]
async fn an_unreachable_osv_fails_the_scan() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        listener.local_addr().expect("the bound address").port()
    };

    let err = scan_artifacts(
        &build_client().unwrap(),
        &format!("http://127.0.0.1:{port}/v1/querybatch"),
        &[artifact("com.example", "lib", "1.0.0")],
        &[],
    )
    .await
    .expect_err("there is nothing listening");

    assert!(
        err.to_string().contains("OSV API request failed"),
        "an unreachable advisory API is reported as such: {err}"
    );
}
