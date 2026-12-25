//! Loaded via `#[cfg(test)] #[path = ...] mod tests;` in
//! `login_surface_availability.rs`.
//!
//! The property under test is that each scan reports a gap only when that
//! gap actually exists, and that the printed shape never invents an
//! upstream model id -- a plausible-looking wrong id is a 404 at the
//! operator's first request.

use routectl_router::{AliasValue, Config, alias_steps, resolve_alias_value};

use super::{NICKNAME_PLACEHOLDER, UPSTREAM_PLACEHOLDER, availability_gap};

fn parse(text: &str) -> Config {
    toml::from_str(text).expect("fixture config parses")
}

/// A pooled anthropic seat with the routing rows the caller supplies.
fn pooled(routing: &str) -> Config {
    parse(&format!(
        "[providers.anthropic-default]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n\
         [pools.anthropic]\n\
         members = [\"anthropic-default\"]\n\
         accepts_new_logins = true\n\
         {routing}"
    ))
}

#[test]
fn a_seat_no_model_names_reports_the_model_shape_pointing_at_the_pool() {
    // Arrange: the pool exists, nothing routes to it.
    let config = pooled("");

    // Act
    let gap = availability_gap(&config, "anthropic-default", Some("anthropic"))
        .expect("no model means a gap");

    // Assert: the model points at the POOL, so a later login's seat serves
    // the same model without a second edit.
    assert!(gap.contains("[models."), "{gap}");
    assert!(gap.contains(r#"provider = "anthropic""#), "{gap}");
}

#[test]
fn the_model_shape_never_guesses_an_upstream_model_id() {
    // Arrange + Act
    let gap = availability_gap(&pooled(""), "anthropic-default", Some("anthropic")).expect("gap");

    // Assert: the upstream slot is the placeholder, and no vendor model id
    // shape leaked into it.
    assert!(
        gap.contains(UPSTREAM_PLACEHOLDER),
        "the upstream slot must stay a placeholder: {gap}"
    );
    for guess in ["claude-", "gpt-", "gemini-", "grok-"] {
        assert!(
            !gap.contains(guess),
            "guessed an upstream id `{guess}`: {gap}"
        );
    }
}

#[test]
fn an_unpooled_seat_reports_the_model_shape_pointing_at_the_entry() {
    // Arrange: no pool at all (the entry stands alone).
    let config = parse(
        "[providers.anthropic-default]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n",
    );

    // Act
    let gap = availability_gap(&config, "anthropic-default", None).expect("gap");

    // Assert
    assert!(gap.contains(r#"provider = "anthropic-default""#), "{gap}");
}

#[test]
fn a_model_naming_the_pool_with_no_alias_reports_the_alias_gap_not_the_model_gap() {
    // Arrange: routing exists one step in.
    let config = pooled(
        "[models.opus]\n\
         provider = \"anthropic\"\n\
         upstream = \"claude-opus-4-8\"\n",
    );

    // Act
    let gap = availability_gap(&config, "anthropic-default", Some("anthropic")).expect("gap");

    // Assert: the alias gap, naming the model that exists.
    assert!(gap.contains("[aliases]"), "{gap}");
    assert!(gap.contains(r#"default = "opus""#), "{gap}");
    assert!(!gap.contains("[models."), "the model step is done: {gap}");
}

#[test]
fn a_model_naming_the_entry_directly_also_counts_as_routed() {
    // A model may name the entry rather than its pool; either is servable,
    // so neither may be reported as a missing model.
    let config = pooled(
        "[models.opus]\n\
         provider = \"anthropic-default\"\n\
         upstream = \"claude-opus-4-8\"\n",
    );

    let gap = availability_gap(&config, "anthropic-default", Some("anthropic")).expect("gap");

    assert!(gap.contains("[aliases]"), "{gap}");
}

#[test]
fn a_fully_routed_seat_reports_no_gap() {
    // Arrange
    let config = pooled(
        "[models.opus]\n\
         provider = \"anthropic\"\n\
         upstream = \"claude-opus-4-8\"\n\
         [aliases]\n\
         default = \"opus\"\n",
    );

    // Act / Assert
    assert!(
        availability_gap(&config, "anthropic-default", Some("anthropic")).is_none(),
        "a servable seat has no gap to report"
    );
}

#[test]
fn an_alias_chain_reaching_the_model_counts_as_reachable() {
    // A chain alias is a list, so a scan reading only single-string
    // aliases would report a false gap.
    let config = pooled(
        "[models.opus]\n\
         provider = \"anthropic\"\n\
         upstream = \"claude-opus-4-8\"\n\
         [models.other]\n\
         provider = \"anthropic\"\n\
         upstream = \"claude-sonnet-4-5\"\n\
         [aliases]\n\
         default = [\"other\", \"opus\"]\n",
    );

    assert!(availability_gap(&config, "anthropic-default", Some("anthropic")).is_none());
}

#[test]
fn any_alias_leading_to_the_model_counts_as_reachable() {
    for (case, aliases) in [
        ("an alias other than default", "fast = \"opus\"\n"),
        ("a glob key", "\"claude-*\" = \"opus\"\n"),
        (
            "two nested aliases",
            "default = \"mid\"\nmid = \"inner\"\ninner = \"opus\"\n",
        ),
        (
            "a glob key matching the model name, which no chain entry follows",
            "default = \"opus\"\n\"op*\" = \"default\"\n",
        ),
    ] {
        let config = pooled(&format!(
            "[models.opus]\n\
             provider = \"anthropic\"\n\
             upstream = \"claude-opus-4-8\"\n\
             [aliases]\n{aliases}"
        ));

        let gap = availability_gap(&config, "anthropic-default", Some("anthropic"));

        assert!(gap.is_none(), "{case}: {gap:?}");
    }
}

#[test]
fn an_alias_reaching_only_an_unrelated_model_is_not_reachability() {
    // Arrange: an alias exists, but it names a model on another provider.
    let config = pooled(
        "[providers.other]\n\
         format = \"openai-chat\"\n\
         base_url = \"http://127.0.0.1:1\"\n\
         credential = \"env://OTHER_KEY\"\n\
         auth = \"bearer\"\n\
         [models.opus]\n\
         provider = \"anthropic\"\n\
         upstream = \"claude-opus-4-8\"\n\
         [models.gpt]\n\
         provider = \"other\"\n\
         upstream = \"gpt-4o\"\n\
         [aliases]\n\
         default = \"gpt\"\n",
    );

    // Act
    let gap = availability_gap(&config, "anthropic-default", Some("anthropic")).expect("gap");

    // Assert
    assert!(gap.contains("[aliases]"), "{gap}");
    assert!(gap.contains(r#"default = "opus""#), "{gap}");
}

#[test]
fn a_pool_name_needing_toml_quoting_is_quoted_in_the_model_shape() {
    // An operator-written pool name can carry a dot, which written bare
    // would split the key path in the pasteable shape.
    let config = parse(
        "[providers.anthropic-default]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n\
         [pools.\"a.b\"]\n\
         members = [\"anthropic-default\"]\n\
         accepts_new_logins = true\n",
    );

    let gap = availability_gap(&config, "anthropic-default", Some("a.b")).expect("gap");

    assert!(gap.contains(r#"provider = "a.b""#), "{gap}");
}

/// The first model `wire` leads to.
fn first_model(config: &Config, wire: &str) -> Option<String> {
    let value = resolve_alias_value(config, wire)?;
    let steps = alias_steps(config, &value).expect("within the depth bound");
    steps.into_iter().flat_map(|step| step.models).next()
}

/// `config` after the operator follows `gap`: `renamed` takes the place of
/// the placeholder, a shown model header renames the model `from`, and the
/// shown aliases are written.
fn following_the_advice(mut config: Config, gap: &str, from: &str) -> Config {
    let block = gap.split_once("\n\n").expect("a sentence, then TOML").1;
    let shown: toml::Table = block
        .replace(NICKNAME_PLACEHOLDER, "renamed")
        .parse()
        .expect("the advice is TOML");
    if shown.contains_key("models") {
        let model = config.models.remove(from).expect("the model exists");
        config.models.insert("renamed".into(), model);
    }
    for (key, target) in shown["aliases"].as_table().expect("an alias table") {
        let target = target.as_str().expect("one model").to_owned();
        config
            .aliases
            .insert(key.clone(), AliasValue::Single(target));
    }
    config
}

/// Each row leaves the account without an alias; doing what the hint says
/// must send a request there and end the hint.
#[test]
fn following_the_alias_advice_routes_a_request_to_the_account() {
    const OPUS: &str = "[models.opus]\nprovider = \"anthropic\"\nupstream = \"u\"\n";
    const SONNET: &str = "[models.sonnet]\nprovider = \"anthropic\"\nupstream = \"u\"\n";
    const DEFAULT: &str = "[models.default]\nprovider = \"anthropic\"\nupstream = \"u\"\n";
    for (case, from, models, aliases) in [
        ("no alias", "opus", OPUS.to_owned(), ""),
        (
            "an alias has the model's name",
            "opus",
            OPUS.to_owned(),
            "opus = \"other\"",
        ),
        (
            "the only entry naming the model means that alias",
            "opus",
            OPUS.to_owned(),
            "opus = \"other\"\nouter = \"opus\"",
        ),
        (
            "the model's name was already tried as default",
            "opus",
            OPUS.to_owned(),
            "opus = \"other\"\ndefault = \"opus\"",
        ),
        (
            "only the first of two models shares its name",
            "opus",
            [OPUS, SONNET].concat(),
            "opus = \"other\"",
        ),
        (
            "a glob key matches the model's name",
            "opus",
            OPUS.to_owned(),
            "\"op*\" = \"other\"",
        ),
        (
            "the model is named default",
            "default",
            DEFAULT.to_owned(),
            "",
        ),
    ] {
        // Arrange
        let config = pooled(&format!(
            "[providers.elsewhere]\n\
             format = \"openai-chat\"\n\
             base_url = \"http://127.0.0.1:1\"\n\
             credential = \"env://OTHER_KEY\"\n\
             auth = \"bearer\"\n\
             [models.other]\n\
             provider = \"elsewhere\"\n\
             upstream = \"u\"\n\
             {models}[aliases]\n{aliases}\n"
        ));

        // Act
        let gap = availability_gap(&config, "anthropic-default", Some("anthropic"))
            .unwrap_or_else(|| panic!("{case}: the hint is missing"));
        let config = following_the_advice(config, &gap, from);

        // Assert
        let errors = routectl_router::collect_config_validation(&config).errors;
        assert!(errors.is_empty(), "{case}: {errors:?}");
        let reached = first_model(&config, "an-unlisted-name")
            .unwrap_or_else(|| panic!("{case}: nothing answers"));
        assert_eq!(
            config.models[&reached].provider, "anthropic",
            "{case}: {gap}"
        );
        let after = availability_gap(&config, "anthropic-default", Some("anthropic"));
        assert!(after.is_none(), "{case}: {after:?}");
    }
}
