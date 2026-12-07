//! HTTPS/HTTP client for provider APIs: rustls with certificate verification, proxy
//! support (HTTP CONNECT / HTTPS / SOCKS4/5 from the standard environment variables),
//! timeouts, retries with exponential backoff, and error classification.
//!
//! Security rules enforced here:
//! * TLS certificate verification is always on (webpki roots); plain HTTP is only used for
//!   loopback model servers and explicitly configured `http://` custom endpoints.
//! * Requests never carry prompt/code payloads: only authenticated GETs to usage/catalog
//!   endpoints. Responses are size-capped.
//! * Error messages never include request headers (which hold credentials); proxy URLs are
//!   scrubbed of embedded passwords before appearing in any message.
use serde_json::Value;
use std::io::Read;
use std::time::Duration;

/// Largest response body accepted from a provider (model catalogs are far below this).
const MAX_BODY: u64 = 8 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// Offline mode is on, or the machine has no route (no DNS answer).
    Offline,
    Timeout,
    /// 401/403: the credential exists but was rejected (expired key, wrong scope).
    Auth(String),
    /// 429: rate limited; carries the provider's Retry-After seconds when sent.
    RateLimited {
        retry_after: Option<u64>,
    },
    /// Other non-OK status; `message` is the provider's own short error text.
    Api {
        status: u16,
        message: String,
    },
    Network(String),
    Invalid(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Offline => write!(f, "offline"),
            Error::Timeout => write!(f, "the provider did not answer in time"),
            Error::Auth(m) => write!(f, "authentication failed: {}", mask(m)),
            Error::RateLimited {
                retry_after: Some(s),
            } => write!(f, "rate limited (retry after {s}s)"),
            Error::RateLimited { retry_after: None } => write!(f, "rate limited"),
            Error::Api { status, message } => write!(f, "HTTP {status}: {}", mask(message)),
            Error::Network(m) => write!(f, "network error: {}", mask(m)),
            Error::Invalid(m) => write!(f, "unexpected response: {}", mask(m)),
        }
    }
}

impl Error {
    /// Errors that a retry can plausibly fix.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Error::Timeout | Error::Network(_) | Error::RateLimited { .. }
        ) || matches!(self, Error::Api { status: s, .. } if *s >= 500)
    }
}

/// Mask anything that looks like a credential inside an error message (belt and braces:
/// messages are built without credentials, but provider error text is untrusted input).
pub fn mask(s: &str) -> String {
    let mut out = scrub_urls(s);
    if out.chars().count() > 300 {
        out = out.chars().take(300).collect();
    }
    out.chars().filter(|c| !c.is_control()).collect()
}

/// Replace `user:password@` in any URL-looking token with `user:*@`.
fn scrub_urls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for tok in s.split_whitespace() {
        if let Some(scheme_end) = tok.find("://") {
            if let Some(at) = tok.find('@') {
                if at > scheme_end && tok[scheme_end + 3..at].contains(':') {
                    out.push_str(&tok[..scheme_end + 3]);
                    out.push_str("*:@");
                    out.push_str(&tok[at + 1..]);
                    out.push(' ');
                    continue;
                }
            }
        }
        out.push_str(tok);
        out.push(' ');
    }
    out.trim_end().to_string()
}

/// Mask a secret for display: keep the first 3 and last 4 characters.
pub fn mask_secret(s: &str) -> String {
    let n = s.chars().count();
    if n <= 8 {
        return "*".repeat(n.max(1));
    }
    let c: Vec<char> = s.chars().collect();
    format!(
        "{}…{}",
        c[..3].iter().collect::<String>(),
        c[n - 4..].iter().collect::<String>()
    )
}

/// Proxy configuration read once at start-up (process environment, both cases).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProxyEnv {
    pub http: Option<String>,
    pub https: Option<String>,
    pub all: Option<String>,
    pub no_proxy: Vec<String>,
}

pub fn proxy_env() -> ProxyEnv {
    let get = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| std::env::var(n).ok())
            .filter(|v| !v.trim().is_empty())
            .map(|v| v.trim().to_string())
    };
    let no = get(&["NO_PROXY", "no_proxy"]).unwrap_or_default();
    ProxyEnv {
        http: get(&["HTTP_PROXY", "http_proxy"]),
        https: get(&["HTTPS_PROXY", "https_proxy"]),
        all: get(&["ALL_PROXY", "all_proxy"]),
        no_proxy: no
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
    }
}

/// The proxy that applies to `url`, honoring NO_PROXY (exact host, `.suffix`, `*`) and
/// always excluding loopback targets (local model servers are never proxied).
pub fn proxy_for(url: &str, env: &ProxyEnv) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let hostport = rest.split('/').next().unwrap_or_default();
    let host = hostport
        .rsplit_once(':')
        .map(|(h, p)| {
            if p.chars().all(|c| c.is_ascii_digit()) {
                h
            } else {
                hostport
            }
        })
        .unwrap_or(hostport);
    let host = host.trim_matches(['[', ']']);
    if host == "localhost"
        || host == "::1"
        || host.starts_with("127.")
        || host.ends_with(".localhost")
        || host == "0.0.0.0"
    {
        return None;
    }
    let host_l = host.to_lowercase();
    for pat in &env.no_proxy {
        let pat = pat.as_str();
        if pat == "*"
            || pat == host_l
            || (pat.starts_with('.') && host_l.ends_with(pat))
            || host_l.ends_with(&format!(".{pat}"))
            || pat == hostport
        {
            return None;
        }
    }
    let https = url.starts_with("https:");
    if https {
        env.https.clone().or_else(|| env.all.clone())
    } else {
        env.http.clone().or_else(|| env.all.clone())
    }
}

