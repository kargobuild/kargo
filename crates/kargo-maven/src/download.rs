//! Artifact downloading from Maven repositories.

use std::time::Duration;

use indicatif::ProgressBar;
use kargo_util::ui;
use reqwest::Client;

use crate::auth;
use crate::repository::Repository;

const MAX_RETRIES: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

// The longest `Retry-After` Kargo will sit out before giving up on a repository
// and trying the next one: a mirror two lines down is better than a wait nobody
// asked for.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

// 425 Too Early, which `reqwest` has no constant for.
const TOO_EARLY: u16 = 425;

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    // Take the body.
    Take,
    // Not in this repository; the caller tries the next one.
    Missing,
    /// Temporary. Wait and ask again.
    Again,
    // Asking again will not help.
    Hopeless,
}

// Read the way the Maven protocol and Central's own guidance read it. 429 is
// the one that matters: Central returns it to unauthenticated clients over its
// rate limit and documents backing off as the response, so treating it as
// terminal turned a transient condition into a hard failure on every command
// that touched the network. 408 and 425 are temporary for the same reason.
// Every other 4xx says the request itself is wrong.
fn verdict(status: reqwest::StatusCode) -> Verdict {
    if status.is_success() {
        Verdict::Take
    } else if status == reqwest::StatusCode::NOT_FOUND {
        Verdict::Missing
    } else if status.is_server_error()
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status.as_u16() == TOO_EARLY
    {
        Verdict::Again
    } else {
        Verdict::Hopeless
    }
}

// Only the delay-seconds form: the HTTP-date form is rare in practice, and
// guessing wrong about a clock skew is worse than falling back to the backoff.
// A wait longer than `MAX_RETRY_AFTER` is declined.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let seconds: u64 = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let asked = Duration::from_secs(seconds);
    (asked <= MAX_RETRY_AFTER).then_some(asked)
}

/// Build a shared reqwest client for Maven downloads.
///
/// # Errors
///
/// `KargoError::Network` if the TLS backend or the client itself cannot be
/// built, which is a broken installation rather than a bad call.
pub fn build_client() -> miette::Result<Client> {
    Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent("kargo/0.1")
        .build()
        .map_err(|e| {
            kargo_util::errors::KargoError::Network {
                message: format!("Failed to create HTTP client: {e}"),
            }
            .into()
        })
}

// `Ok(None)` is a 404: not in this repository, so the caller moves on to the
// next. An exhausted rate limit is reported as such rather than as a connection
// problem, because nothing is wrong with the connection.
async fn send(client: &Client, repo: &Repository, url: &str) -> miette::Result<Option<reqwest::Response>> {
    // Every Maven request Kargo makes -- metadata, POMs, checksums, artifacts
    // -- comes through here, so this is the one place `--offline` has to hold
    // for none of them to leave the process. Collapsing the two download
    // paths into this one function is what makes that true of the jar fetch
    // as well, which had its own loop before.
    if kargo_util::net::offline() {
        return Err(kargo_util::net::refuse(url, "the local artifact cache").into());
    }

    let mut last_err = String::new();
    let mut throttled = 0;

    for attempt in 0..MAX_RETRIES {
        let mut req = client.get(url);
        req = auth::apply(req, repo);

        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                match verdict(status) {
                    Verdict::Take => return Ok(Some(resp)),
                    Verdict::Missing => return Ok(None),
                    Verdict::Again => {
                        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                            throttled += 1;
                        }
                        last_err = format!("HTTP {status} from {url}");
                        let asked = retry_after(resp.headers());
                        wait_before_retry(attempt, asked).await;
                    }
                    Verdict::Hopeless => {
                        return Err(kargo_util::errors::KargoError::Network {
                            message: format!("HTTP {status} fetching {url}"),
                        }
                        .into())
                    }
                }
            }
            Err(e) if e.is_timeout() || e.is_connect() => {
                last_err = format!("{e}");
                wait_before_retry(attempt, None).await;
            }
            Err(e) => {
                return Err(kargo_util::errors::KargoError::Network {
                    message: format!("Request to {url} failed: {e}"),
                }
                .into())
            }
        }
    }

    // Every attempt, not merely the last one to come back 429: a single
    // throttled attempt followed by two timeouts is a connection to diagnose,
    // and reporting it as throttling sends the reader to wait out a limit that
    // is not what stopped them.
    if throttled == MAX_RETRIES {
        return Err(kargo_util::errors::KargoError::RateLimited {
            url: url.to_string(),
            attempts: MAX_RETRIES,
        }
        .into());
    }

    Err(kargo_util::errors::KargoError::Network {
        message: format!("Failed after {MAX_RETRIES} retries for {url}: {last_err}"),
    }
    .into())
}

/// What to report when every repository that answered refused to serve
/// `wanted`, which each of `refused` names itself and says why.
///
/// All of them throttling is reported as that throttling, rather than as a
/// sweep: it is the only cause here whose next step is not a connection to
/// diagnose -- wait, authenticate, configure a mirror, or work from the cache
/// -- and the answer is the same for each, so the first stands for them.
/// Anything else names every cause rather than choosing between them.
///
/// A caller that formats its failures into a message before deciding cannot ask
/// afterwards what any of them was, which is how a throttled fetch came to
/// advise checking the proxy.
pub fn nothing_served(wanted: &str, mut refused: Vec<(String, miette::Report)>) -> miette::Report {
    if !refused.is_empty() && refused.iter().all(|(_, why)| throttled(why)) {
        return refused.swap_remove(0).1;
    }

    let causes: Vec<String> = refused.iter().map(|(repo, why)| format!("{repo}: {why}")).collect();
    kargo_util::errors::KargoError::Network {
        message: format!("no repository served {wanted} ({})", causes.join("; ")),
    }
    .into()
}

