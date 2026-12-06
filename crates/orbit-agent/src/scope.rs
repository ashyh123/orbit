//! Guardrails an agent declares for itself when it calls `open`: which hosts
//! its tabs may go to (`allowed_domains`), and whether it may act on pages at
//! all (`read_only`).
//!
//! They are opt-in. Without them nothing is limited, as `docs/agents.md`
//! says. Once declared they hold for the rest of the connection (and for a
//! persistent task it opened): a page that talks the agent into calling
//! `release` and `open` again does not get it out of them.
//!
//! Only the decisions live here, as pure functions. Orbit applies them to
//! each call (`app/src/agent/tools.rs`) and to each top-frame navigation of
//! the agent's tabs (`gpui_cef::Webview::set_navigation_filter`).

use serde_json::Value;

use crate::{
    protocol::{code, Error},
    tools,
};

/// The guardrails of one connection. The default limits nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    /// Hosts its tabs may go to; `None` for any.
    pub allowed_domains: Option<DomainAllowlist>,
    /// Tools that act ([`tools::ToolMeta::acts`]) are refused.
    pub read_only: bool,
}

impl Scope {
    /// Whether it limits nothing.
    pub fn is_unrestricted(&self) -> bool {
        self.allowed_domains.is_none() && !self.read_only
    }

    /// The guardrails `open`'s `args` ask for, or `None` if they ask for none.
    pub fn requested(args: &Value) -> Result<Option<Self>, Error> {
        let read_only = match args.get("read_only") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(bad("`read_only` must be true or false.")),
        };
        let allowed_domains = match args.get("allowed_domains") {
            None | Some(Value::Null) => None,
            Some(Value::Array(entries)) => {
                let entries = entries
                    .iter()
                    .map(|entry| {
                        entry.as_str().ok_or_else(|| {
                            bad("`allowed_domains` entries must be strings such as \"example.com\".")
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Some(DomainAllowlist::parse(&entries).map_err(bad)?)
            }
            Some(_) => {
                return Err(bad(
                    "`allowed_domains` must be an array of hosts such as [\"example.com\"].",
                ))
            }
        };
        let scope = Self {
            allowed_domains,
            read_only,
        };
        Ok((!scope.is_unrestricted()).then_some(scope))
    }

    /// The scope once `open` asked for `requested`. Set once, it stays:
    /// asking for nothing keeps it, asking for the same is fine, and asking
    /// for anything else is refused, looser or not.
    pub fn adopt(&self, requested: Option<Self>) -> Result<Self, Error> {
        match requested {
            None => Ok(self.clone()),
            Some(requested) if self.is_unrestricted() || requested == *self => Ok(requested),
            Some(_) => Err(Error::new(
                code::REFUSED,
                format!(
                    "Your guardrails are already set for this connection ({}) and cannot \
                     change. Call `open` without `allowed_domains` and `read_only` to keep \
                     them, or tell the person the task needs a new session.",
                    self.describe()
                ),
            )),
        }
    }

    /// Refuses a call of `tool` with `args` that acts while read-only.
    pub fn check_call(&self, tool: &str, args: &Value) -> Result<(), Error> {
        let acts = tools::find_meta(tool).is_some_and(|found| found.acts(args));
        if self.read_only && acts {
            return Err(Error::new(
                code::REFUSED,
                format!(
                    "`{tool}` was not done: you opened this workspace with read_only: true, so \
                     tools that act on a page or the browser are refused for the rest of this \
                     connection. You can still read pages and navigate. If the task needs \
                     this, tell the person."
                ),
            ));
        }
        Ok(())
    }

    /// Refuses going to `url` outside `allowed_domains`. `what` is what was
    /// asked, such as "`open`".
    pub fn check_address(&self, url: &str, what: &str) -> Result<(), Error> {
        let Some(allowed) = &self.allowed_domains else {
            return Ok(());
        };
        allowed.check(url).map_err(|outside| {
            Error::new(
                code::REFUSED,
                format!(
                    "{what} was not done: {outside} is outside the allowed_domains you set for \
                     this connection ({}). Stay on those sites, or tell the person you need \
                     another one.",
                    allowed.list()
                ),
            )
        })
    }

    /// Refuses working in a page that is at `url`, outside `allowed_domains`:
    /// it got there some way Orbit could not hold back.
    pub fn check_page(&self, url: &str) -> Result<(), Error> {
        let Some(allowed) = &self.allowed_domains else {
            return Ok(());
        };
        allowed.check(url).map_err(|outside| {
            Error::new(
                code::REFUSED,
                format!(
                    "Nothing was done: this tab is at {outside}, outside the allowed_domains \
                     you set for this connection ({}). Use `navigate` to go back or to an \
                     allowed address, or work in another tab.",
                    allowed.list()
                ),
            )
        })
    }

    /// The guardrails in a few words, for messages.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(allowed) = &self.allowed_domains {
            parts.push(format!("allowed_domains: {}", allowed.list()));
        }
        if self.read_only {
            parts.push("read_only".to_string());
        }
        if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join("; ")
        }
    }
}

