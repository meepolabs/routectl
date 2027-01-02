pub mod capability_ack_drain;
pub mod chat_completions;
pub mod control;
mod credential_message;
pub mod health;
pub mod ingress_handle;
mod ingress_wire;
mod local_unavailable;
pub mod messages;
pub mod messages_count_tokens;
pub mod models;
pub mod opening_diagnostics;
pub(crate) mod opening_meter;
mod problem_report;
pub mod pure_proxy_admission;
pub mod pure_proxy_metrics;
mod reason_detail;
mod request_finished_log;
mod response_wire;
pub mod responses;
pub mod status;
pub mod stream_evidence_settle;
pub mod usage_capture;

#[cfg(test)]
#[path = "annotation_history_e2e_tests.rs"]
mod annotation_history_e2e_tests;
#[cfg(test)]
#[path = "cached_thinking_after_search_e2e_tests.rs"]
mod cached_thinking_after_search_e2e_tests;
#[cfg(test)]
#[path = "chat_bytes_tests.rs"]
mod chat_bytes_tests;
#[cfg(test)]
#[path = "chat_search_e2e_tests.rs"]
mod chat_search_e2e_tests;
#[cfg(test)]
#[path = "chat_search_reply_e2e_tests.rs"]
mod chat_search_reply_e2e_tests;
#[cfg(test)]
#[path = "chat_search_thinking_e2e_tests.rs"]
mod chat_search_thinking_e2e_tests;
#[cfg(test)]
#[path = "codex_search_e2e_tests.rs"]
mod codex_search_e2e_tests;
#[cfg(test)]
#[path = "codex_search_history_e2e_tests.rs"]
mod codex_search_history_e2e_tests;
#[cfg(test)]
#[path = "converse_citations_e2e_tests.rs"]
mod converse_citations_e2e_tests;
#[cfg(test)]
#[path = "converse_thinking_replay_e2e_tests.rs"]
mod converse_thinking_replay_e2e_tests;
#[cfg(test)]
#[path = "converted_search_e2e_tests.rs"]
mod converted_search_e2e_tests;
#[cfg(test)]
#[path = "default_dialect_next_turn_e2e_tests.rs"]
mod default_dialect_next_turn_e2e_tests;
#[cfg(test)]
#[path = "default_dialect_reasoning_e2e_tests.rs"]
mod default_dialect_reasoning_e2e_tests;
#[cfg(test)]
#[path = "emptied_turn_e2e_tests.rs"]
mod emptied_turn_e2e_tests;
#[cfg(test)]
#[path = "empty_ending_e2e_tests.rs"]
mod empty_ending_e2e_tests;
#[cfg(test)]
#[path = "error_text_log_e2e_tests.rs"]
mod error_text_log_e2e_tests;
#[cfg(test)]
#[path = "freeform_cross_format_tests.rs"]
mod freeform_cross_format_tests;
#[cfg(test)]
#[path = "freeform_reply_e2e_tests.rs"]
mod freeform_reply_e2e_tests;
#[cfg(test)]
#[path = "image_by_file_id_e2e_tests.rs"]
mod image_by_file_id_e2e_tests;
#[cfg(test)]
#[path = "lifting_dialects_e2e_tests.rs"]
mod lifting_dialects_e2e_tests;
#[cfg(test)]
#[path = "one_tool_call_e2e_tests.rs"]
mod one_tool_call_e2e_tests;
#[cfg(test)]
#[path = "parallel_call_history_e2e_tests.rs"]
mod parallel_call_history_e2e_tests;
#[cfg(test)]
#[path = "past_freeform_call_e2e_tests.rs"]
mod past_freeform_call_e2e_tests;
#[cfg(test)]
#[path = "paused_reply_e2e_tests.rs"]
mod paused_reply_e2e_tests;
#[cfg(test)]
#[path = "reasoned_items_e2e_tests.rs"]
mod reasoned_items_e2e_tests;
#[cfg(test)]
#[path = "refusal_reply_e2e_tests.rs"]
mod refusal_reply_e2e_tests;
#[cfg(test)]
#[path = "rejected_reply_log_e2e_tests.rs"]
mod rejected_reply_log_e2e_tests;
#[cfg(test)]
#[path = "reply_block_order_e2e_tests.rs"]
mod reply_block_order_e2e_tests;
#[cfg(test)]
#[path = "reply_block_start_e2e_tests.rs"]
mod reply_block_start_e2e_tests;
#[cfg(test)]
#[path = "reply_call_order_e2e_tests.rs"]
mod reply_call_order_e2e_tests;
#[cfg(test)]
#[path = "reply_citations_e2e_tests.rs"]
mod reply_citations_e2e_tests;
#[cfg(test)]
#[path = "reply_content_e2e_tests.rs"]
mod reply_content_e2e_tests;
#[cfg(test)]
#[path = "reply_ending_e2e_tests.rs"]
mod reply_ending_e2e_tests;
#[cfg(test)]
#[path = "reply_lane_content_e2e_tests.rs"]
mod reply_lane_content_e2e_tests;
#[cfg(test)]
#[path = "reply_message_items_e2e_tests.rs"]
mod reply_message_items_e2e_tests;
#[cfg(test)]
#[path = "reply_reader_parity_e2e_tests.rs"]
mod reply_reader_parity_e2e_tests;
#[cfg(test)]
#[path = "same_format_search_bytes_tests.rs"]
mod same_format_search_bytes_tests;
#[cfg(test)]
#[path = "stream_choices_e2e_tests.rs"]
mod stream_choices_e2e_tests;
#[cfg(test)]
#[path = "stream_tool_identity_slot_tests.rs"]
mod stream_tool_identity_slot_tests;
#[cfg(test)]
#[path = "stream_tool_identity_tests.rs"]
mod stream_tool_identity_tests;
#[cfg(test)]
#[path = "system_turn_placement_e2e_tests.rs"]
mod system_turn_placement_e2e_tests;
#[cfg(test)]
#[path = "text_input_wire_e2e_tests.rs"]
mod text_input_wire_e2e_tests;
#[cfg(test)]
#[path = "thinking_off_e2e_tests.rs"]
mod thinking_off_e2e_tests;
#[cfg(test)]
#[path = "tolerated_reply_log_e2e_tests.rs"]
mod tolerated_reply_log_e2e_tests;
#[cfg(test)]
#[path = "tool_output_list_e2e_tests.rs"]
mod tool_output_list_e2e_tests;
#[cfg(test)]
#[path = "zero_detection_tests.rs"]
mod zero_detection_tests;
