//! Fixed prompt-cache rules per provider kind: how long a written prefix
//! stays warm and the smallest prefix the provider caches.

use routectl_core::provider_kind::config as kind;

/// Prompt-cache rules of one provider kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheRules {
    /// How long a written prefix stays warm, in seconds.
    pub ttl_seconds: u32,
    /// Smallest prefix the provider caches, in tokens.
    pub min_prefix_tokens: u32,
}

const ANTHROPIC_FAMILY_RULES: CacheRules = CacheRules {
    ttl_seconds: 300,
    min_prefix_tokens: 4096,
};

/// The cache rules for a provider kind (the family token derived from a
/// `[providers.X] format`), or `None` for any kind other than
/// `anthropic-api` and `bedrock`.
#[must_use]
pub fn cache_rules(provider_kind: &str) -> Option<CacheRules> {
    match provider_kind {
        kind::ANTHROPIC_API | kind::BEDROCK => Some(ANTHROPIC_FAMILY_RULES),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_anthropic_api_and_bedrock_carry_cache_rules() {
        let five_minutes_4096 = Some(CacheRules {
            ttl_seconds: 300,
            min_prefix_tokens: 4096,
        });
        let cases = [
            ("anthropic-api", five_minutes_4096),
            ("bedrock", five_minutes_4096),
            ("openai-compat", None),
            ("openai-responses", None),
            ("gemini", None),
            ("some-future-kind", None),
            ("", None),
        ];
        for (provider_kind, expected) in cases {
            assert_eq!(
                cache_rules(provider_kind),
                expected,
                "cache rules for {provider_kind:?}",
            );
        }
    }
}
