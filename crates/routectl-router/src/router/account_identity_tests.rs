//! `Router::account_identities` and `AccountIdentities::from_config` name the
//! same accounts under the same identity: the smallest entry naming an
//! account, and the label of its own `oauth://` credential.

use std::sync::Arc;

use routectl_auth::{SecretRef, SecretStore};
use routectl_providers::anthropic_api::AuthKind;

use super::{AccountIdentities, AccountIdentity, Router};
use crate::config::{Auth, Config, Format, ModelEntry, PoolEntry, ProviderEntry};
use crate::factory::{BuildOptions, build_resolved_models};

/// Resolves every reference to a fixed token, so no test reads an
/// environment variable, a file or the managed credential store.
struct FixedTokenStore;

#[async_trait::async_trait]
impl SecretStore for FixedTokenStore {
    async fn get(&self, _: &SecretRef) -> routectl_core::Result<String> {
        Ok("token".into())
    }
    async fn set(&self, _: &SecretRef, _: &str) -> routectl_core::Result<()> {
        Ok(())
    }
    async fn delete(&self, _: &SecretRef) -> routectl_core::Result<()> {
        Ok(())
    }
}

fn oauth_entry(uri: &str) -> ProviderEntry {
    ProviderEntry::anthropic_api(uri).with_auth_kind(AuthKind::OauthBearer)
}

