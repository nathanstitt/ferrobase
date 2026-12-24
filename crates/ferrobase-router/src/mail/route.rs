//! The org of a mail connection (ruling 18, checklist 8): only from the TLS server name. It uses the host rule of the
//! web front ([`route`]), the table of the verified custom host names ([`HostTable`]) and the table of the verified mail
//! domains ([`DomainTable`]); it keeps no rule of its own.
use crate::{
    front::{
        HostRoute,
        host::{normal_host, route},
    },
    hostnames::HostTable,
    mail_domains::{DomainTable, MAIL_HOST_LABEL},
    settings::RouterSettings,
};

/// The route of a mail connection. A clone shares the tables.
#[derive(Debug, Clone)]
pub struct Route {
    base: String,
    mx: Option<String>,
    hosts: HostTable,
    domains: DomainTable,
}

impl Route {
    /// The route of `settings` (the base domain and `router.mail.mxHostname`) over the tables `hosts` and `domains`.
    #[must_use]
    pub fn new(settings: &RouterSettings, hosts: HostTable, domains: DomainTable) -> Route {
        Route { base: settings.base_domain.clone(), mx: settings.mail.mx_hostname.clone(), hosts, domains }
    }

    /// The org of the server name `server_name`: `<slug>.<base>` (one label that passes the org name rule and is not
    /// reserved), a verified custom host name, or `mail.<domain>` of a verified mail domain. `None` for no server name,
    /// the apex, `www`, `router.mail.mxHostname`, a reserved name and each other name. The lifecycle then refuses an org
    /// that is not routable (suspended, hidden, archived, purging).
    #[must_use]
    pub fn org_of(&self, server_name: Option<&str>) -> Option<Routed> {
        let name = normal_host(server_name?)?;
        if self.mx.as_deref() == Some(name.as_str()) {
            return None;
        }
        let slug = match route(&name, &self.base) {
            HostRoute::Org(slug) => Some(slug),
            HostRoute::Foreign => {
                self.hosts.slug_of(&name).or_else(|| self.domains.org_of(name.strip_prefix(MAIL_HOST_LABEL)?))
            }
            HostRoute::Apex | HostRoute::Www | HostRoute::Reserved => None,
        }?;
        Some(Routed { slug, server_name: name })
    }
}

/// The org of a mail connection and the server name for its preamble.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routed {
    /// The slug of the org.
    pub slug: String,
    /// The server name in the form that routed: lower case, with no trailing dot. The preamble carries this name, so
    /// the shard reads the name that the router routed on (`ferrobase_shard_protocol::is_dns_name`).
    pub server_name: String,
}