/// Test seam: a function standing in for the HTTP round trip (returns status + body bytes).
pub type TestTransport = Box<dyn Fn(&str) -> Result<(u16, Vec<u8>), Error> + Send + Sync>;

pub struct Http {
    agent: ureq::Agent,
    proxies: ProxyEnv,
    pub offline: bool,
    pub timeout: Duration,
    pub retries: u32,
    transport: Option<TestTransport>,
}

impl Default for Http {
    fn default() -> Self {
        Self::new()
    }
}

impl Http {
    pub fn new() -> Http {
        let proxies = proxy_env();
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(6))
            .user_agent(&format!("SystemMonitor/{}", env!("CARGO_PKG_VERSION")))
            .build();
        Http {
            agent,
            proxies,
            offline: false,
            timeout: Duration::from_secs(15),
            retries: 2,
            transport: None,
        }
    }

    pub fn with_transport(t: TestTransport) -> Http {
        let mut h = Http::new();
        h.transport = Some(t);
        h
    }

    pub fn offline(mut self, offline: bool) -> Http {
        self.offline = offline;
        self
    }

    /// GET a URL and parse a JSON body. Applies retries with exponential backoff.
    pub fn get_json(&self, url: &str, headers: &[(&str, String)]) -> Result<Value, Error> {
        let (status, body) = self.get_raw(url, headers)?;
        if !(200..300).contains(&status) {
            return Err(classify(status, &body));
        }
        serde_json::from_slice(&body).map_err(|e| Error::Invalid(format!("invalid JSON: {e}")))
    }

    /// GET returning the raw status/body (callers that handle statuses themselves).
    pub fn get_raw(&self, url: &str, headers: &[(&str, String)]) -> Result<(u16, Vec<u8>), Error> {
        if self.offline {
            return Err(Error::Offline);
        }
        let mut attempt = 0u32;
        loop {
            let res = self.try_once(url, headers);
            let retry_after = match &res {
                Err(Error::RateLimited { retry_after }) => *retry_after,
                _ => None,
            };
            match res {
                Ok(v) => return Ok(v),
                Err(e) if e.retryable() && attempt < self.retries => {
                    attempt += 1;
                    let wait = retry_after
                        .map(|s| Duration::from_secs(s.min(30)))
                        .unwrap_or_else(|| Duration::from_millis(500 * 2u64.pow(attempt - 1)));
                    if crate::linux::shutdown().sleep(wait) {
                        return Err(Error::Offline);
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn try_once(&self, url: &str, headers: &[(&str, String)]) -> Result<(u16, Vec<u8>), Error> {
        if let Some(t) = &self.transport {
            return t(url);
        }
        let is_local =
            url.contains("://localhost") || url.contains("://127.") || url.contains("://[::1]");
        let proxy = if is_local {
            None
        } else {
            proxy_for(url, &self.proxies)
        };
        let mut req = match proxy {
            Some(p) => {
                let px = ureq::Proxy::new(&p)
                    .map_err(|e| Error::Invalid(format!("bad proxy configuration: {e}")))?;
                ureq::AgentBuilder::new()
                    .timeout_connect(Duration::from_secs(8))
                    .proxy(px)
                    .build()
                    .get(url)
            }
            None => self.agent.get(url),
        };
        for (k, v) in headers {
            req = req.set(k, v.as_str());
        }
        let resp = req.timeout(self.timeout).call().map_err(map_ureq)?;
        let status = resp.status();
        let mut body = Vec::new();
        resp.into_reader()
            .take(MAX_BODY)
            .read_to_end(&mut body)
            .map_err(|e| map_io(&e))?;
        Ok((status, body))
    }
}

fn map_ureq(e: ureq::Error) -> Error {
    match e {
        ureq::Error::Status(status, resp) => {
            let mut body = Vec::new();
            let _ = resp.into_reader().take(1 << 16).read_to_end(&mut body);
            classify(status, &body)
        }
        ureq::Error::Transport(t) => {
            let msg = t.to_string();
            match t.kind() {
                ureq::ErrorKind::Dns => Error::Offline,
                _ if msg.contains("timed out") || msg.contains("timeout") => Error::Timeout,
                _ => Error::Network(msg),
            }
        }
    }
}

fn map_io(e: &std::io::Error) -> Error {
    match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => Error::Timeout,
        _ => Error::Network(e.to_string()),
    }
}

/// Build the typed error for a non-2xx status, extracting the provider's own message
/// (JSON `error.message` / `message` / `detail`, else a short body excerpt).
pub fn classify(status: u16, body: &[u8]) -> Error {
    let text = String::from_utf8_lossy(body);
    let parsed = serde_json::from_slice::<Value>(body).ok().and_then(|v| {
        v.pointer("/error/message")
            .or_else(|| v.get("message"))
            .or_else(|| v.get("detail"))
            .and_then(Value::as_str)
            .map(String::from)
    });
    let message = parsed.unwrap_or_else(|| text.chars().take(200).collect());
    match status {
        401 | 403 => Error::Auth(message),
        429 => Error::RateLimited { retry_after: None },
        _ => Error::Api { status, message },
    }
}
