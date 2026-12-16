//! Provider-neutral market-data ports, evidence-based coverage and recovery.
pub mod catalog;
pub mod coverage;
pub mod journal;
pub mod provider;
pub mod recovery;
pub mod route;

pub use terminal_domain::identity;
