//! The one HTTP client Tern has, for the release check (spec 0011) and
//! plugin registries (spec 0024). Nothing here runs before the first
//! frame, and nothing is sent unless one of the two asks.

use std::time::Duration;

/// How long a request may take in all.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// A client whose requests carry no header about the user or the machine
/// beyond `User-Agent: tern/<version>` [load-bearing]. TLS checks against
/// the OS's certificates, and `HTTPS_PROXY` is honored. It keeps no
/// cookies. With `redirects` 0 a redirect comes back as the response, for
/// a caller that decides itself where it may be sent.
pub fn agent(redirects: u32, timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(timeout)
        .timeout_connect(Some(TIMEOUT))
        .max_redirects(redirects)
        .user_agent(concat!("tern/", env!("CARGO_PKG_VERSION")))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .proxy(ureq::Proxy::try_from_env())
        .build()
        .into()
}
