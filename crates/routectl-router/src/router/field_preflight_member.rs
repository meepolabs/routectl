// Learned drops of `payload_extras` settings, on any lane, and of a client's
// carried members, on a fidelity lane: a `field:` verdict no closed-table row
// names, minted by the reactive generic arm, applied before dispatch on the
// lane that learned it. `include!`d into field_preflight.rs; the types and
// imports it uses live there, so do not add `use` lines here.

/// One such member the request sends whose verdict acts on the target's
/// lane: its index-free dotted path and the identity that verdict is keyed on.
struct MemberVerdict {
    path: String,
    key: FieldVerdictKey,
}

/// The request without one member, the wire pointer the removal is declared
/// under, and what the authorization rests on.
struct MemberEdit {
    adopted: ChatRequest,
    pointer: String,
    authorization: PreflightAuthorization,
}

impl Router {
    /// The members `req` sends whose learned drop acts on `target`'s lane, in
    /// path order: the config's settings, and the client's carried members.
    ///
    /// The client's only on a fidelity lane: a carried member reaches the wire
    /// only where the client's dialect is the egress's, which is the only lane
    /// its verdict can have been learned on. Neither's is a chosen region
    /// ([`is_chosen_region`](super::field_repair::is_chosen_region)). A member whose verdict is absent or not acting
    /// produces no decision, so a request's other unknowns add no records.
    fn acting_member_verdicts(
        &self,
        req: &ChatRequest,
        target: &DispatchTarget,
        lane: Option<&AttributableLane<'_>>,
    ) -> Vec<MemberVerdict> {
        let (Some(provider_kind), Some(lane), Some(learned_lane)) = (
            self.preflight_lane_admits(target),
            lane,
            target.learned_lane.as_ref(),
        ) else {
            return Vec::new();
        };
        let table = self
            .field_repair_table()
            .for_lane(lane.provider_kind, Some(lane.egress));
        let generation = self.registry_generation();
        let now = Instant::now();
        let mut paths: std::collections::BTreeSet<String> =
            config_value::dotted_paths(req).into_iter().collect();
        if let Some(wire) = fidelity_dialect(target, req) {
            paths.extend(super::field_repair::carried_member_paths(req, wire));
        }
        paths
            .into_iter()
            .filter(|path| {
                let keys: Vec<&str> = path.split('.').collect();
                !super::field_repair::is_chosen_region(req, &keys)
            })
            .filter_map(|path| {
                let key = FieldVerdictKey::new(learned_lane, &path, provider_kind)?;
                if table.names_row(key.capability_key()).is_some() {
                    return None;
                }
                self.field_verdicts()
                    .is_negative_acting_in_generation(&key, generation, now)
                    .then_some(MemberVerdict { path, key })
            })
            .collect()
    }

    /// Every gate one member drop must clear, and the request without the
    /// member. Reads only. `Err(reason)` is the refusal the member reports.
    fn decide_member(
        &self,
        planned: &ChatRequest,
        target: &DispatchTarget,
        member: &MemberVerdict,
    ) -> Result<MemberEdit, &'static str> {
        let provider_kind = self
            .preflight_lane_admits(target)
            .ok_or(FIELD_PREFLIGHT_UNSUPPORTED_LANE)?;
        let authorization = self.preflight_authorization_for(GateInputs {
            target,
            key: &member.key,
            provider_kind,
            class: TransformClass::Envelope,
            generation: self.registry_generation(),
            now: Instant::now(),
        })?;
        let (adopted, pointer) = super::field_repair::without_carried_member(
            planned,
            &member.path,
            fidelity_dialect(target, planned),
        )
        .ok_or(FIELD_PREFLIGHT_AMBIGUOUS_MUTATION)?;
        Ok(MemberEdit {
            adopted,
            pointer,
            authorization,
        })
    }

    /// Decide one learned member drop and, when every envelope gate clears,
    /// remove the member from every carrier at its exact position on `planned`.
    ///
    /// Never a canary: the canary's repaired retry drops a closed-table surface
    /// and has no member to restore, so a member verdict re-verifies through
    /// decay alone.
    fn plan_one_member<'a>(
        &'a self,
        planned: &mut ChatRequest,
        client: &ChatRequest,
        target: &DispatchTarget,
        member: MemberVerdict,
    ) -> RowDecision<'a> {
        let member_path = sanitize_for_log(&member.path);
        let refuse = |reason| {
            let mut record = unchanged_record(
                target,
                Some(super::field_repair::FIELD_PATH_CARRIED_MEMBER),
                Some(TransformClass::Envelope),
                reason,
            );
            record.member_path = Some(member_path.clone());
            RowDecision {
                record,
                canary: None,
                accounting: None,
            }
        };
        let MemberEdit {
            adopted,
            pointer,
            authorization,
        } = match self.decide_member(planned, target, &member) {
            Ok(decision) => decision,
            Err(reason) => return refuse(reason),
        };
        let Some(accounting) = self
            .field_verdicts()
            .canaries()
            .begin_modified_request(&member.key, authorization.incarnation)
        else {
            return refuse(FIELD_PREFLIGHT_NOT_ELIGIBLE);
        };
        let keys: Vec<&str> = member.path.split('.').collect();
        let config =
            config_value::sets(planned, &keys).then(|| ConfigSetting::at(target, client, &keys));
        let loses_choice = super::field_repair::member_drop_loses_choice(
            super::field_repair::states_client_choice(planned, config_value::asks_one_call(client)),
            &adopted,
        );
        *planned = adopted;
        if fidelity_dialect(target, planned).is_some() {
            super::edit_declare::declare(planned, EditSite::Preflight, pointer, EditKind::Remove);
        }
        self.metrics.incr_field_preflight_action();
        if loses_choice {
            self.metrics.incr_field_preflight_lossy_drop();
        }
        let mut record = unchanged_record(
            target,
            Some(super::field_repair::FIELD_PATH_CARRIED_MEMBER),
            Some(TransformClass::Envelope),
            if loses_choice {
                FIELD_PREFLIGHT_ACTION_LOSSY_DROP
            } else {
                FIELD_PREFLIGHT_ACTION_DROP
            },
        );
        record.acted = true;
        record.config = config;
        record.authorization = Some(authorization_record(authorization));
        record.member_path = Some(member_path);
        RowDecision {
            record,
            canary: None,
            accounting: Some(accounting),
        }
    }
}
