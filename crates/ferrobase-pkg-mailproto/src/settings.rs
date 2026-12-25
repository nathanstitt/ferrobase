//! The settings of the package (spec 27, plan ruling 3): each key is `pkg.mailproto.<key>`. The defaults are in the
//! declaration ([`crate::DECL`]) only: a key with no value gets the default of its `KeyDecl`, so the two cannot drift.
//!
//! The core types are `String`, `Int`, `Bool` and `Duration`. A list, a number and an enum of spec 27 are `String` keys,
//! which this module parses: a list is comma-separated and each item is trimmed (an empty text is an empty list, an empty
//! item is refused); a number is a decimal text that is finite; an enum is one of the values of the spec. A refusal names
//! the key and the rule, never the value.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use ferrobase_mail::smtp::{host_fault, is_loopback_host};
use ferrobase_packages::rust::duration_ms;
use ferrobase_packages::rust_package::{PackageContext, PackageError};
use serde_json::Value;

/// The code of a bad value (spec 25).
pub const SETTING_INVALID: &str = "mail_setting_invalid";

/// How the mail of the deployment leaves it (spec 16.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outbound {
    /// Direct to the MX hosts of each domain.
    Direct,
    /// Through the smarthost relay (`relay.*`).
    Relay,
    /// Through the Postmark API.
    Postmark,
}

/// How mail comes in (spec 13.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inbound {
    /// The SMTP listener of port 25.
    Smtp,
    /// The webhook of the provider.
    Webhook,
}

/// What a listed client address of a DNSBL zone gets (spec 12.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsblAction {
    /// The session is refused.
    Reject,
    /// The message gets `dnsbl.score`.
    Score,
}

/// What a DMARC `fail` with `p=reject` gets (spec 12.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmarcAction {
    /// `550 5.7.1`.
    Reject,
    /// The verdict `junk`.
    Junk,
}

/// What a failed filter or scanner gives (spec 14.1, 23.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureAction {
    /// The message goes on.
    Accept,
    /// The message gets a temporary error.
    Tempfail,
}

/// The TLS of the connection to the relay (as `mail.smtp.security` of the core).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelaySecurity {
    /// STARTTLS after the greeting.
    StartTls,
    /// TLS from the first byte.
    Tls,
    /// No TLS: only for a loopback host (the relay transport checks it).
    None,
}

/// The MTA-STS mode that the package publishes (spec 20.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MtaStsMode {
    /// No policy.
    None,
    /// Senders report and deliver.
    Testing,
    /// Senders refuse a delivery with no valid TLS.
    Enforce,
}

/// A bad value of a setting. The text names the key and the rule, never the value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("mail_setting_invalid: {key}: {why}")]
pub struct SettingError {
    /// The short key (`dnsbl.action`).
    pub key: String,
    /// The rule that the value breaks.
    pub why: String,
}

impl From<SettingError> for PackageError {
    /// The error of a start: the message holds the full key (`pkg.mailproto.dnsbl.action`) and the rule.
    fn from(error: SettingError) -> PackageError {
        PackageError { code: SETTING_INVALID, message: format!("pkg.mailproto.{}: {}", error.key, error.why) }
    }
}

