// A canary's lossy repair whose re-dispatch meets an expired credential: the
// refresh re-sends the same repaired body, so only that re-send's outcome
// settles the repair's record.
// An `include!`d FRAGMENT of `field_canary_settlement_tests.rs`.

/// One scripted upstream answer, by call index.
#[derive(Clone, Copy, Debug)]
enum AuthReply {
    /// The refused-value rejection naming the canaried row.
    RefusedValue,
    /// An expired-token 401, which the walk answers with one refresh.
    Expired,
    /// A 503 the walk may retry on the same target.
    Unavailable,
    Serve,
}

/// A seat answering each call from a script and each refresh with
/// `refresh_ok`, counting refreshes.
struct AuthScriptSeat {
    script: &'static [AuthReply],
    refresh_ok: bool,
    refreshes: AtomicUsize,
    observed: Arc<Observed>,
}

impl AuthScriptSeat {
    fn answer(&self, req: &ChatRequest) -> Result<()> {
        let call = self.observed.calls();
        self.observed.record(req);
        match self.script.get(call).copied().unwrap_or(AuthReply::Serve) {
            AuthReply::RefusedValue => Err(refused_value_rejection()),
            AuthReply::Expired => Err(Error::upstream("auth-script-mock", 401, "token expired")),
            AuthReply::Unavailable => Err(Error::upstream(
                "auth-script-mock",
                503,
                r#"{"error":{"type":"api_error","message":"unavailable"}}"#,
            )),
            AuthReply::Serve => Ok(()),
        }
    }
}

#[async_trait::async_trait]
impl Provider for AuthScriptSeat {
    fn id(&self) -> &'static str {
        "auth-script-mock"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("auth-script-mock", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.answer(&req).map(|()| success_response())
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.answer(&req).map(|()| {
            stream::iter(vec![Ok(content_chunk())]).boxed() as BoxStream<'static, Result<ChatChunk>>
        })
    }
    async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        if self.refresh_ok {
            Ok(routectl_core::AuthRecovery::Renewed)
        } else {
            Err(Error::upstream(
                "auth-script-mock",
                500,
                "token endpoint down",
            ))
        }
    }
}

