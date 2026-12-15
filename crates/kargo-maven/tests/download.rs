//! HTTP behaviour of the download layer, served from a mock on localhost.
//!
//! These are the rules the Maven protocol section of the crate docs calls for:
//! a 404 means "not in this repository" and resolution moves on, a 5xx is
//! retried, any other error status fails, and credentials go out with the
//! request. None of it was reachable without an HTTP server.

use kargo_core::manifest::RepositoryEntry;
use kargo_maven::download::{self, build_client};
use kargo_maven::repository::Repository;
use wiremock::matchers::{basic_auth, bearer_token, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn anonymous(url: &str) -> Repository {
    Repository::from_entry("mock", &RepositoryEntry::Url(url.to_string()))
}

fn with_credentials(url: &str, username: Option<&str>, password: Option<&str>) -> Repository {
    Repository::from_entry(
        "mock",
        &RepositoryEntry::Detailed {
            url: url.to_string(),
            auth: None,
            username: username.map(str::to_string),
            password: password.map(str::to_string),
        },
    )
}

#[test]
fn a_client_is_built_with_the_configured_timeout_and_agent() {
    build_client().expect("the client builder is given no invalid option");
}

#[tokio::test]
async fn a_successful_response_returns_its_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/lib.jar"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"jar bytes".to_vec()))
        .mount(&server)
        .await;

    let url = format!("{}/lib.jar", server.uri());
    let bytes = download::bytes(&build_client().unwrap(), &anonymous(&server.uri()), &url)
        .await
        .expect("a 200 is a successful download");

    assert_eq!(bytes.as_deref(), Some(b"jar bytes".as_slice()));
}

#[tokio::test]
async fn a_404_is_absence_rather_than_failure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let url = format!("{}/missing.jar", server.uri());
    let result = download::bytes(&build_client().unwrap(), &anonymous(&server.uri()), &url).await;

    assert_eq!(
        result.expect("a 404 must not be an error").as_deref(),
        None,
        "resolution tries each repository in turn, so a miss has to be Ok(None)"
    );
}

#[tokio::test]
async fn a_client_error_other_than_404_fails_immediately() {
    let server = MockServer::start().await;
    // Exactly one request: a 403 is a configuration problem, and retrying it
    // only multiplies the wait before the user sees it.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;

    let url = format!("{}/forbidden.jar", server.uri());
    let err = download::bytes(&build_client().unwrap(), &anonymous(&server.uri()), &url)
        .await
        .expect_err("a 403 is a failure");

    let msg = err.to_string();
    assert!(
        msg.contains("403") && msg.contains("forbidden.jar"),
        "the message names the status and the URL: {msg}"
    );
}

#[tokio::test]
async fn a_server_error_is_retried_and_then_reported() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .expect(3)
        .mount(&server)
        .await;

    let url = format!("{}/flaky.jar", server.uri());
    let err = download::bytes(&build_client().unwrap(), &anonymous(&server.uri()), &url)
        .await
        .expect_err("three 503s in a row is a failure");

    let msg = err.to_string();
    assert!(
        msg.contains("retries") && msg.contains("503"),
        "the final error carries the last status seen: {msg}"
    );
    // `expect(3)` above is the real assertion: a transient 5xx is retried
    // rather than surfaced on the first attempt.
}

#[tokio::test]
async fn a_server_error_that_recovers_returns_the_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/recovers.jar"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/recovers.jar"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"eventually".to_vec()))
        .mount(&server)
        .await;

    let url = format!("{}/recovers.jar", server.uri());
    let bytes = download::bytes(&build_client().unwrap(), &anonymous(&server.uri()), &url)
        .await
        .expect("the retry should have succeeded");

    assert_eq!(
        bytes.as_deref(),
        Some(b"eventually".as_slice()),
        "retrying a 5xx is the point of retrying at all"
    );
}

#[tokio::test]
async fn a_username_and_password_are_sent_as_basic_auth() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(basic_auth("ci", "s3cret"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let repo = with_credentials(&server.uri(), Some("ci"), Some("s3cret"));
    let url = format!("{}/private.jar", server.uri());

    download::bytes(&build_client().unwrap(), &repo, &url)
        .await
        .expect("the mock only answers a correctly authenticated request");
}

#[tokio::test]
async fn a_password_on_its_own_is_sent_as_a_bearer_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(bearer_token("tok3n"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let repo = with_credentials(&server.uri(), None, Some("tok3n"));
    let url = format!("{}/private.jar", server.uri());

    download::bytes(&build_client().unwrap(), &repo, &url)
        .await
        .expect("a token-only repository authenticates with Bearer");
}

#[tokio::test]
async fn an_unreachable_host_is_reported_after_the_retries() {
    // Bind an ephemeral port and release it, so the address is well-formed but
    // refuses connections -- the shape of an offline or misconfigured
    // repository. A dropped MockServer is not equivalent: it keeps answering
    // 404 for a moment, which is a different branch entirely.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        listener.local_addr().expect("the bound address").port()
    };
    let uri = format!("http://127.0.0.1:{port}");

    let url = format!("{uri}/gone.jar");
    let err = download::bytes(&build_client().unwrap(), &anonymous(&uri), &url)
        .await
        .expect_err("there is nothing listening");

    let msg = err.to_string();
    assert!(
        msg.contains("gone.jar") && msg.contains("retries"),
        "a connection failure is retried, and the final message names the URL: {msg}"
    );
}

#[tokio::test]
async fn text_is_returned_as_a_string() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<metadata/>"))
        .mount(&server)
        .await;

    let url = format!("{}/maven-metadata.xml", server.uri());
    let text = download::text(&build_client().unwrap(), &anonymous(&server.uri()), &url)
        .await
        .expect("a 200 is a successful fetch");

    assert_eq!(text.as_deref(), Some("<metadata/>"));
}

