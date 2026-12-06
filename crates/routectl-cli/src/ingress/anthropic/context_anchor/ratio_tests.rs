//! Sample admission, the model band, the moving average and applying a
//! ratio, all in saturating integer permille.

use super::{
    IDENTITY_PERMILLE, MODEL_RATIO_MAX_PERMILLE, MODEL_RATIO_MIN_PERMILLE,
    RATIO_SAMPLE_FLOOR_TOKENS, RatioSample, apply_ratio, model_average_step,
};

#[test]
fn sample_admission_refuses_small_or_empty_evidence_for_both_tiers() {
    // (case, raw total, terminal input, admitted)
    let rows = [
        ("raw 0", 0, 5_000, false),
        ("raw 1023", 1_023, 5_000, false),
        ("terminal 0", 4_096, 0, false),
        ("raw 0 and terminal 0", 0, 0, false),
        ("raw 1024", 1_024, 1_024, true),
        ("raw far above the floor", 300_000, 270_000, true),
    ];
    for (case, raw, terminal, admitted) in rows {
        let sample = RatioSample::admit(raw, terminal);

        assert_eq!(sample.is_some(), admitted, "{case}");
    }
    assert_eq!(RATIO_SAMPLE_FLOOR_TOKENS, 1_024);
}

#[test]
fn the_sample_ratio_is_terminal_over_raw_in_floored_permille() {
    let rows = [
        ("identity", 2_000, 2_000, 1_000),
        ("under one", 4_000, 3_481, 870),
        ("over one", 1_024, 2_048, 2_000),
        ("floors the remainder", 3_000, 1_000, 333),
        ("tiny ratio stays", 100_000, 9, 0),
    ];
    for (case, raw, terminal, permille) in rows {
        let sample = RatioSample::admit(raw, terminal).expect("admitted");

        assert_eq!(sample.permille(), permille, "{case}");
    }
}

#[test]
fn the_model_band_refuses_out_of_band_samples_without_clamping() {
    // (case, raw, terminal, permille the pair keeps, model permille)
    let rows = [
        ("499", 1_000_000, 499_000, 499, None),
        ("500", 1_000_000, 500_000, 500, Some(500)),
        ("2000", 1_000_000, 2_000_000, 2_000, Some(2_000)),
        ("2001", 1_000_000, 2_001_000, 2_001, None),
        ("90 permille image-heavy", 10_000, 900, 90, None),
    ];
    for (case, raw, terminal, pair, model) in rows {
        let sample = RatioSample::admit(raw, terminal).expect("admitted for the pair");

        assert_eq!(sample.permille(), pair, "{case}: pair keeps the sample");
        assert_eq!(sample.model_permille(), model, "{case}: model band");
    }
    assert_eq!(
        (MODEL_RATIO_MIN_PERMILLE, MODEL_RATIO_MAX_PERMILLE),
        (500, 2_000)
    );
}

#[test]
fn the_first_model_sample_seeds_the_average_exactly() {
    assert_eq!(model_average_step(None, 870), 870);
    assert_eq!(model_average_step(None, 1_999), 1_999);
}

#[test]
fn a_later_sample_moves_the_average_by_a_fifth_in_integers() {
    // (case, prior, sample, expected (800*g + 200*r)/1000)
    let rows = [
        ("toward higher", 1_000, 1_500, 1_100),
        ("toward lower", 1_000, 500, 900),
        ("floors", 871, 1_000, 896),
        ("steady", 870, 870, 870),
    ];
    for (case, prior, sample, expected) in rows {
        assert_eq!(model_average_step(Some(prior), sample), expected, "{case}");
        assert_eq!(expected, (800 * prior + 200 * sample) / 1_000, "{case}");
    }
}

#[test]
fn extreme_inputs_neither_panic_nor_wrap() {
    let huge = RatioSample::admit(RATIO_SAMPLE_FLOOR_TOKENS, u64::MAX).expect("admitted");
    assert_eq!(
        u128::from(huge.permille()),
        u128::from(u64::MAX) * 1_000 / 1_024,
        "computed wide instead of wrapping to a small ratio"
    );
    assert_eq!(huge.model_permille(), None);

    let tiny = RatioSample::admit(u64::MAX, 1).expect("admitted");
    assert_eq!(tiny.permille(), 0);

    assert_eq!(model_average_step(Some(u64::MAX), u64::MAX), u64::MAX);
    assert_eq!(
        u128::from(model_average_step(Some(u64::MAX), 0)),
        u128::from(u64::MAX) * 800 / 1_000
    );
}

#[test]
fn applying_a_ratio_scales_the_raw_total_and_saturates() {
    // (case, raw total, permille, opening)
    let rows = [
        ("identity", 10_000, IDENTITY_PERMILLE, 10_000),
        ("under one", 10_000, 870, 8_700),
        ("over one", 10_000, 1_350, 13_500),
        ("saturates", u64::MAX, 2_000, u64::MAX),
        ("saturating ratio", 2_000, u64::MAX, u64::MAX),
        ("empty request stays empty", 0, 870, 0),
    ];
    for (case, raw, permille, opening) in rows {
        assert_eq!(apply_ratio(raw, permille), opening, "{case}");
    }
}

#[test]
fn a_non_empty_request_never_opens_at_zero() {
    // (case, raw total, permille)
    let rows = [
        ("zero ratio", 50_000, 0),
        ("ratio floors to zero", 1, 999),
        ("tiny raw", 3, 90),
    ];
    for (case, raw, permille) in rows {
        assert_eq!(apply_ratio(raw, permille), 1, "{case}");
    }
}
