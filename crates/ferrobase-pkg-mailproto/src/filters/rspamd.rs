//! The rspamd step of the filter chain (spec 14.1 step 3; plan mail-3 ruling 19): `POST <rspamd.url>/checkv2` with the
//! bytes of the message and the headers of the envelope.
//!
//! The client is `reqwest` with the `rustls` configuration of `ferrobase-client-tls` (the `ring` provider), no proxy and
//! no redirect. The time limit `rspamd.timeout` covers the connection, the request and the full answer. The JSON fields
//! `action` and `score` of the answer give [`RspamdAnswer`]; an answer that is not JSON, that has no number `score` or
//! that names another action is a failure, which the chain maps with `rspamd.onError`. The password (the secret
//! `rspamd.password`) goes only into the header `Password`; it is in no log line and no error text.

use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue};

use super::FilterInput;

/// The most bytes of the answer of rspamd that the client reads. An answer with the symbols of a large message is some
/// KiB.
const MAX_ANSWER: usize = 1024 * 1024;

/// The answer of rspamd.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RspamdAnswer {
    /// The action of rspamd.
    pub action: RspamdAction,
    /// The score of rspamd. It replaces the score of the steps before (spec 14.1).
    pub score: f64,
}

/// The actions of rspamd (spec 14.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RspamdAction {
    /// `reject`: the verdict `reject`.
    Reject,
    /// `soft reject`: the verdict `tempfail`.
    SoftReject,
    /// `add header`: the verdict `junk`.
    AddHeader,
    /// `rewrite subject`: the verdict `junk`.
    RewriteSubject,
    /// `greylist`: the verdict `tempfail`.
    Greylist,
    /// `no action`: no change.
    NoAction,
}

impl RspamdAction {
    /// The action of the JSON text `action`; `None` for a text that spec 14.1 does not name.
    #[must_use]
    pub fn parse(text: &str) -> Option<RspamdAction> {
        Some(match text {
            "reject" => RspamdAction::Reject,
            "soft reject" => RspamdAction::SoftReject,
            "add header" => RspamdAction::AddHeader,
            "rewrite subject" => RspamdAction::RewriteSubject,
            "greylist" => RspamdAction::Greylist,
            "no action" => RspamdAction::NoAction,
            _ => return None,
        })
    }

    /// The reason code of the action: `rspamd_` and the action, with `_` for a space (`rspamd_soft_reject`); `None` for
    /// `no action`, which changes nothing.
    #[must_use]
    pub fn reason(self) -> Option<&'static str> {
        match self {
            RspamdAction::Reject => Some("rspamd_reject"),
            RspamdAction::SoftReject => Some("rspamd_soft_reject"),
            RspamdAction::AddHeader => Some("rspamd_add_header"),
            RspamdAction::RewriteSubject => Some("rspamd_rewrite_subject"),
            RspamdAction::Greylist => Some("rspamd_greylist"),
            RspamdAction::NoAction => None,
        }
    }
}

/// The URL of `rspamd.url`: an `http://` or `https://` URL with a host, and with no user info, no query and no
/// fragment. The settings check uses the error text; it does not repeat the value, which can hold a password.
///
/// # Errors
/// The rule that the text breaks.
pub fn parse_url(text: &str) -> Result<reqwest::Url, &'static str> {
    let url = reqwest::Url::parse(text).map_err(|_| "is not an http:// or https:// URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("is not an http:// or https:// URL");
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("has no host");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("has user info (a user name or a password); the password goes in the secret rspamd.password");
    }
    if url.query().is_some() {
        return Err("has a query (?…); the path of checkv2 is joined to the URL");
    }
    if url.fragment().is_some() {
        return Err("has a fragment (#…)");
    }
    Ok(url)
}

/// The client of one rspamd.
#[derive(Clone)]
pub struct Rspamd {
    client: reqwest::Client,
    /// `<rspamd.url>/checkv2`.
    url: reqwest::Url,
    timeout: Duration,
    /// `pkg.mailproto.hostname`: the header `Hostname`.
    hostname: String,
}

impl std::fmt::Debug for Rspamd {
    /// The URL has no user info ([`parse_url`]), and the client holds no password: the password is a header of each
    /// request only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rspamd").field("url", &self.url.as_str()).field("timeout", &self.timeout).finish_non_exhaustive()
    }
}