fn install_auth_script_seats(
    scripts: &[&'static [AuthReply]],
    refresh_ok: bool,
) -> (Router, Vec<Arc<AuthScriptSeat>>) {
    let mut router = Router::new(Arc::new(chain_config(scripts.len())));
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    let mut seats = Vec::with_capacity(scripts.len());
    for (idx, &script) in scripts.iter().enumerate() {
        let seat = Arc::new(AuthScriptSeat {
            script,
            refresh_ok,
            refreshes: AtomicUsize::new(0),
            observed: Arc::new(Observed::default()),
        });
        seats.push(Arc::clone(&seat));
        models.insert(
            format!("m{idx}"),
            Arc::new(ResolvedModel::new(
                format!("m{idx}"),
                format!("p{idx}"),
                seat as Arc<dyn Provider>,
                format!("wire-{idx}"),
            )),
        );
    }
    router.install_resolved_models(models);
    (
        router.with_capability_writes_assumed_durable_for_tests(),
        seats,
    )
}

/// How the canary seat answers after its lossy repair, and what the repair's
/// record must then report.
struct AuthRefreshRow {
    name: &'static str,
    /// The canary seat's script; call 0 is the canary, call 1 the lossy retry.
    canary_seat: &'static [AuthReply],
    /// The next seat in the chain, when the walk may reach one.
    fallback_seat: Option<&'static [AuthReply]>,
    refresh_ok: bool,
    /// Per canary-seat call, whether it carried the canaried field.
    carried: &'static [bool],
    refreshes: usize,
    /// Calls on the canary seat that must re-send the lossy retry's body.
    resends_of_repair: &'static [usize],
    fallback_calls: usize,
    served: bool,
    repair_succeeded: bool,
}

/// A canary restores the field, the upstream refuses its VALUE, and the
/// canary's lossy repair re-dispatches without it. When that re-dispatch
/// draws an expired-credential 401, the refresh re-sends the SAME repaired
/// body, so a served re-send is the repair's own success. Any other outcome
/// of the repair's dispatch (a failed refresh, a re-send that fails again
/// before a later attempt serves, a walk to another seat) leaves the record
/// unsucceeded. In every row the canary stays inconclusive, the verdict
/// stays resident, nothing is learned or cleared, and exactly one repair is
/// charged.
///
/// Mutation check: clear the lossy record when a failure is classified,
/// before auth recovery runs -> red on `refresh then served` only (the record
/// reports false and the succeeded counter 0); never clear it -> red on
/// `refresh, then a 503, then served`.
#[tokio::test]
async fn a_lossy_repair_settles_on_its_own_body_across_an_auth_refresh() {
    use AuthReply::{Expired, RefusedValue, Serve, Unavailable};
    for row in [
        AuthRefreshRow {
            name: "served directly",
            canary_seat: &[RefusedValue, Serve],
            fallback_seat: None,
            refresh_ok: true,
            carried: &[true, false],
            refreshes: 0,
            resends_of_repair: &[],
            fallback_calls: 0,
            served: true,
            repair_succeeded: true,
        },
        AuthRefreshRow {
            name: "refresh then served",
            canary_seat: &[RefusedValue, Expired, Serve],
            fallback_seat: None,
            refresh_ok: true,
            carried: &[true, false, false],
            refreshes: 1,
            resends_of_repair: &[2],
            fallback_calls: 0,
            served: true,
            repair_succeeded: true,
        },
        AuthRefreshRow {
            name: "refresh fails",
            canary_seat: &[RefusedValue, Expired],
            fallback_seat: None,
            refresh_ok: false,
            carried: &[true, false],
            refreshes: 1,
            resends_of_repair: &[],
            fallback_calls: 0,
            served: false,
            repair_succeeded: false,
        },
        AuthRefreshRow {
            name: "refresh, then a 503, then served",
            canary_seat: &[RefusedValue, Expired, Unavailable, Serve],
            fallback_seat: None,
            refresh_ok: true,
            carried: &[true, false, false, false],
            refreshes: 1,
            resends_of_repair: &[2, 3],
            fallback_calls: 0,
            served: true,
            repair_succeeded: false,
        },
        AuthRefreshRow {
            name: "refresh, a second 401, then the next seat serves",
            canary_seat: &[RefusedValue, Expired, Expired],
            fallback_seat: Some(&[Serve]),
            refresh_ok: true,
            carried: &[true, false, false],
            refreshes: 1,
            resends_of_repair: &[2],
            fallback_calls: 1,
            served: true,
            repair_succeeded: false,
        },
    ] {
        assert_auth_refresh_row(&row).await;
    }
}

async fn assert_auth_refresh_row(row: &AuthRefreshRow) {
    let name = row.name;
    let mut scripts = vec![row.canary_seat];
    scripts.extend(row.fallback_seat);
    let (router, seats) = install_auth_script_seats(&scripts, row.refresh_ok);
    plant_eligible_with_canary_due(&router, "m0");
    if row.fallback_seat.is_some() {
        plant_verdict(&router, "m1");
    }

    let dispatched = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;

    assert_eq!(
        dispatched.result.is_ok(),
        row.served,
        "{name}: {:?}",
        dispatched.result.as_ref().err(),
    );
    let canary_seat = &seats[0];
    assert_eq!(
        canary_seat.observed.carried_per_attempt(),
        row.carried,
        "{name}: premise: the canary carried the field and every later call did not",
    );
    assert_eq!(
        canary_seat.refreshes.load(Ordering::SeqCst),
        row.refreshes,
        "{name}: auth refreshes",
    );
    let bodies: Vec<serde_json::Value> = canary_seat
        .observed
        .dispatched
        .lock()
        .iter()
        .map(|req| serde_json::to_value(req).expect("a request serializes"))
        .collect();
    assert_ne!(
        bodies[0], bodies[1],
        "{name}: premise: the lossy retry is not the canary's body",
    );
    for &call in row.resends_of_repair {
        assert_eq!(
            bodies[call], bodies[1],
            "{name}: call {call} re-sends the lossy retry's body",
        );
    }
    if let Some(fallback) = seats.get(1) {
        assert_eq!(
            fallback.observed.calls(),
            row.fallback_calls,
            "{name}: calls on the next seat",
        );
    }

    let records: Vec<_> = dispatched
        .meta
        .field_repairs
        .iter()
        .map(|r| {
            (
                r.action,
                r.state_key.as_str(),
                r.repair_succeeded,
                r.learned,
            )
        })
        .collect();
    assert_eq!(
        records,
        vec![(
            super::field_repair::FIELD_ACTION_LOSSY_DROP_REPAIR,
            "m0",
            row.repair_succeeded,
            false,
        )],
        "{name}: the canary's lossy repair reports its own dispatch's outcome",
    );
    let counters = router.field_repair_counters();
    assert_eq!(counters.repair_attempted, 1, "{name}");
    assert_eq!(counters.repair_lossy, 1, "{name}");
    assert_eq!(
        counters.repair_succeeded,
        u64::from(row.repair_succeeded),
        "{name}"
    );
    assert_eq!(counters.verdicts_learned, 0, "{name}");

    assert!(
        dispatched.meta.learned_capabilities.is_empty(),
        "{name}: a refused value confirms nothing",
    );
    assert!(
        dispatched.meta.cleared_capabilities.is_empty(),
        "{name}: and clears nothing",
    );
    assert!(
        router
            .field_verdicts()
            .is_negative_acting(&verdict_key("m0"), Instant::now()),
        "{name}: the canary seat's verdict stays resident and acting",
    );
    let snap = canary_snapshot(&router, "m0").expect("resident");
    assert_eq!(
        snap.last_outcome,
        Some(CanaryOutcome::Inconclusive),
        "{name}: the canary settled inconclusive",
    );
    assert!(!snap.canary_claimed, "{name}: and released its slot");
}
