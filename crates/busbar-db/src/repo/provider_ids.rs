//! Provider ids Busbar stores under a different name than this server uses.
//!
//! The stored rows are never rewritten: Busbar finds its providers by its own id, so a rename would
//! orphan them on a rollback. Reads translate to our id, lookups match either id.

/// (Busbar's stored id, ours).
const BUSBAR_PROVIDER_IDS: &[(&str, &str)] = &[("freepi", "free-pi"), ("mmf", "mimo-free")];

/// Our id for a provider id as stored.
pub fn canonical_provider(stored: &str) -> &str {
    BUSBAR_PROVIDER_IDS
        .iter()
        .find(|(busbar, _)| *busbar == stored)
        .map_or(stored, |(_, ours)| ours)
}

/// The two ids a row of `provider` may be stored under: ours first, then Busbar's (the same id twice
/// when the provider has no other name), ready for `provider IN (?, ?)`.
pub fn stored_provider_ids(provider: &str) -> [&str; 2] {
    let ours = canonical_provider(provider);
    let busbar = BUSBAR_PROVIDER_IDS
        .iter()
        .find(|(_, name)| *name == ours)
        .map_or(ours, |(busbar, _)| busbar);
    [ours, busbar]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_names_reach_the_same_pair() {
        assert_eq!(canonical_provider("freepi"), "free-pi");
        assert_eq!(canonical_provider("openai"), "openai");
        assert_eq!(stored_provider_ids("freepi"), ["free-pi", "freepi"]);
        assert_eq!(stored_provider_ids("mimo-free"), ["mimo-free", "mmf"]);
        assert_eq!(stored_provider_ids("openai"), ["openai", "openai"]);
    }
}