impl Rspamd {
    /// A client of the rspamd at `url` (`rspamd.url`, see [`parse_url`]) whose check ends after `timeout`. `hostname` is
    /// the name of this server (`pkg.mailproto.hostname`). The path `checkv2` is joined to the path of the URL.
    ///
    /// # Errors
    /// `url` when [`parse_url`] refuses the URL; `client` when the TLS configuration or the client cannot be made.
    pub fn new(url: &str, timeout: Duration, hostname: &str) -> Result<Rspamd, &'static str> {
        let mut url = parse_url(url).map_err(|_| "url")?;
        url.path_segments_mut().map_err(|_| "url")?.pop_if_empty().push("checkv2");
        let builder = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none());
        let builder = ferrobase_client_tls::ring_tls(builder, &ferrobase_client_tls::Roots::System, ferrobase_client_tls::Alpn::Any)
            .map_err(|_| "client")?;
        let client = builder.build().map_err(|_| "client")?;
        Ok(Rspamd { client, url, timeout, hostname: hostname.to_string() })
    }

    /// The check of the message of `input`, with the transaction id `id` (the header `Queue-Id`) and the password
    /// `password` (the header `Password`, only when it is set).
    ///
    /// # Errors
    /// The kind of the failure: `header` (an envelope value that is not a header value), `request` (no connection, or
    /// the request failed), `status` (not a `2xx` answer), `read`, `too_large`, `json` (not JSON, or no number
    /// `score`), `action` (no action, or one that spec 14.1 does not name), or `timeout`.
    pub async fn check(&self, input: &FilterInput<'_>, password: Option<&str>, id: &str) -> Result<RspamdAnswer, &'static str> {
        tokio::time::timeout(self.timeout, self.exchange(input, password, id)).await.unwrap_or(Err("timeout"))
    }

    /// The request and the answer, with no time limit.
    async fn exchange(&self, input: &FilterInput<'_>, password: Option<&str>, id: &str) -> Result<RspamdAnswer, &'static str> {
        let envelope = input.envelope;
        let mut headers = reqwest::header::HeaderMap::new();
        let client = envelope.client.to_string();
        let fields = [("ip", client.as_str()), ("helo", &envelope.helo), ("from", &envelope.mail_from)];
        for (name, value) in fields {
            headers.append(HeaderName::from_static(name), header(value)?);
        }
        for (rcpt, _) in &envelope.rcpts {
            headers.append(HeaderName::from_static("rcpt"), header(rcpt)?);
        }
        headers.append(HeaderName::from_static("hostname"), header(&self.hostname)?);
        headers.append(HeaderName::from_static("queue-id"), header(id)?);
        if let Some(password) = password {
            let mut value = header(password)?;
            value.set_sensitive(true);
            headers.append(HeaderName::from_static("password"), value);
        }
        let request = self.client.post(self.url.clone()).headers(headers).body(input.raw.clone());
        let mut answer = request.send().await.map_err(|_| "request")?;
        if !answer.status().is_success() {
            return Err("status");
        }
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(|_| "read")? {
            if body.len().saturating_add(chunk.len()) > MAX_ANSWER {
                return Err("too_large");
            }
            body.extend_from_slice(&chunk);
        }
        parse_answer(&body)
    }
}

/// The header value of `text`; `header` when it holds a control byte. A UTF-8 address (SMTPUTF8) goes as its bytes.
fn header(text: &str) -> Result<HeaderValue, &'static str> {
    HeaderValue::from_bytes(text.as_bytes()).map_err(|_| "header")
}

/// The answer of the JSON body `body`.
fn parse_answer(body: &[u8]) -> Result<RspamdAnswer, &'static str> {
    let value: serde_json::Value = ferrobase_json::from_slice(body).map_err(|_| "json")?;
    let score = value.get("score").and_then(serde_json::Value::as_f64).filter(|score| score.is_finite()).ok_or("json")?;
    let action = value.get("action").and_then(serde_json::Value::as_str).and_then(RspamdAction::parse).ok_or("action")?;
    Ok(RspamdAnswer { action, score })
}
