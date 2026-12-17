//! OS-independent core: data model, `Scanner`/`CloudState` traits, aggregation and query API
//! (later: rules, verdicts, action pipeline, journal, settings).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod aggregate;
pub mod attrs;
pub mod canon;
pub mod denylist;
pub mod journal;
pub mod model;
pub mod query;
pub mod rules;
pub mod scan;
pub mod settings;
pub mod traversal;
pub mod volume;
pub mod wtf8;