/// The settings of the package, one field for each key of the declaration (spec 27).
#[derive(Debug, Clone, PartialEq)]
pub struct MailSettings {
    /// `hostname`: the DNS name of the mail server, in lower case.
    pub hostname: String,
    /// `outbound`.
    pub outbound: Outbound,
    /// `inbound`.
    pub inbound: Inbound,
    /// `maxMessageBytes`.
    pub max_message_bytes: u64,
    /// `spoolBudget`: the most bytes of all the spool files of the SMTP sessions at one time. It is at least
    /// `maxMessageBytes`.
    pub spool_budget: u64,
    /// `spoolFreeMargin`: the free bytes of the disk of the files root below which a new `DATA` or `BDAT` is refused.
    pub spool_free_margin: u64,
    /// `maxRecipients`.
    pub max_recipients: u64,
    /// `maxReceivedHeaders`.
    pub max_received_headers: u64,
    /// `maxIndexedParts`.
    pub max_indexed_parts: u64,
    /// `maxIndexedTextBytes`.
    pub max_indexed_text_bytes: u64,
    /// `extractInlineBytes`.
    pub extract_inline_bytes: u64,
    /// `defaultQuotaMb` (0: no quota).
    pub default_quota_mb: u64,
    /// `plusSeparator` (empty: off).
    pub plus_separator: String,
    /// `threadSubjectDays`.
    pub thread_subject_days: u64,
    /// `smtpIdle`.
    pub smtp_idle: Duration,
    /// `imapIdle`.
    pub imap_idle: Duration,
    /// `imapSessionsPerUser`.
    pub imap_sessions_per_user: u64,
    /// `imapFetchBatch`.
    pub imap_fetch_batch: u64,
    /// `qresyncRetention`.
    pub qresync_retention: Duration,
    /// `listen.maxConnections`.
    pub listen_max_connections: u64,
    /// `listen.maxPerAddress`.
    pub listen_max_per_address: u64,
    /// `dns.servers`: `None` is the resolvers of the system. Each item is an IP address, with or without a port.
    pub dns_servers: Option<Vec<String>>,
    /// `dnsbl.zones`.
    pub dnsbl_zones: Vec<String>,
    /// `dnsbl.action`.
    pub dnsbl_action: DnsblAction,
    /// `dnsbl.score`.
    pub dnsbl_score: f64,
    /// `dmarcReject`.
    pub dmarc_reject: DmarcAction,
    /// `arcTrustedSealers`.
    pub arc_trusted_sealers: Vec<String>,
    /// `junkScore`.
    pub junk_score: f64,
    /// `rejectScore`.
    pub reject_score: f64,
    /// `filterFailure`.
    pub filter_failure: FailureAction,
    /// `clamav.address`: `tcp://host:port` or `unix:/path`; `None` turns ClamAV off.
    pub clamav_address: Option<String>,
    /// `clamav.timeout`.
    pub clamav_timeout: Duration,
    /// `clamav.onError`.
    pub clamav_on_error: FailureAction,
    /// `rspamd.url`: an `http` or `https` URL with no user info, query or fragment; `None` turns rspamd off.
    pub rspamd_url: Option<String>,
    /// `rspamd.timeout`.
    pub rspamd_timeout: Duration,
    /// `rspamd.onError`.
    pub rspamd_on_error: FailureAction,
    /// `queue.concurrency`.
    pub queue_concurrency: u64,
    /// `queue.perDomain`.
    pub queue_per_domain: u64,
    /// `queue.warnAfter`.
    pub queue_warn_after: Duration,
    /// `queue.lifetime`.
    pub queue_lifetime: Duration,
    /// `outboundBind4`.
    pub outbound_bind4: Option<Ipv4Addr>,
    /// `outboundBind6`.
    pub outbound_bind6: Option<Ipv6Addr>,
    /// `outboundIps`: `None` is the A and AAAA records of `hostname`. Each item is an IP address.
    pub outbound_ips: Option<Vec<String>>,
    /// `outboundDane`.
    pub outbound_dane: bool,
    /// `relay.host`: required when `outbound` is `relay`.
    pub relay_host: Option<String>,
    /// `relay.port`: 465 for `tls` and 587 for the others when it has no value.
    pub relay_port: u16,
    /// `relay.security`.
    pub relay_security: RelaySecurity,
    /// `relay.username`.
    pub relay_username: Option<String>,
    /// `relay.pool`.
    pub relay_pool: u64,
    /// `relay.timeoutSeconds`.
    pub relay_timeout_seconds: u64,
    /// `relay.spfInclude`.
    pub relay_spf_include: Option<String>,
    /// `postmark.messageStream`.
    pub postmark_message_stream: String,
    /// `postmark.webhookSources`.
    pub postmark_webhook_sources: Vec<String>,
    /// `sendLimit.recipients`.
    pub send_limit_recipients: u64,
    /// `sendLimit.userHour`.
    pub send_limit_user_hour: u64,
    /// `sendLimit.userDay`.
    pub send_limit_user_day: u64,
    /// `sendLimit.deploymentDay` (0: no limit).
    pub send_limit_deployment_day: u64,
    /// `containment.enabled`.
    pub containment_enabled: bool,
    /// `containment.window`.
    pub containment_window: Duration,
    /// `containment.minFailures`.
    pub containment_min_failures: u64,
    /// `containment.share`: 0 to 1.
    pub containment_share: f64,
    /// `dkim.rotateDays` (0: no rotation).
    pub dkim_rotate_days: u64,
    /// `mtaSts.mode`.
    pub mta_sts_mode: MtaStsMode,
    /// `notifyBatch`.
    pub notify_batch: Duration,
    /// `extract.timeout`.
    pub extract_timeout: Duration,
    /// `extract.maxInputBytes`.
    pub extract_max_input_bytes: u64,
}

