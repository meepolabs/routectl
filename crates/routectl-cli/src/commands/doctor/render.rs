//! Human-text rendering of the doctor report.

use std::path::Path;

use routectl_core::log_safe::render_operator_text;
use routectl_router::{DoctorReport, Finding, Status};

use crate::commands::doctor_panels::render_capability_matrix_panel_for;

use super::daemon_attention;
use super::daemon_model_access;
use super::sections::{POOLS_SECTION, STORE_FINDING, reports_learning_off};
use super::{AttentionRead, ModelAccessRead, SECTIONS};

/// The report alone, with no attention block.
#[cfg(test)]
pub(super) fn render_human(report: &DoctorReport) -> Vec<String> {
    render_with_block(report, Vec::new(), None)
}

/// The report with the daemon's needs-attention block above the checks: the
/// served list, or the one line naming why none could be read. The
/// `summary:` line stays last. `logins_file`, a credentials file that cannot be
/// read, is shown here alone: no finding holds a path.
pub(super) fn render_human_with_attention(
    report: &DoctorReport,
    attention: &AttentionRead,
    model_access: &ModelAccessRead,
    logins_file: Option<&Path>,
) -> Vec<String> {
    let mut block = match attention {
        Ok(served) => daemon_attention::render(served),
        Err(failure) => vec![daemon_attention::render_unavailable(failure)],
    };
    block.extend(match model_access {
        Ok(served) => daemon_model_access::render(served),
        Err(failure) => vec![daemon_model_access::render_unavailable(
            failure,
            attention.as_ref().err(),
        )],
    });
    render_with_block(report, block, logins_file)
}

fn render_with_block(
    report: &DoctorReport,
    block: Vec<String>,
    logins_file: Option<&Path>,
) -> Vec<String> {
    let mut out = vec!["routectl doctor".to_string(), String::new()];
    if !block.is_empty() {
        out.extend(block);
        out.push(String::new());
    }
    for (key, _) in SECTIONS {
        let section_findings: Vec<&Finding> = report
            .findings
            .iter()
            .filter(|f| f.section == *key)
            .collect();
        render_section(key, &section_findings, logins_file, &mut out);
        out.push(String::new());
    }
    if let Some(panel) = &report.panels.capability_matrix {
        let is_learning_off = reports_learning_off(&report.findings);
        for line in render_capability_matrix_panel_for(panel, is_learning_off).lines() {
            out.push(line.to_string());
        }
        out.push(String::new());
    }
    out.push(render_summary(&report.findings));
    out
}

fn render_section(
    key: &str,
    findings: &[&Finding],
    logins_file: Option<&Path>,
    out: &mut Vec<String>,
) {
    out.push(format!("[{}]", section_title(key)));
    if findings.is_empty() {
        return;
    }
    for f in findings {
        out.push(format!(
            "  {} {}: {}",
            status_label(f.status),
            f.name,
            f.detail
        ));
        if let Some(rem) = &f.remediation {
            out.push(format!("       fix: {rem}"));
        }
        if let Some(file) = logins_file.filter(|_| f.name == STORE_FINDING) {
            out.push(file_line(file));
        }
    }
}

/// The longest path Linux opens.
const MAX_PATH_BYTES: usize = 4096;

fn file_line(file: &Path) -> String {
    let shown = file.display().to_string();
    if shown.len() > MAX_PATH_BYTES {
        return format!("       file: <{}-byte name withheld>", shown.len());
    }
    format!("       file: {}", render_operator_text(&shown))
}

fn render_summary(findings: &[Finding]) -> String {
    let mut pass = 0;
    let mut warn = 0;
    let mut fail = 0;
    for f in findings {
        match f.status {
            Status::Pass => pass += 1,
            Status::Warn => warn += 1,
            Status::Fail => fail += 1,
        }
    }
    format!("summary: PASS {pass}  WARN {warn}  FAIL {fail}")
}

fn section_title(key: &str) -> &'static str {
    match key {
        "inventory" => "Provider activation",
        "version" => "Config schema version",
        "config" => "Config validation",
        "auth" => "OAuth credentials",
        POOLS_SECTION => "OAuth seat pools",
        "seats" => "OAuth seats",
        "secrets" => "Managed secrets",
        "probe" => "Provider reachability",
        "capability" => "Capability",
        "pricing" => "Cost pricing",
        "knobs" => "Model knobs",
        "tuning" => "Resolved tuning",
        _ => "Other",
    }
}

const fn status_label(status: Status) -> &'static str {
    match status {
        Status::Pass => "PASS",
        Status::Warn => "WARN",
        Status::Fail => "FAIL",
    }
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
