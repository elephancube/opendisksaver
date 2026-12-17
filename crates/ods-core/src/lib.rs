//! OS-independent core: data model, `Scanner`/`CloudState` traits, aggregation, query API,
//! rules, verdicts, journal, settings and the action pipeline.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod aggregate;
pub mod attrs;
pub mod canon;
pub mod cloud;
pub mod denylist;
pub mod duplicates;
pub mod hardlink;
pub mod journal;
pub mod model;
pub mod online_only;
pub mod pipeline;
pub mod query;
pub mod recycle;
pub mod rules;
pub mod scan;
pub mod settings;
pub mod traversal;
pub mod verdict;
pub mod volume;
pub mod wtf8;