/// The most bytes of a relay user name (as `mail.smtp.username`).
const MAX_USERNAME_BYTES: usize = 255;
/// The most relay connections (as `mail.smtp.pool`).
const MAX_RELAY_POOL: u64 = 64;
/// The longest relay time-out (as `mail.smtp.timeoutSeconds`).
const MAX_RELAY_TIMEOUT_SECONDS: u64 = 300;
/// The most zones of `dnsbl.zones`, after the removal of repeated zones. Each session looks up each zone at once (ruling
/// 11), so this limits the DNS queries and the tasks of one connection.
pub const MAX_DNSBL_ZONES: usize = 16;

/// The zones of `dnsbl.zones` with each repeated zone removed (ASCII case does not count; the first form stays), at most
/// [`MAX_DNSBL_ZONES`]. A zone with a trailing dot does not get here: `dns_name` refuses it.
fn dnsbl_zones(zones: Vec<String>) -> Result<Vec<String>, SettingError> {
    let mut seen = std::collections::BTreeSet::new();
    let unique: Vec<String> = zones.into_iter().filter(|zone| seen.insert(zone.to_ascii_lowercase())).collect();
    if unique.len() > MAX_DNSBL_ZONES {
        return Err(SettingError { key: "dnsbl.zones".to_string(), why: format!("has more than {MAX_DNSBL_ZONES} zones") });
    }
    Ok(unique)
}

impl MailSettings {
    /// The settings of `cx`.
    ///
    /// # Errors
    /// The first bad value: [`SettingError`] with the key.
    pub fn from_context(cx: &PackageContext) -> Result<MailSettings, SettingError> {
        let map = crate::DECL.config.iter().map(|key| (key.key.to_string(), cx.setting(key.key).cloned())).collect();
        MailSettings::from_map(&map)
    }

