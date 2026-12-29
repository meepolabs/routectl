//! The edit one repair step makes and how that step settles: [`FieldEdit`]
//! resolves a row's transform against the rejection that named it, and a
//! [`RepairStep`] reports its WARN action and commits its verdict once the
//! plan proves it.

use std::time::Instant;

use routectl_core::ChatRequest;
use routectl_core::wire_check::EditKind;

use crate::field_verdict_value::VerdictValue;

use super::super::super::rejection_parser::{
    NamedRejection, RejectionKind, RejectionValue, TemperatureBound,
};
use super::super::{
    FIELD_ACTION_CEILING_FILL_REPAIR, FIELD_ACTION_CEILING_REPAIR, FIELD_ACTION_DROP_REPAIR,
    FIELD_ACTION_LOSSY_DROP_REPAIR, FIELD_ACTION_REWRITE_HIGHER_REPAIR,
    FIELD_ACTION_REWRITE_REPAIR, FieldSurface, FieldTransform, effort,
};
use super::{RepairStep, SettledStep};

/// The concrete edit one repair makes: a row's transform resolved against the
/// rejection that named it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::router::field_repair) enum FieldEdit {
    Drop,
    /// The "none" of a client that turned reasoning off, left out because the
    /// setting itself is refused. Learned as a value of its row, since a
    /// refusal naming levels gives that row another one.
    LeaveOut,
    Rewrite(&'static str),
    Ceiling(u32),
    /// A token limit or thinking budget raised to the lowest one the upstream
    /// accepts. Serves the request at hand and teaches nothing.
    Raise(u32),
    /// A temperature moved to the nearest one the upstream accepts. Serves the
    /// request at hand and teaches nothing.
    MoveTemperature(TemperatureBound),
}

impl FieldEdit {
    /// The edit `transform` makes for `named`, or `None` when it makes none:
    /// a rewrite whose rejection named no shape, a ceiling whose rejection
    /// named no limit, a raise whose rejection named no minimum, and a ranked rewrite whose rejection listed no level
    /// to replace the refused one with (a refused field included, unless what
    /// was sent there is "none", which is then left out). `sent` is
    /// the rank bitmask of the effort levels the request already sent, none
    /// of which a ranked rewrite picks again. A refused temperature range
    /// makes none here: its edit depends on the value the request sent.
    pub(in crate::router::field_repair) fn for_rejection(
        transform: FieldTransform,
        named: &NamedRejection,
        sent: u8,
    ) -> Option<Self> {
        match (transform, named.value) {
            (_, Some(RejectionValue::Temperature(_))) => None,
            (FieldTransform::Drop, _) => Some(Self::Drop),
            (FieldTransform::Rewrite { .. }, Some(RejectionValue::Shape(value))) => {
                Some(Self::Rewrite(value))
            }
            (FieldTransform::Ceiling, Some(RejectionValue::Ceiling(ceiling))) => {
                Some(Self::Ceiling(ceiling))
            }
            (
                FieldTransform::Ceiling | FieldTransform::Raise,
                Some(RejectionValue::Minimum(minimum)),
            ) => Some(Self::Raise(minimum)),
            (FieldTransform::RankedRewrite { .. }, None)
                if effort::is_off_row(named.row)
                    && named.kind == RejectionKind::UnsupportedField =>
            {
                Some(Self::LeaveOut)
            }
            (FieldTransform::RankedRewrite { .. }, Some(RejectionValue::Levels(listed))) => {
                effort::ranked_edit_value(named.row, listed, sent).map(Self::Rewrite)
            }
            (
                FieldTransform::Raise,
                Some(
                    RejectionValue::Shape(_)
                    | RejectionValue::Ceiling(_)
                    | RejectionValue::Levels(_),
                )
                | None,
            )
            | (
                FieldTransform::Rewrite { .. },
                Some(
                    RejectionValue::Ceiling(_)
                    | RejectionValue::Minimum(_)
                    | RejectionValue::Levels(_),
                )
                | None,
            )
            | (
                FieldTransform::Ceiling,
                Some(RejectionValue::Shape(_) | RejectionValue::Levels(_)) | None,
            )
            | (
                FieldTransform::RankedRewrite { .. },
                Some(
                    RejectionValue::Shape(_)
                    | RejectionValue::Ceiling(_)
                    | RejectionValue::Minimum(_),
                )
                | None,
            ) => None,
        }
    }

    pub(super) fn apply_to(self, surface: FieldSurface, req: &mut ChatRequest) -> bool {
        match self {
            Self::Drop | Self::LeaveOut => surface.drop_from(req),
            Self::Rewrite(value) => surface.rewrite_in(req, value),
            Self::Ceiling(ceiling) => surface.clamp_to(req, ceiling),
            Self::Raise(minimum) => surface.raise_to(req, minimum),
            Self::MoveTemperature(bound) => surface.move_temperature_to(req, bound.value()),
        }
    }

