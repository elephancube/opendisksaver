//! OS-independent core: data model, `Scanner`/`CloudState` traits, aggregation and query API
//! (later: rules, verdicts, action pipeline, journal, settings).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod attrs;
pub mod model;
pub mod wtf8;
