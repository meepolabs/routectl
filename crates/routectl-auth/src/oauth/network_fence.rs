//! Keeps the HTTP clients of a test build off the network.
//!
//! Compiled only under `cfg(any(test, feature = "test-utils"))`, and the
//! feature is enabled from dev-dependencies alone, so a release build has no
//! such module.

use std::sync::{Arc, Mutex, PoisonError};

use reqwest::ClientBuilder;
use reqwest::dns::{Name, Resolve, Resolving};

/// Every host name a fenced client was asked to resolve, process-wide.
static REFUSED: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct RefuseEveryName;

impl Resolve for RefuseEveryName {
    fn resolve(&self, name: Name) -> Resolving {
        REFUSED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(name.as_str().to_owned());
        Box::pin(std::future::ready(Err(
            "a test build resolves no host name".into(),
        )))
    }
}

/// Have the client resolve no host name and use no proxy. An IP address, and a
/// name pinned with [`ClientBuilder::resolve`], still work.
pub fn fence(builder: ClientBuilder) -> ClientBuilder {
    builder.no_proxy().dns_resolver(Arc::new(RefuseEveryName))
}

/// Every host name any fenced client of this process was refused so far.
pub fn refused_hosts() -> Vec<String> {
    REFUSED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}