    pub(in crate::router::field_repair) const fn declared_kind(self) -> EditKind {
        match self {
            Self::Drop | Self::LeaveOut => EditKind::Remove,
            Self::Rewrite(_) | Self::Ceiling(_) | Self::Raise(_) | Self::MoveTemperature(_) => {
                EditKind::Rewrite
            }
        }
    }

    /// The value the request sends for the field after this edit, in the form a
    /// verdict holds one: none for a drop and for a temperature, which no
    /// verdict holds.
    pub(super) const fn sent_value(self) -> Option<VerdictValue> {
        match self {
            Self::Drop | Self::LeaveOut | Self::MoveTemperature(_) => None,
            Self::Rewrite(value) => Some(VerdictValue::Shape(value)),
            Self::Ceiling(limit) | Self::Raise(limit) => Some(VerdictValue::Ceiling(limit)),
        }
    }

    /// The value a verdict committed for this edit applies: none for a drop
    /// and a moved temperature, and none for a raise, whose value is no upper
    /// limit. A "none" left out is a value of its own.
    pub(super) const fn verdict_value(self) -> Option<VerdictValue> {
        match self {
            Self::Raise(_) | Self::MoveTemperature(_) => None,
            Self::LeaveOut => Some(VerdictValue::Shape(effort::LEFT_OUT)),
            Self::Drop | Self::Rewrite(_) | Self::Ceiling(_) => self.sent_value(),
        }
    }
}

impl RepairStep<'_> {
    /// The value this repair wrote that a verdict may hold, or `None` for a
    /// drop, a raise and a moved temperature.
    pub(super) const fn written_value(&self) -> Option<VerdictValue> {
        self.edit.verdict_value()
    }

    /// The ranked pick this repair made, or `None` for any other repair.
    pub(super) fn ranked_pick(&self) -> Option<effort::RankedPick> {
        match self.edit {
            FieldEdit::Rewrite(value) => effort::ranked_pick(&self.row, value),
            FieldEdit::Drop
            | FieldEdit::LeaveOut
            | FieldEdit::Ceiling(_)
            | FieldEdit::Raise(_)
            | FieldEdit::MoveTemperature(_) => None,
        }
    }

    /// The closed-set WARN action token for this repair.
    pub(super) fn repair_action(&self) -> &'static str {
        let higher = self
            .ranked_pick()
            .is_some_and(|pick| pick.direction == effort::PickDirection::Higher);
        match self.edit {
            FieldEdit::Rewrite(_) if higher => FIELD_ACTION_REWRITE_HIGHER_REPAIR,
            FieldEdit::Raise(_) => FIELD_ACTION_REWRITE_HIGHER_REPAIR,
            FieldEdit::Rewrite(_) | FieldEdit::MoveTemperature(_) => FIELD_ACTION_REWRITE_REPAIR,
            FieldEdit::Ceiling(_) if self.fill_clamped => FIELD_ACTION_CEILING_FILL_REPAIR,
            FieldEdit::Ceiling(_) => FIELD_ACTION_CEILING_REPAIR,
            FieldEdit::Drop if self.kind == RejectionKind::InvalidValue || self.loses_choice => {
                FIELD_ACTION_LOSSY_DROP_REPAIR
            }
            FieldEdit::Drop | FieldEdit::LeaveOut => FIELD_ACTION_DROP_REPAIR,
        }
    }

    /// Whether this repair may commit a verdict once its retry succeeds or
    /// the upstream moves on to another field. A rewrite or a lowered limit
    /// needs the `value` it would teach, and a moved temperature teaches
    /// nothing.
    pub(super) fn repair_teaches(&self, value: Option<VerdictValue>) -> bool {
        self.mintable
            && match self.edit {
                FieldEdit::Drop => self.kind == RejectionKind::UnsupportedField,
                FieldEdit::MoveTemperature(_) => false,
                FieldEdit::LeaveOut
                | FieldEdit::Rewrite(_)
                | FieldEdit::Ceiling(_)
                | FieldEdit::Raise(_) => value.is_some(),
            }
    }

    /// Persist this step's verdict with `value`, or release its guard when
    /// the repair teaches nothing or the plan cannot settle. `value` is the
    /// value proven for the field, `None` when there is none to learn.
    ///
    /// Only when the rejection refused the FIELD, the repair rewrote it to
    /// the one accepted value the rejection named or to a level its list
    /// named, or it lowered a token limit to the ceiling the rejection named.
    /// A refused value repaired by a DROP
    /// says the lane accepts the field, so a verdict dropping it would strip
    /// every valid value from every later request on the lane.
    pub(super) fn commit(
        self,
        value: Option<VerdictValue>,
        request_features: &[String],
        now: Instant,
    ) -> SettledStep {
        let learned = if self.repair_teaches(value) {
            self.guard.and_then(|guard| {
                guard.commit(
                    self.tier,
                    value,
                    self.reject_status,
                    request_features.to_vec(),
                    now,
                )
            })
        } else {
            None
        };
        SettledStep {
            handle: self.handle,
            learned,
        }
    }
}
