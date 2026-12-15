//! What a fetch reports when no repository would serve a coordinate.
//!
//! The causes used to be formatted into one message before anything asked what
//! they were, so a throttled fetch arrived as a connection problem and advised
//! checking the proxy.

use kargo_maven::download::nothing_served;
use kargo_util::errors::KargoError;

fn throttled(url: &str) -> miette::Report {
    KargoError::RateLimited {
        url: url.to_string(),
        attempts: 3,
    }
    .into()
}

fn unreachable(what: &str) -> miette::Report {
    KargoError::Network {
        message: what.to_string(),
    }
    .into()
}

fn code_of(report: &miette::Report) -> String {
    report
        .code()
        .map(|code| code.to_string())
        .unwrap_or_else(|| "no code".to_string())
}

#[test]
fn every_repository_throttling_is_reported_as_throttling() {
    let report = nothing_served(
        "com.example:lib:1.0.0",
        vec![
            ("maven-central".to_string(), throttled("https://central/lib.jar")),
            ("mirror".to_string(), throttled("https://mirror/lib.jar")),
        ],
    );

    assert_eq!(
        code_of(&report),
        "kargo::rate_limited",
        "the one cause here with a next step of its own has to survive the sweep"
    );
    assert!(
        report.to_string().contains("Rate limited"),
        "and say what it was: {report}"
    );
}

#[test]
fn one_repository_throttling_is_reported_as_throttling() {
    let report = nothing_served(
        "com.example:lib:1.0.0",
        vec![("maven-central".to_string(), throttled("https://central/lib.jar"))],
    );

    assert_eq!(
        code_of(&report),
        "kargo::rate_limited",
        "a single repository is the common case, and wrapping its answer is what lost it"
    );
}

#[test]
fn a_cause_that_is_not_throttling_makes_it_a_sweep() {
    let report = nothing_served(
        "com.example:lib:1.0.0",
        vec![
            ("maven-central".to_string(), throttled("https://central/lib.jar")),
            (
                "mirror".to_string(),
                unreachable("HTTP 500 fetching https://mirror/lib.jar"),
            ),
        ],
    );

    assert_eq!(
        code_of(&report),
        "kargo::network",
        "a throttled mirror and a broken one are not one situation to advise on"
    );

    let message = report.to_string();
    assert!(
        message.contains("maven-central") && message.contains("mirror"),
        "so the message names each cause rather than choosing between them: {message}"
    );
    assert!(
        message.contains("com.example:lib:1.0.0"),
        "and the coordinate nothing would serve: {message}"
    );
}