    /// The same parse from a map (tests, the seed). A key that is not in the map, or that has no value, gets the default
    /// of the declaration. A duration is a number of milliseconds (the form of a context) or a duration text (`5m`).
    ///
    /// # Errors
    /// The first bad value: [`SettingError`] with the key.
    pub fn from_map(settings: &BTreeMap<String, Option<Value>>) -> Result<MailSettings, SettingError> {
        let r = Reader { settings };
        let relay_security = r.choice(
            "relay.security",
            &[("starttls", RelaySecurity::StartTls), ("tls", RelaySecurity::Tls), ("none", RelaySecurity::None)],
        )?;
        let outbound =
            r.choice("outbound", &[("direct", Outbound::Direct), ("relay", Outbound::Relay), ("postmark", Outbound::Postmark)])?;
        let relay_host = r.optional_text("relay.host", relay_host)?;
        if outbound == Outbound::Relay && relay_host.is_none() {
            return Err(bad("relay.host", "is required when outbound is relay"));
        }
        // As `mail.smtp.security` of the core: no TLS only to a relay on this machine.
        if relay_security == RelaySecurity::None && relay_host.as_deref().is_some_and(|host| !is_loopback_host(host)) {
            return Err(bad("relay.security", "none is only for a loopback relay host (localhost, 127.0.0.0/8 or ::1)"));
        }
        let relay_port = match r.optional_int("relay.port", 1)? {
            Some(port) => u16::try_from(port).map_err(|_| bad("relay.port", "is not a port from 1 to 65535"))?,
            None if relay_security == RelaySecurity::Tls => 465,
            None => 587,
        };
        let failure = [("accept", FailureAction::Accept), ("tempfail", FailureAction::Tempfail)];
        let max_message_bytes = r.int("maxMessageBytes", 1)?;
        let spool_budget = r.int("spoolBudget", 1)?;
        // A budget below the message limit refuses each message of the limit with `452` for ever.
        if spool_budget < max_message_bytes {
            return Err(bad("spoolBudget", "is less than maxMessageBytes"));
        }
        Ok(MailSettings {
            hostname: r.text("hostname", dns_name)?.to_ascii_lowercase(),
            outbound,
            inbound: r.choice("inbound", &[("smtp", Inbound::Smtp), ("webhook", Inbound::Webhook)])?,
            max_message_bytes,
            spool_budget,
            spool_free_margin: r.int("spoolFreeMargin", 0)?,
            max_recipients: r.int("maxRecipients", 1)?,
            max_received_headers: r.int("maxReceivedHeaders", 1)?,
            max_indexed_parts: r.int("maxIndexedParts", 1)?,
            max_indexed_text_bytes: r.int("maxIndexedTextBytes", 1)?,
            extract_inline_bytes: r.int("extractInlineBytes", 0)?,
            default_quota_mb: r.int("defaultQuotaMb", 0)?,
            plus_separator: r.text("plusSeparator", plus_separator)?,
            thread_subject_days: r.int("threadSubjectDays", 0)?,
            smtp_idle: r.duration("smtpIdle")?,
            imap_idle: r.duration("imapIdle")?,
            imap_sessions_per_user: r.int("imapSessionsPerUser", 1)?,
            imap_fetch_batch: r.int("imapFetchBatch", 1)?,
            qresync_retention: r.duration("qresyncRetention")?,
            listen_max_connections: r.int("listen.maxConnections", 1)?,
            listen_max_per_address: r.int("listen.maxPerAddress", 1)?,
            dns_servers: r.optional_list("dns.servers", server_address)?,
            dnsbl_zones: dnsbl_zones(r.list("dnsbl.zones", dns_name)?)?,
            dnsbl_action: r.choice("dnsbl.action", &[("reject", DnsblAction::Reject), ("score", DnsblAction::Score)])?,
            dnsbl_score: r.number("dnsbl.score")?,
            dmarc_reject: r.choice("dmarcReject", &[("reject", DmarcAction::Reject), ("junk", DmarcAction::Junk)])?,
            arc_trusted_sealers: r.list("arcTrustedSealers", record_name)?,
            junk_score: r.number("junkScore")?,
            reject_score: r.number("rejectScore")?,
            filter_failure: r.choice("filterFailure", &failure)?,
            clamav_address: r.optional_text("clamav.address", clamav_address)?,
            clamav_timeout: r.duration("clamav.timeout")?,
            clamav_on_error: r.choice("clamav.onError", &failure)?,
            rspamd_url: r.optional_text("rspamd.url", http_url)?,
            rspamd_timeout: r.duration("rspamd.timeout")?,
            rspamd_on_error: r.choice("rspamd.onError", &failure)?,
            queue_concurrency: r.int("queue.concurrency", 1)?,
            queue_per_domain: r.int("queue.perDomain", 1)?,
            queue_warn_after: r.duration("queue.warnAfter")?,
            queue_lifetime: r.duration("queue.lifetime")?,
            outbound_bind4: r.optional_text("outboundBind4", ipv4)?.and_then(|text| text.parse().ok()),
            outbound_bind6: r.optional_text("outboundBind6", ipv6)?.and_then(|text| text.parse().ok()),
            outbound_ips: r.optional_list("outboundIps", ip_address)?,
            outbound_dane: r.flag("outboundDane")?,
            relay_host,
            relay_port,
            relay_security,
            relay_username: r.optional_text("relay.username", user_name)?,
            relay_pool: r.int_in("relay.pool", 1, MAX_RELAY_POOL)?,
            relay_timeout_seconds: r.int_in("relay.timeoutSeconds", 1, MAX_RELAY_TIMEOUT_SECONDS)?,
            relay_spf_include: r.optional_text("relay.spfInclude", record_name)?,
            postmark_message_stream: r.text("postmark.messageStream", plain_text)?,
            postmark_webhook_sources: r.list("postmark.webhookSources", plain_text)?,
            send_limit_recipients: r.int("sendLimit.recipients", 1)?,
            send_limit_user_hour: r.int("sendLimit.userHour", 1)?,
            send_limit_user_day: r.int("sendLimit.userDay", 1)?,
            send_limit_deployment_day: r.int("sendLimit.deploymentDay", 0)?,
            containment_enabled: r.flag("containment.enabled")?,
            containment_window: r.duration("containment.window")?,
            containment_min_failures: r.int("containment.minFailures", 1)?,
            containment_share: share(r.number("containment.share")?)?,
            dkim_rotate_days: r.int("dkim.rotateDays", 0)?,
            mta_sts_mode: r
                .choice("mtaSts.mode", &[("none", MtaStsMode::None), ("testing", MtaStsMode::Testing), ("enforce", MtaStsMode::Enforce)])?,
            notify_batch: r.duration("notifyBatch")?,
            extract_timeout: r.duration("extract.timeout")?,
            extract_max_input_bytes: r.int("extract.maxInputBytes", 1)?,
        })
    }
}

fn bad(key: &str, why: &str) -> SettingError {
    SettingError { key: key.to_string(), why: why.to_string() }
}

/// The rule of a text: `Err(why)` when the text breaks it.
type TextRule = fn(&str) -> Result<(), &'static str>;