async fn built_router(config: Config) -> Router {
    let store: Arc<dyn SecretStore> = Arc::new(FixedTokenStore);
    let (models, failed) = build_resolved_models(&config, store, BuildOptions::default())
        .await
        .expect("the fixture builds");
    assert!(failed.is_empty(), "no model fails to build: {failed:?}");
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

fn listed(identities: &AccountIdentities) -> Vec<(String, String, Option<String>)> {
    identities
        .iter()
        .map(|(account, identity)| {
            (
                account.to_string(),
                identity.provider_entry.clone(),
                identity.login_label.clone(),
            )
        })
        .collect()
}

fn row(account: &str, entry: &str, label: Option<&str>) -> (String, String, Option<String>) {
    (
        account.to_string(),
        entry.to_string(),
        label.map(str::to_string),
    )
}

/// One login reached directly through `zeta` and pooled through `alpha`, a
/// second login only in the pool, an unlabeled login, an `env://` key and a
/// forwarded entry. `model_names` orders the models so the larger entry is
/// met first in one call and last in the other.
fn mixed_config(model_names: [&str; 4]) -> Config {
    let mut config = Config::default();
    for (entry, provider) in [
        ("zeta", oauth_entry("oauth://anthropic#work")),
        ("alpha", oauth_entry("oauth://anthropic#work")),
        ("bob-seat", oauth_entry("oauth://anthropic#bob")),
        ("plain", oauth_entry("oauth://anthropic")),
        (
            "keyed",
            ProviderEntry::anthropic_api("env://ROUTECTL_ACCOUNT_IDENTITY_TEST_KEY"),
        ),
        (
            "relay",
            ProviderEntry::anthropic_api("forwarded")
                .with_credential("forwarded")
                .with_auth(Auth::Bearer),
        ),
    ] {
        config.providers.insert(entry.into(), provider);
    }
    config.pools.insert(
        "team".into(),
        PoolEntry::new(vec!["bob-seat".into(), "alpha".into()]),
    );
    let [direct, pooled, plain, rest] = model_names;
    for (nickname, provider) in [(direct, "zeta"), (pooled, "team"), (plain, "plain")] {
        config.models.insert(
            nickname.into(),
            ModelEntry::new(provider, "claude-opus-4-7"),
        );
    }
    config
        .models
        .insert(rest.into(), ModelEntry::new("keyed", "claude-opus-4-7"));
    config.models.insert(
        "z-relay".into(),
        ModelEntry::new("relay", "claude-opus-4-7"),
    );
    config
}

fn expected() -> Vec<(String, String, Option<String>)> {
    vec![
        row("#keyed", "keyed", None),
        row("anthropic", "plain", None),
        row("anthropic#bob", "bob-seat", Some("bob")),
        row("anthropic#work", "alpha", Some("work")),
    ]
}

#[tokio::test]
async fn a_built_router_lists_each_account_once_under_its_smallest_entry() {
    for names in [
        ["a-direct", "b-pooled", "c-plain", "d-keyed"],
        ["d-direct", "a-pooled", "c-plain", "b-keyed"],
    ] {
        // Arrange
        let config = mixed_config(names);
        crate::factory::validate_pools(&config).expect("a servable pool");
        let router = built_router(config).await;

        // Act
        let identities = router.account_identities();

        // Assert
        assert_eq!(listed(&identities), expected(), "{names:?}");
    }
}

/// The config walk and the built router name the same accounts under the
/// same identity, so a surface holding only a config agrees with the
/// status panels.
#[tokio::test]
async fn the_config_walk_matches_the_built_router() {
    for names in [
        ["a-direct", "b-pooled", "c-plain", "d-keyed"],
        ["d-direct", "a-pooled", "c-plain", "b-keyed"],
    ] {
        // Arrange
        let config = mixed_config(names);
        let router = built_router(config.clone()).await;

        // Act
        let from_config = AccountIdentities::from_config(&config);

        // Assert
        assert_eq!(from_config, router.account_identities(), "{names:?}");
        assert_eq!(listed(&from_config), expected(), "{names:?}");
    }
}

#[test]
fn lookups_answer_for_listed_accounts_only() {
    // Arrange
    let identities = AccountIdentities::from_config(&mixed_config([
        "a-direct", "b-pooled", "c-plain", "d-keyed",
    ]));

    // Act
    let work = identities.get("anthropic#work");

    // Assert
    assert_eq!(
        work,
        Some(&AccountIdentity {
            provider_entry: "alpha".into(),
            login_label: Some("work".into()),
        })
    );
    assert!(identities.contains("#keyed"));
    assert!(!identities.contains("anthropic#gone"));
    assert!(
        !identities.contains("#relay"),
        "a forwarded entry names no account"
    );
    assert_eq!(identities.get("anthropic#gone"), None);
}

/// A cloud credential with no key reference is its entry's own account, and an
/// entry no model dispatches on lists none.
#[test]
fn a_cloud_entry_is_listed_as_its_own_account_and_an_unrouted_entry_is_not() {
    // Arrange
    let mut config = mixed_config(["a-direct", "b-pooled", "c-plain", "d-keyed"]);
    config.providers.insert(
        "cloud".into(),
        ProviderEntry::cloud_aws(
            Format::BedrockInvoke,
            "us-east-1",
            "aws://chain",
            Auth::AwsSigv4,
        ),
    );
    config.models.insert(
        "e-cloud".into(),
        ModelEntry::new("cloud", "claude-opus-4-7"),
    );
    config.providers.insert(
        "idle".into(),
        ProviderEntry::anthropic_api("env://ROUTECTL_ACCOUNT_IDENTITY_IDLE_KEY"),
    );

    // Act
    let identities = AccountIdentities::from_config(&config);

    // Assert
    assert_eq!(
        identities.get("#cloud"),
        Some(&AccountIdentity {
            provider_entry: "cloud".into(),
            login_label: None,
        })
    );
    assert!(!identities.contains("#idle"));
}

/// Each entry resolves to the account a built target on it carries, by the
/// same rule the config walk lists accounts under, without a build: a login
/// entry to its seat, a key entry to `#<entry>`, and a forwarded or unknown
/// entry to none.
#[tokio::test]
async fn account_of_entry_names_the_account_a_built_target_on_it_carries() {
    // Arrange
    let config = mixed_config(["a-direct", "b-pooled", "c-plain", "d-keyed"]);
    let router = built_router(config.clone()).await;
    let built: std::collections::BTreeMap<String, Option<String>> = router
        .status_targets(std::time::Instant::now())
        .into_iter()
        .map(|target| (target.provider_name, target.account))
        .collect();
    assert!(
        built.len() >= 5,
        "positive control: every entry built a target: {built:?}"
    );

    // Act
    let resolved: std::collections::BTreeMap<String, Option<String>> = built
        .keys()
        .map(|entry| {
            (
                entry.clone(),
                AccountIdentities::account_of_entry(&config, entry),
            )
        })
        .collect();

    // Assert
    assert_eq!(resolved, built);
    assert_eq!(
        resolved["relay"], None,
        "a forwarded entry names no account"
    );
    assert_eq!(
        resolved["alpha"].as_deref(),
        Some("anthropic#work"),
        "a pooled login entry"
    );
    assert_eq!(AccountIdentities::account_of_entry(&config, "gone"), None);
}

/// The label is drawn unless the entry already ends in it: exactly, and as a
/// whole piece of the name.
///
/// Mutation checks: compare without regard to case -> red (`different case`);
/// take any suffix for a whole piece -> red (`no separator`); drop one
/// separator from the list -> red (its row); drop the equality arm -> red
/// (`label equal to the entry`); drop the empty-label arm -> red (`empty
/// label`).
#[test]
fn display_name_leaves_out_a_label_the_entry_already_ends_in() {
    let rows: [(&str, &str, Option<&str>, &str); 19] = [
        ("label equal to the entry", "home", Some("home"), "home"),
        ("after a hyphen", "lab-home", Some("home"), "lab-home"),
        ("after an underscore", "lab_home", Some("home"), "lab_home"),
        ("after a dot", "lab.home", Some("home"), "lab.home"),
        (
            "a label with a separator of its own",
            "lab-home-west",
            Some("home-west"),
            "lab-home-west",
        ),
        ("no separator", "workhome", Some("home"), "workhome (home)"),
        ("after a space", "lab home", Some("home"), "lab home (home)"),
        (
            "label at the start",
            "home-lab",
            Some("home"),
            "home-lab (home)",
        ),
        (
            "different case",
            "lab-Home",
            Some("home"),
            "lab-Home (home)",
        ),
        ("no label", "lab-home", None, "lab-home"),
        ("empty label", "lab", Some(""), "lab"),
        (
            "label longer than the entry",
            "lab",
            Some("my-lab"),
            "lab (my-lab)",
        ),
        (
            "non-ASCII, same",
            "lab-\u{e9}t\u{e9}",
            Some("\u{e9}t\u{e9}"),
            "lab-\u{e9}t\u{e9}",
        ),
        (
            "non-ASCII, no separator",
            "\u{e9}t\u{e9}",
            Some("t\u{e9}"),
            "\u{e9}t\u{e9} (t\u{e9})",
        ),
        (
            "non-ASCII, label longer in bytes",
            "a",
            Some("\u{e9}t\u{e9}"),
            "a (\u{e9}t\u{e9})",
        ),
        (
            "an entry that reads like an entry and its label",
            "lab (home)",
            None,
            r#""lab (home)""#,
        ),
        (
            "the same with a label of its own",
            "lab (home)",
            Some("west"),
            r#""lab (home)" (west)"#,
        ),
        (
            "an entry that starts with a quote mark",
            r#""lab""#,
            None,
            r#""\"lab\"""#,
        ),
        (
            "a bracket with no space before it",
            "lab(home)",
            None,
            "lab(home)",
        ),
    ];
    for (name, entry, label, expected) in rows {
        let identity = AccountIdentity {
            provider_entry: entry.into(),
            login_label: label.map(str::to_string),
        };

        assert_eq!(identity.display_name(), expected, "{name}");
    }
}

/// Two accounts never read the same, on a config that comes as close as its
/// free-text names allow: one entry spelled like another's entry and label,
/// and two whose quote marks and labels would meet without the escapes.
///
/// Mutation checks: draw every entry as it is -> red (the first pair); wrap
/// an odd entry in quote marks without escaping it -> red (the second).
#[test]
fn two_accounts_never_share_a_display_name() {
    let pairs = [
        [
            ("lab (home)", "oauth://anthropic"),
            ("lab", "oauth://anthropic#home"),
        ],
        [
            (r#"""#, r#"oauth://anthropic#" (a"#),
            (r#""" ("#, "oauth://anthropic#a"),
        ],
    ];
    for pair in pairs {
        // Arrange
        let mut config = Config::default();
        for (index, (entry, uri)) in pair.into_iter().enumerate() {
            config.providers.insert(entry.into(), oauth_entry(uri));
            config.models.insert(
                format!("m-{index}"),
                ModelEntry::new(entry, "claude-opus-4-7"),
            );
        }

        // Act
        let identities = AccountIdentities::from_config(&config);
        let names: std::collections::BTreeSet<String> = identities
            .iter()
            .map(|(_, identity)| identity.display_name())
            .collect();

        // Assert
        assert_eq!(identities.iter().count(), 2, "control: {pair:?}");
        assert_eq!(names.len(), 2, "{pair:?}: {names:?}");
    }
}