fn throttled(why: &miette::Report) -> bool {
    why.downcast_ref::<kargo_util::errors::KargoError>()
        .is_some_and(|err| matches!(err, kargo_util::errors::KargoError::RateLimited { .. }))
}

// As long as the repository asked, else a growing back-off. Skipped after the
// last attempt, which nothing follows.
async fn wait_before_retry(attempt: u32, asked: Option<Duration>) {
    if attempt + 1 >= MAX_RETRIES {
        return;
    }
    tokio::time::sleep(asked.unwrap_or(RETRY_DELAY * (attempt + 1))).await;
}

/// Download raw bytes from a URL, with authentication and retries.
///
/// Returns `Ok(None)` for 404 (artifact not found in this repo).
///
/// # Errors
///
/// `KargoError::RateLimited` if the repository was throttling for every
/// attempt, `KargoError::Network` if the request cannot be completed after its
/// retries for any other reason, if `--offline` is set, or if the body cannot
/// be read.
pub async fn bytes(client: &Client, repo: &Repository, url: &str) -> miette::Result<Option<Vec<u8>>> {
    let Some(resp) = send(client, repo, url).await? else {
        return Ok(None);
    };

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| kargo_util::errors::KargoError::Network {
            message: format!("Failed to read response from {url}: {e}"),
        })?;
    Ok(Some(bytes.to_vec()))
}

/// Download an artifact (JAR, POM, etc.) with a progress bar.
///
/// Retried on the same terms as everything else: this path once had no retry
/// at all, so a rate limit during a cold fetch failed the jar outright.
///
/// # Errors
///
/// As [`bytes`].
pub async fn artifact(client: &Client, repo: &Repository, url: &str, label: &str) -> miette::Result<Option<Vec<u8>>> {
    let Some(resp) = send(client, repo, url).await? else {
        return Ok(None);
    };

    let total = resp.content_length().unwrap_or(0);
    let pb = if total > 100_000 {
        let pb = ProgressBar::new(total);
        pb.set_style(ui::progress_style("  {msg} {bar:30.cyan/dim} {bytes}/{total_bytes}").progress_chars("##-"));
        pb.set_message(label.to_string());
        Some(pb)
    } else {
        None
    };

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| kargo_util::errors::KargoError::Network {
            message: format!("Failed to read {url}: {e}"),
        })?;

    if let Some(pb) = pb {
        pb.set_position(bytes.len() as u64);
        pb.finish_and_clear();
    }

    Ok(Some(bytes.to_vec()))
}

/// Download a text file (POM, metadata, checksum sidecar).
///
/// # Errors
///
/// As [`bytes`]. Invalid UTF-8 is replaced rather than rejected.
pub async fn text(client: &Client, repo: &Repository, url: &str) -> miette::Result<Option<String>> {
    match bytes(client, repo, url).await? {
        Some(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).to_string())),
        None => Ok(None),
    }
}

// `verdict` and `retry_after` decide what Kargo does about a response, and
// neither is reachable from outside the crate.
#[cfg(test)]
mod tests {
    use super::*;

    use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
    use reqwest::StatusCode;

    fn status(code: u16) -> StatusCode {
        StatusCode::from_u16(code).expect("a real status code")
    }

    fn asked_for(value: &str) -> Option<Duration> {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_str(value).expect("a header value"));
        retry_after(&headers)
    }

    #[test]
    fn a_rate_limit_is_temporary() {
        assert_eq!(
            verdict(status(429)),
            Verdict::Again,
            "Central documents backing off for 429; failing on it turned a \
             transient condition into a hard one"
        );
    }

    #[test]
    fn the_other_temporary_statuses_are_retried_too() {
        for code in [408, 425, 500, 502, 503, 504] {
            assert_eq!(
                verdict(status(code)),
                Verdict::Again,
                "HTTP {code} is worth another ask"
            );
        }
    }

    #[test]
    fn a_missing_artifact_sends_the_caller_to_the_next_repository() {
        assert_eq!(verdict(status(404)), Verdict::Missing);
    }

    #[test]
    fn a_request_that_is_simply_wrong_is_not_retried() {
        for code in [400, 401, 403, 405, 410] {
            assert_eq!(
                verdict(status(code)),
                Verdict::Hopeless,
                "HTTP {code} will say the same thing next time"
            );
        }
    }

    #[test]
    fn success_is_taken() {
        assert_eq!(verdict(status(200)), Verdict::Take);
    }

    #[test]
    fn a_retry_after_in_seconds_is_honoured() {
        assert_eq!(asked_for("5"), Some(Duration::from_secs(5)));
        assert_eq!(asked_for(" 7 "), Some(Duration::from_secs(7)));
    }

    #[test]
    fn a_wait_longer_than_the_cap_is_declined() {
        assert!(
            asked_for("3600").is_none(),
            "an hour is not a wait to sit out; a mirror two lines down is better"
        );
    }

    #[test]
    fn an_http_date_retry_after_falls_back_to_the_backoff() {
        assert!(
            asked_for("Wed, 21 Oct 2026 07:28:00 GMT").is_none(),
            "guessing wrong about clock skew is worse than the backoff"
        );
    }

    #[test]
    fn no_retry_after_header_means_no_asked_delay() {
        assert!(retry_after(&HeaderMap::new()).is_none());
    }
}