/// The values of a map, with the defaults of the declaration.
struct Reader<'a> {
    settings: &'a BTreeMap<String, Option<Value>>,
}

impl Reader<'_> {
    /// The value of `key`: the value of the map, else the default of the declaration (a duration default is its text),
    /// else `None`.
    fn value(&self, key: &str) -> Option<Value> {
        if let Some(Some(value)) = self.settings.get(key) {
            return Some(value.clone());
        }
        let declared = crate::DECL.config.iter().find(|declared| declared.key == key)?;
        declared.default.and_then(|text| ferrobase_json::from_str(text).ok())
    }

    fn optional_text(&self, key: &str, rule: TextRule) -> Result<Option<String>, SettingError> {
        match self.value(key) {
            None => Ok(None),
            Some(Value::String(text)) => rule(&text).map(|()| Some(text)).map_err(|why| bad(key, why)),
            Some(_) => Err(bad(key, "is not a text")),
        }
    }

    fn text(&self, key: &str, rule: TextRule) -> Result<String, SettingError> {
        self.optional_text(key, rule)?.ok_or_else(|| bad(key, "has no value"))
    }

    fn choice<T: Copy>(&self, key: &str, values: &[(&str, T)]) -> Result<T, SettingError> {
        let text = self.text(key, |_| Ok(()))?;
        values.iter().find(|(name, _)| *name == text).map(|(_, value)| *value).ok_or_else(|| {
            let names: Vec<&str> = values.iter().map(|(name, _)| *name).collect();
            SettingError { key: key.to_string(), why: format!("is not one of {}", names.join(", ")) }
        })
    }

    fn optional_int(&self, key: &str, min: u64) -> Result<Option<u64>, SettingError> {
        match self.value(key) {
            None => Ok(None),
            Some(value) => match value.as_u64() {
                Some(number) if number >= min => Ok(Some(number)),
                _ if min == 0 => Err(bad(key, "is not a whole number of 0 or more")),
                _ => Err(bad(key, "is not a whole number of 1 or more")),
            },
        }
    }

    fn int(&self, key: &str, min: u64) -> Result<u64, SettingError> {
        self.optional_int(key, min)?.ok_or_else(|| bad(key, "has no value"))
    }

    fn int_in(&self, key: &str, min: u64, max: u64) -> Result<u64, SettingError> {
        let number = self.int(key, min)?;
        if number > max {
            return Err(SettingError { key: key.to_string(), why: format!("is more than {max}") });
        }
        Ok(number)
    }

    fn flag(&self, key: &str) -> Result<bool, SettingError> {
        match self.value(key) {
            Some(Value::Bool(flag)) => Ok(flag),
            Some(_) => Err(bad(key, "is not true or false")),
            None => Err(bad(key, "has no value")),
        }
    }

    /// A duration: milliseconds (the form of a context) or a duration text (the form of a default).
    fn duration(&self, key: &str) -> Result<Duration, SettingError> {
        let millis = match self.value(key) {
            Some(Value::Number(number)) => number.as_u64(),
            Some(Value::String(text)) => duration_ms(&text).and_then(|ms| u64::try_from(ms).ok()),
            Some(_) => None,
            None => return Err(bad(key, "has no value")),
        };
        millis.map(Duration::from_millis).ok_or_else(|| bad(key, "is not a duration (a number and a unit: 250ms, 30s, 5m, 2h, 7d)"))
    }

    /// A decimal text (`6`, `-1.5`) that is finite.
    fn number(&self, key: &str) -> Result<f64, SettingError> {
        let text = self.text(key, decimal)?;
        text.parse::<f64>().ok().filter(|number| number.is_finite()).ok_or_else(|| bad(key, "is not a finite decimal number"))
    }

    fn optional_list(&self, key: &str, rule: TextRule) -> Result<Option<Vec<String>>, SettingError> {
        let Some(text) = self.optional_text(key, |_| Ok(()))? else { return Ok(None) };
        // An empty text is no value: the default of the key (the system resolvers, the addresses of `hostname`).
        if text.trim().is_empty() {
            return Ok(None);
        }
        let mut items = Vec::new();
        for item in text.split(',').map(str::trim) {
            if item.is_empty() {
                return Err(bad(key, "has an empty item: give the items with one comma between"));
            }
            rule(item).map_err(|why| SettingError { key: key.to_string(), why: format!("has an item that {why}") })?;
            items.push(item.to_string());
        }
        Ok(Some(items))
    }

    fn list(&self, key: &str, rule: TextRule) -> Result<Vec<String>, SettingError> {
        Ok(self.optional_list(key, rule)?.unwrap_or_default())
    }
}

