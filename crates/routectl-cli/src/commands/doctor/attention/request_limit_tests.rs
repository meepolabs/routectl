use super::*;

/// The fix names the place the limit is set in, or none when it is set in
/// several; a name is quoted without what would end the quotes.
#[test]
fn the_fix_names_the_place_the_limit_is_set_in() {
    let rows = [
        (
            RequestLimitPlace::ProviderEntry("relay".into()),
            " of provider entry `relay`",
        ),
        (RequestLimitPlace::Pool("team".into()), " of pool `team`"),
        (RequestLimitPlace::Several, ""),
        (RequestLimitPlace::Pool("a`b".into()), " of pool `a?b`"),
    ];
    for (place, owner) in rows {
        assert_eq!(
            remediation(&place),
            format!(
                "raise `rpm_limit`{owner} in the config, or use an alias with a fallback model"
            ),
            "{place:?}"
        );
    }
}
