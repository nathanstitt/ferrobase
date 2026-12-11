//! The socket of the dev mode, for the tests that connect to the real binary. `Client::connect` of the sync crate
//! sends a token of its test authenticator, which the real server does not have. 1c Task 19 removes the dev mode and
//! this module.
use ferrobase_sync::{protocol::PROTOCOL_VERSION, test_support::Client};
use serde_json::{Value, json};

/// Opens a socket to a server of `serve --insecure-dev-auth`, sends `hello` with the trusted `userId` of the dev mode
/// (plan decision P8) and with `resume` (the `session` of an earlier `ready`, or none), waits for `ready`, and returns
/// the client and its `ready`.
pub async fn dev_connect(port: u16, user: &str, resume: Option<&str>) -> (Client, Value) {
    let mut client = Client::connect_raw(port).await;
    let mut hello = json!({"t": "hello", "protocol": PROTOCOL_VERSION, "userId": user});
    if let Some(resume) = resume {
        hello["resume"] = json!(resume);
    }
    client.send(hello).await;
    let ready = client.next().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    (client, ready)
}
