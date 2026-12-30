use serde::Deserialize;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Hash)]
#[serde(deny_unknown_fields)]
struct Rule {
    enabled: bool,
    adult: bool,
}

#[derive(Default, PartialEq, Eq, Hash)]
pub(crate) struct Policy(Option<BTreeMap<String, Rule>>);

impl Policy {
    // Without a managed file, preserve the static TOML configuration.
    pub(crate) fn load() -> Self {
        match std::env::var_os("STATION_NEWS_POLICY") {
            None => Self::default(),
            Some(path) => match std::fs::read(&path) {
                Ok(bytes) => Self::parse(Some(&bytes)),
                Err(_) => {
                    tracing::warn!(target: "news_policy", reason = "read_failed");
                    Self::parse(None)
                }
            },
        }
    }

    fn parse(data: Option<&[u8]>) -> Self {
        let map = match data {
            Some(raw) => match serde_json::from_slice(raw) {
                Ok(map) => map,
                Err(_) => {
                    tracing::warn!(target: "news_policy", reason = "invalid_json");
                    BTreeMap::new()
                }
            },
            None => BTreeMap::new(),
        };
        Self(Some(map))
    }

    pub(crate) fn allows(&self, name: &str, adult: bool, include_adult: bool) -> bool {
        match &self.0 {
            None => include_adult || !adult,
            // A dynamic rule can only narrow access, never widen it.
            Some(map) => map
                .get(name)
                .is_some_and(|rule| rule.enabled && (include_adult || !(adult || rule.adult))),
        }
    }

    pub(crate) fn revision(&self, child: bool) -> String {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        format!(
            "{}-{:016x}",
            if child { "child" } else { "adult" },
            h.finish()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn managed_sources_fail_closed_and_separate_profiles() {
        let p = Policy::parse(Some(br#"{"a":{"enabled":true,"adult":true},"b":{"enabled":false,"adult":false},"d":{"enabled":true,"adult":false}}"#));
        assert!(p.allows("a", false, true));
        assert!(!p.allows("a", false, false));
        assert!(!p.allows("b", false, true));
        assert!(!p.allows("c", false, true));
        assert!(!Policy::parse(None).allows("a", false, true));
        assert!(!Policy::parse(Some(b"bad")).allows("a", false, true));
        assert_ne!(p.revision(true), p.revision(false));
        assert_ne!(p.revision(true), Policy::default().revision(true));
        assert!(!Policy::default().allows("a", true, false));
        // A dynamic adult=false entry never downgrades a static adult feed.
        assert!(!p.allows("d", true, false));
        assert!(p.allows("d", true, true));
    }
}