fn bad(message: impl Into<String>) -> Error {
    Error::new(code::BAD_REQUEST, message)
}

/// The hosts an agent's tabs may go to: each entry and its subdomains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainAllowlist {
    /// Normalized: lowercase, no scheme, port, path or trailing dot; sorted
    /// and without repeats.
    domains: Vec<String>,
}

/// Where an address leads, as an allowlist sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// A web address at this host (lowercase, no port).
    Host(String),
    /// `about:blank` or `about:srcdoc`: empty, nowhere on the web.
    Blank,
    /// Anything else, by its scheme: a local file, a `data:` or
    /// `javascript:` address, Orbit's or Chromium's own pages, another app.
    Other(String),
}

impl std::fmt::Display for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Host(host) => f.write_str(host),
            Self::Blank => f.write_str("about:blank"),
            Self::Other(scheme) => write!(f, "a {scheme}: address"),
        }
    }
}

impl DomainAllowlist {
    /// The allowlist `entries` give: hosts such as `example.com`, with or
    /// without a scheme, path or port (`https://example.com/x` is
    /// `example.com`), and a leading `*.` allowed but not needed.
    pub fn parse(entries: &[&str]) -> Result<Self, String> {
        if entries.is_empty() {
            return Err(
                "`allowed_domains` is empty. Give at least one host such as \
                        \"example.com\", or leave it out to allow every host."
                    .to_string(),
            );
        }
        let mut domains = entries
            .iter()
            .map(|entry| normalize_entry(entry))
            .collect::<Result<Vec<_>, _>>()?;
        domains.sort();
        domains.dedup();
        Ok(Self { domains })
    }

    pub fn domains(&self) -> &[String] {
        &self.domains
    }

    /// The domains, for messages.
    pub fn list(&self) -> String {
        self.domains.join(", ")
    }

    /// Whether `host` is one of the domains or under one.
    pub fn allows_host(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.domains.iter().any(|domain| {
            host == *domain
                || host
                    .strip_suffix(domain.as_str())
                    .is_some_and(|rest| rest.ends_with('.'))
        })
    }

    /// Whether a tab may go to, or be at, `url`: a web address at an allowed
    /// host, or an empty page. Anything else is where it would have gone.
    pub fn check(&self, url: &str) -> Result<(), Destination> {
        match destination(url) {
            Destination::Blank => Ok(()),
            Destination::Host(host) if self.allows_host(&host) => Ok(()),
            outside => Err(outside),
        }
    }

    /// [`Self::check`], as a yes or no.
    pub fn allows(&self, url: &str) -> bool {
        self.check(url).is_ok()
    }
}

/// An allowlist entry as it is kept, or why it can't be.
fn normalize_entry(entry: &str) -> Result<String, String> {
    let raw = entry.trim();
    let invalid = |why: &str| format!("{raw:?} is not a host for `allowed_domains`: {why}.");
    let without_scheme = raw.split_once("://").map_or(raw, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#', '\\'])
        .next()
        .unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = strip_port(host).to_ascii_lowercase();
    let host = host
        .strip_prefix("*.")
        .or_else(|| host.strip_prefix('.'))
        .unwrap_or(&host)
        .trim_end_matches('.');
    if host.is_empty() {
        return Err(invalid("give a host such as \"example.com\""));
    }
    if host == "*" || host.contains('*') {
        return Err(invalid(
            "leave out wildcards (subdomains are always included), or leave `allowed_domains` \
             out to allow every host",
        ));
    }
    let ipv6 = host.starts_with('[') && host.ends_with(']');
    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if !ipv6 && (!host.chars().all(fits) || host.split('.').any(str::is_empty)) {
        return Err(invalid(
            "use letters, digits, dots and dashes (punycode `xn--` for other scripts)",
        ));
    }
    Ok(host.to_string())
}

/// `host` without a `:port` after it. Brackets keep an IPv6 address whole.
fn strip_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host.find(']').map_or(host, |end| &host[..=end]);
    }
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => host,
    }
}

