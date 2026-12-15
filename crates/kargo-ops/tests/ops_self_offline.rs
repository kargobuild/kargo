//! `--offline` has to stop the release lookup too.
//!
//! Its own target because the switch is process-wide: turning it on beside the
//! mock-server tests of that lookup would turn it on for them.

use kargo_util::net;

#[tokio::test]
async fn offline_refuses_to_check_for_an_update() {
    net::set_offline(true);

    let err = kargo_ops::ops_self::cmd_update("0.1.0", true, false)
        .await
        .expect_err("a command told to stay offline must not ask GitHub what is published");

    net::set_offline(false);

    let rendered = format!("{err:?}");
    assert!(
        rendered.contains("kargo::offline"),
        "refused rather than attempted, so it is an offline refusal: {rendered}"
    );
}
