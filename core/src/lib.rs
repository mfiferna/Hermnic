//! HermNIC core: NIC enumeration, per-NIC bound HTTP proxy, bound DNS resolution,
//! session management, browser detection and launching. Zero UI dependencies.
//!
//! Rust port of BindProxy.Core (C#). Behavior is specified by the original test
//! suite, which is ported alongside.

pub mod browsers;
pub mod dns;
pub mod format;
pub mod i18n;
pub mod launch;
pub mod nic;
pub mod proxy;
pub mod session;