#[tokio::test]
async fn missing_text_is_absence_rather_than_failure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let url = format!("{}/maven-metadata.xml", server.uri());
    let text = download::text(&build_client().unwrap(), &anonymous(&server.uri()), &url)
        .await
        .expect("a repository without metadata is not an error");

    assert_eq!(text, None, "not every repository carries metadata for every artifact");
}

#[tokio::test]
async fn an_artifact_small_enough_to_need_no_progress_bar_downloads() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![7u8; 1024]))
        .mount(&server)
        .await;

    let url = format!("{}/small.jar", server.uri());
    let bytes = download::artifact(&build_client().unwrap(), &anonymous(&server.uri()), &url, "small.jar")
        .await
        .expect("a 200 is a successful download");

    assert_eq!(bytes.map(|b| b.len()), Some(1024));
}

#[tokio::test]
async fn an_artifact_large_enough_for_a_progress_bar_downloads() {
    let server = MockServer::start().await;
    // Over the 100_000-byte threshold, so the progress-bar branch runs.
    let body = vec![7u8; 150_000];
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(&server)
        .await;

    let url = format!("{}/big.jar", server.uri());
    let bytes = download::artifact(&build_client().unwrap(), &anonymous(&server.uri()), &url, "big.jar")
        .await
        .expect("a 200 is a successful download");

    assert_eq!(bytes.map(|b| b.len()), Some(150_000));
}

#[tokio::test]
async fn a_missing_artifact_is_absence_rather_than_failure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let url = format!("{}/missing.jar", server.uri());
    let bytes = download::artifact(&build_client().unwrap(), &anonymous(&server.uri()), &url, "missing.jar")
        .await
        .expect("a 404 must not be an error");

    assert_eq!(bytes, None);
}

#[tokio::test]
async fn an_artifact_error_status_is_retried_then_fails() {
    let server = MockServer::start().await;
    // This path once had no retry at all, so a 5xx or a rate limit during a
    // cold fetch failed the jar on the first try.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(3)
        .mount(&server)
        .await;

    let url = format!("{}/broken.jar", server.uri());
    let err = download::artifact(&build_client().unwrap(), &anonymous(&server.uri()), &url, "broken.jar")
        .await
        .expect_err("a 500 on an artifact fetch is a failure once the retries are out");

    assert!(
        err.to_string().contains("500"),
        "the status belongs in the message: {err}"
    );
}

/// Central returns 429 to unauthenticated clients over its rate limit and
/// documents backing off as the response, so it has to be retried rather than
/// failed on.
#[tokio::test]
async fn a_rate_limit_is_waited_out_and_the_artifact_still_arrives() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"jar".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let url = format!("{}/throttled.jar", server.uri());
    let got = download::artifact(
        &build_client().unwrap(),
        &anonymous(&server.uri()),
        &url,
        "throttled.jar",
    )
    .await
    .expect("a 429 is temporary")
    .expect("the second attempt was served");

    assert_eq!(got, b"jar", "the retry's body is the one that counts");
}

#[tokio::test]
async fn a_rate_limit_that_never_lifts_is_reported_as_one() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .expect(3)
        .mount(&server)
        .await;

    let url = format!("{}/throttled.jar", server.uri());
    let err = download::bytes(&build_client().unwrap(), &anonymous(&server.uri()), &url)
        .await
        .expect_err("the limit never lifted");

    let rendered = format!("{err:?}");
    assert!(
        rendered.contains("kargo::rate_limited"),
        "a throttled repository is not a broken connection, and the help has to          differ: {rendered}"
    );
    assert!(
        rendered.contains("throttled.jar") && rendered.contains('3'),
        "the message names the URL and how many times it was asked: {rendered}"
    );
}

/// One throttled attempt among others is not a throttled repository. The flag
/// was set per response and never cleared, so a 429 followed by anything else
/// retryable still reported a rate limit -- and sent the reader to wait out a
/// limit that was not what stopped them.
#[tokio::test]
async fn a_rate_limit_that_gives_way_to_another_failure_is_not_reported_as_one() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let url = format!("{}/throttled-then-broken.jar", server.uri());
    let err = download::bytes(&build_client().unwrap(), &anonymous(&server.uri()), &url)
        .await
        .expect_err("nothing was served");

    let rendered = format!("{err:?}");
    assert!(
        !rendered.contains("kargo::rate_limited"),
        "two of the three attempts were a server error, which is the failure to report: {rendered}"
    );
    assert!(
        rendered.contains("503"),
        "and the last thing the repository actually said belongs in the message: {rendered}"
    );
}

#[tokio::test]
async fn a_client_error_that_will_never_work_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;

    let url = format!("{}/private.jar", server.uri());
    let err = download::bytes(&build_client().unwrap(), &anonymous(&server.uri()), &url)
        .await
        .expect_err("403 is an answer, not a hiccup");

    assert!(err.to_string().contains("403"), "got: {err}");
}

#[tokio::test]
async fn an_artifact_download_sends_credentials_too() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(basic_auth("ci", "s3cret"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let repo = with_credentials(&server.uri(), Some("ci"), Some("s3cret"));
    let url = format!("{}/private.jar", server.uri());

    download::artifact(&build_client().unwrap(), &repo, &url, "private.jar")
        .await
        .expect("the mock only answers a correctly authenticated request");
}
