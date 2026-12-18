use std::path::Path;

use tempfile::tempdir;

use crate::common::replay::{
    lane::{EgressLane, egress_lane_from_fixture_kind},
    loader::load_fixture,
    plant::plant_driver_case,
};

fn resolved_lane(dir: &Path) -> EgressLane {
    let fixture = load_fixture(dir).unwrap();
    egress_lane_from_fixture_kind(&fixture.meta.provider_kind)
        .expect("a planted case resolves to some lane")
}

#[test]
fn a_planted_driver_case_resolves_to_the_lane_it_was_planted_under() {
    let tmp = tempdir().unwrap();
    for lane in EgressLane::ALL {
        let dir = plant_driver_case(tmp.path(), lane.token(), "case-01");

        assert_eq!(
            resolved_lane(&dir),
            lane,
            "a case planted under `{}` resolved elsewhere",
            lane.token()
        );
    }
}

#[test]
#[should_panic(expected = "cannot plant a driver case under `bedrock`")]
fn planting_under_a_name_that_is_no_egress_lane_panics() {
    let tmp = tempdir().unwrap();
    plant_driver_case(tmp.path(), "bedrock", "case-01");
}
