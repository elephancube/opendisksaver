//! OS-independent core: data model, `Scanner`/`CloudState` traits, aggregation and query API
//! (later: rules, verdicts, action pipeline, journal, settings).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(1 + 1, 2);
    }
}