/// A text of 1 or more characters with no space and no control character.
fn plain_text(text: &str) -> Result<(), &'static str> {
    if text.is_empty() || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("is not 1 or more characters with no space and no control character");
    }
    Ok(())
}

/// A host name: 1 to 253 bytes, labels of 1 to 63 bytes of `[A-Za-z0-9-]` that do not start or end with `-`. The host
/// name of the package and the DNSBL zones use it.
///
/// # Errors
/// The rule, with no value.
pub(crate) fn dns_name(text: &str) -> Result<(), &'static str> {
    if name_ok(text, false) { Ok(()) } else { Err("is not a DNS name (labels of a-z, 0-9 and -, with a dot between)") }
}

/// The name of a DNS record that is not a host: as [`dns_name`], and a label can also hold `_` (`_spf.example.test`).
fn record_name(text: &str) -> Result<(), &'static str> {
    if name_ok(text, true) { Ok(()) } else { Err("is not a DNS name (labels of a-z, 0-9, - and _, with a dot between)") }
}

fn name_ok(text: &str, underscore: bool) -> bool {
    let label_ok = |label: &str| {
        (1..=63).contains(&label.len())
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || (underscore && b == b'_'))
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    (1..=253).contains(&text.len()) && text.split('.').all(label_ok)
}

/// The relay host, with the rule of `mail.smtp.host` of the core.
fn relay_host(text: &str) -> Result<(), &'static str> {
    match host_fault(text) {
        Some(rule) => Err(rule),
        None => Ok(()),
    }
}

/// Empty (off), or one ASCII character that is not a letter, a digit, `@` or a space.
fn plus_separator(text: &str) -> Result<(), &'static str> {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (None, _) => Ok(()),
        (Some(c), None) if c.is_ascii_punctuation() && c != '@' => Ok(()),
        _ => Err("is not empty or one ASCII sign that is not @"),
    }
}

/// A decimal text: an optional `-`, digits, and an optional `.` with digits.
fn decimal(text: &str) -> Result<(), &'static str> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let ok = match unsigned.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(unsigned),
    };
    if ok { Ok(()) } else { Err("is not a decimal number (6, 0.8, -1.5)") }
}

fn share(number: f64) -> Result<f64, SettingError> {
    if (0.0..=1.0).contains(&number) { Ok(number) } else { Err(bad("containment.share", "is not from 0 to 1")) }
}

fn ip_address(text: &str) -> Result<(), &'static str> {
    text.parse::<IpAddr>().map(drop).map_err(|_| "is not an IP address")
}

fn ipv4(text: &str) -> Result<(), &'static str> {
    text.parse::<Ipv4Addr>().map(drop).map_err(|_| "is not an IPv4 address")
}

fn ipv6(text: &str) -> Result<(), &'static str> {
    text.parse::<Ipv6Addr>().map(drop).map_err(|_| "is not an IPv6 address")
}

/// An IP address, with or without a port (`192.0.2.1`, `192.0.2.1:53`, `[2001:db8::1]:53`).
fn server_address(text: &str) -> Result<(), &'static str> {
    if text.parse::<IpAddr>().is_ok() || text.parse::<SocketAddr>().is_ok() {
        return Ok(());
    }
    Err("is not an IP address, with or without a port")
}

/// `tcp://host:port` or `unix:/path`.
fn clamav_address(text: &str) -> Result<(), &'static str> {
    plain_text(text)?;
    let ok = text
        .strip_prefix("tcp://")
        .is_some_and(|rest| rest.rsplit_once(':').is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok()))
        || text.strip_prefix("unix:/").is_some_and(|path| !path.is_empty());
    if ok { Ok(()) } else { Err("is not tcp://host:port or unix:/path") }
}

/// The URL of rspamd: an `http://` or `https://` URL with a host, and with no user info, no query and no fragment
/// ([`crate::filters::rspamd::parse_url`]).
fn http_url(text: &str) -> Result<(), &'static str> {
    plain_text(text)?;
    crate::filters::rspamd::parse_url(text).map(|_| ())
}

/// 1 to 255 bytes with no control character (as `mail.smtp.username`).
fn user_name(text: &str) -> Result<(), &'static str> {
    if text.is_empty() || text.len() > MAX_USERNAME_BYTES || text.chars().any(char::is_control) {
        return Err("is not 1 to 255 bytes with no control character");
    }
    Ok(())
}