/// Where `url` leads. Unknown or malformed addresses are [`Destination::Other`],
/// so an allowlist refuses what it can't read.
pub fn destination(url: &str) -> Destination {
    // Chromium drops tabs and newlines anywhere in an address, and spaces
    // and control characters around it.
    let url: String = url
        .trim_matches(|c: char| c.is_ascii_whitespace() || c.is_ascii_control())
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let Some((scheme, rest)) = url.split_once(':') else {
        return Destination::Other("relative".to_string());
    };
    let scheme = scheme.to_ascii_lowercase();
    match scheme.as_str() {
        "about" => {
            let page = rest.split(['?', '#']).next().unwrap_or_default();
            if page.eq_ignore_ascii_case("blank") || page.eq_ignore_ascii_case("srcdoc") {
                Destination::Blank
            } else {
                Destination::Other(scheme)
            }
        }
        // What these show comes from the address inside.
        "blob" | "view-source" | "filesystem" => destination(rest),
        "http" | "https" | "ws" | "wss" | "ftp" => {
            let Some(rest) = rest.strip_prefix("//") else {
                return Destination::Other(scheme);
            };
            let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
            let host = authority.rsplit('@').next().unwrap_or_default();
            let host = strip_port(host).trim_end_matches('.').to_ascii_lowercase();
            if host.is_empty() {
                Destination::Other(scheme)
            } else {
                Destination::Host(host)
            }
        }
        _ => Destination::Other(scheme),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn list(entries: &[&str]) -> DomainAllowlist {
        DomainAllowlist::parse(entries).unwrap()
    }

    #[test]
    fn entries_are_hosts_however_they_are_written() {
        let allowed = list(&[
            "Example.com",
            "https://docs.rs/serde",
            "*.github.com",
            ".gitlab.com.",
            "localhost:8080",
            "user@127.0.0.1",
            "[::1]:3000",
            "example.com",
        ]);
        assert_eq!(
            allowed.domains(),
            [
                "127.0.0.1",
                "[::1]",
                "docs.rs",
                "example.com",
                "github.com",
                "gitlab.com",
                "localhost"
            ]
        );
    }

    #[test]
    fn nonsense_entries_are_refused() {
        assert!(DomainAllowlist::parse(&[]).is_err());
        for entry in [
            "",
            " ",
            "*",
            "a.*.com",
            "https://",
            "exa mple.com",
            "a..b",
            "..",
            "a_b c",
        ] {
            assert!(DomainAllowlist::parse(&[entry]).is_err(), "{entry:?}");
        }
    }

    #[test]
    fn a_domain_allows_itself_and_its_subdomains_only() {
        let allowed = list(&["example.com"]);
        assert!(allowed.allows("https://example.com/"));
        assert!(allowed.allows("http://www.example.com:8080/a?b#c"));
        assert!(allowed.allows("https://a.b.EXAMPLE.com./"));
        assert!(allowed.allows("wss://example.com/socket"));
        assert!(!allowed.allows("https://notexample.com/"));
        assert!(!allowed.allows("https://example.com.evil.net/"));
        assert!(!allowed.allows("https://example.co/"));
        assert!(!allowed.allows("https://com/"));
    }

    #[test]
    fn tricks_that_hide_the_real_host_do_not_pass() {
        let allowed = list(&["example.com"]);
        for url in [
            "https://example.com@evil.net/",
            "https://example.com:443@evil.net/",
            "https://evil.net#@example.com",
            "https://evil.net?@example.com",
            "https://evil.net\\@example.com",
            "https://evil.net\t/.example.com",
            "https:evil.net",
            "https:\\\\example.com",
            "//example.com/",
            "example.com",
        ] {
            assert!(!allowed.allows(url), "{url}");
        }
        // Userinfo before the host is not the host.
        assert!(allowed.allows("https://evil.net@example.com/"));
        assert!(allowed.allows("https://exam\tple.com/"));
    }

    #[test]
    fn empty_pages_pass_and_other_schemes_do_not() {
        let allowed = list(&["example.com"]);
        assert!(allowed.allows("about:blank"));
        assert!(allowed.allows("about:blank#x"));
        assert!(allowed.allows("about:srcdoc"));
        assert!(allowed.allows("blob:https://example.com/0b7c-4f"));
        assert!(allowed.allows("view-source:https://www.example.com/"));
        for url in [
            "about:settings",
            "blob:https://evil.net/0b7c",
            "view-source:https://evil.net/",
            "data:text/html,<p>hi",
            "javascript:alert(1)",
            "file:///etc/hosts",
            "orbit://settings",
            "chrome://settings",
            "chrome-extension://core/orbit/settings.html",
            "devtools://devtools/bundled/inspector.html",
            "mailto:a@example.com",
            "",
        ] {
            assert!(!allowed.allows(url), "{url}");
        }
        assert_eq!(
            allowed.check("file:///etc/hosts"),
            Err(Destination::Other("file".into()))
        );
        assert_eq!(
            allowed.check("https://Evil.net:8443/x"),
            Err(Destination::Host("evil.net".into()))
        );
    }

    #[test]
    fn local_servers_are_allowed_only_by_name() {
        let allowed = list(&["127.0.0.1"]);
        assert!(allowed.allows("http://127.0.0.1:8123/form.html"));
        assert!(!allowed.allows("http://localhost:8123/form.html"));
        assert!(!allowed.allows("http://127.0.0.2/"));
        let allowed = list(&["[::1]"]);
        assert!(allowed.allows("http://[::1]:8080/"));
    }

    #[test]
    fn open_without_guardrails_asks_for_none() {
        assert_eq!(Scope::requested(&json!({ "url": "x" })).unwrap(), None);
        assert_eq!(
            Scope::requested(&json!({ "url": "x", "read_only": false })).unwrap(),
            None
        );
        let scope = Scope::requested(&json!({
            "url": "x",
            "allowed_domains": ["example.com"],
            "read_only": true,
        }))
        .unwrap()
        .unwrap();
        assert!(scope.read_only);
        assert_eq!(scope.allowed_domains.unwrap().domains(), ["example.com"]);
        for bad_args in [
            json!({ "allowed_domains": [] }),
            json!({ "allowed_domains": "example.com" }),
            json!({ "allowed_domains": [1] }),
            json!({ "read_only": "yes" }),
        ] {
            let error = Scope::requested(&bad_args).unwrap_err();
            assert_eq!(error.code, code::BAD_REQUEST, "{bad_args}");
        }
    }

    #[test]
    fn guardrails_once_set_cannot_be_dropped_or_changed() {
        let none = Scope::default();
        let read_only = Scope {
            allowed_domains: None,
            read_only: true,
        };
        let scoped = Scope {
            allowed_domains: Some(list(&["example.com"])),
            read_only: false,
        };
        assert_eq!(none.adopt(None).unwrap(), none);
        assert_eq!(none.adopt(Some(scoped.clone())).unwrap(), scoped);
        assert_eq!(scoped.adopt(None).unwrap(), scoped);
        assert_eq!(scoped.adopt(Some(scoped.clone())).unwrap(), scoped);
        let error = scoped.adopt(Some(read_only.clone())).unwrap_err();
        assert_eq!(error.code, code::REFUSED);
        assert!(error.message.contains("example.com"), "{}", error.message);
        assert!(read_only.adopt(Some(scoped)).is_err());
    }

    #[test]
    fn read_only_refuses_acting_calls_by_name() {
        let read_only = Scope {
            allowed_domains: None,
            read_only: true,
        };
        let error = read_only.check_call("click", &json!({})).unwrap_err();
        assert_eq!(error.code, code::REFUSED);
        assert!(error.message.contains("`click`"));
        assert!(error.message.contains("read_only"));
        assert!(read_only.check_call("snapshot", &json!({})).is_ok());
        assert!(read_only.check_call("navigate", &json!({})).is_ok());
        assert!(read_only
            .check_call("cookies", &json!({ "action": "get" }))
            .is_ok());
        assert!(read_only
            .check_call("cookies", &json!({ "action": "clear" }))
            .is_err());
        // Without the guardrail, everything goes.
        for tool in tools::TOOL_METAS {
            assert!(Scope::default().check_call(tool.name, &json!({})).is_ok());
        }
    }

    #[test]
    fn refusals_name_the_host_and_the_list() {
        let scope = Scope {
            allowed_domains: Some(list(&["example.com", "docs.rs"])),
            read_only: false,
        };
        assert!(scope.check_address("https://docs.rs/x", "`open`").is_ok());
        let error = scope
            .check_address("https://evil.net/x", "`open`")
            .unwrap_err();
        assert_eq!(error.code, code::REFUSED);
        assert!(error.message.contains("evil.net"));
        assert!(error.message.contains("docs.rs, example.com"));
        let error = scope.check_page("data:text/html,hi").unwrap_err();
        assert!(
            error.message.contains("a data: address"),
            "{}",
            error.message
        );
        assert!(Scope::default().check_page("data:text/html,hi").is_ok());
    }
}
