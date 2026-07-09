pub mod message;
pub mod resolver;

pub use message::{DnsAnswer, DnsMessageError};
pub use resolver::{DnsError, DnsResolver, Resolver, SwappableResolver};
