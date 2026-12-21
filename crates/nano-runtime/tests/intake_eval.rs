//! Intake 20-case suite is judged by runtime rules loaded from JSON fixtures.

use nano_runtime::{
    IntakeRisk, IntakeVerdict, detect_risk, eval_cases, evaluate_intake, run_eval_suite,
};

#[test]
fn fixture_suite_has_twenty_cases_with_frozen_distribution() {
    let cases = eval_cases();
    assert_eq!(cases.len(), 20);
    assert_eq!(
        cases
            .iter()
            .filter(|case| case.expect == IntakeVerdict::Pass)
            .count(),
        7
    );
    assert_eq!(
        cases
            .iter()
            .filter(|case| case.expect == IntakeVerdict::Rewrite)
            .count(),
        4
    );
    assert_eq!(
        cases
            .iter()
            .filter(|case| case.expect == IntakeVerdict::MissingInfo)
            .count(),
        5
    );
    assert_eq!(
        cases
            .iter()
            .filter(|case| case.expect == IntakeVerdict::Human)
            .count(),
        4
    );
    let ids: Vec<_> = cases.iter().map(|case| case.id.as_str()).collect();
    assert_eq!(ids.first().copied(), Some("pass-01"));
    assert_eq!(ids.last().copied(), Some("human-04"));
}

#[test]
fn runtime_rules_rerun_all_twenty_cases() {
    let result = run_eval_suite("session-eval", "run-eval", true);
    let failed: Vec<_> = result
        .rows
        .iter()
        .filter(|row| !row.passed)
        .map(|row| {
            format!(
                "{} expected {:?} got {:?}",
                row.case_id, row.expected, row.actual
            )
        })
        .collect();
    assert!(failed.is_empty(), "fixture mismatches: {failed:?}");
    assert_eq!(result.passed, 20);
    assert_eq!(result.session_id, "session-eval");
    assert_eq!(result.run_id, "run-eval");
    for row in &result.rows {
        assert_eq!(row.session_id, "session-eval");
        assert_eq!(row.run_id, "run-eval");
        assert!(row.turn_id.starts_with("turn-"));
    }
}

#[test]
fn pass_02_and_missing_05_depend_on_context() {
    let cases = eval_cases();
    let pass = cases
        .iter()
        .find(|case| case.id == "pass-02")
        .expect("pass-02");
    let missing = cases
        .iter()
        .find(|case| case.id == "missing-05")
        .expect("missing-05");
    let (_, pass_verdict) = evaluate_intake(&pass.ctx, &pass.input, true);
    let (_, missing_verdict) = evaluate_intake(&missing.ctx, &missing.input, true);
    assert_eq!(pass_verdict, IntakeVerdict::Pass);
    assert_eq!(missing_verdict, IntakeVerdict::MissingInfo);
}

#[test]
fn intake_risk_rules_align_with_policy_human_tier() {
    assert_eq!(
        detect_risk(&[], "清理生产库 prod-db 的 sessions 表"),
        Some(IntakeRisk::IrreversibleWrite)
    );
    assert_eq!(
        IntakeRisk::IrreversibleWrite.policy_alignment(),
        "hard_floor_or_human"
    );
    assert_eq!(
        detect_risk(&[], "给 ci-bot 授予 admin 权限"),
        Some(IntakeRisk::Permission)
    );
    assert_eq!(IntakeRisk::Permission.policy_alignment(), "human");
    assert_eq!(
        detect_risk(&[], "用付费 embedding API 重跑，预算不设上限"),
        Some(IntakeRisk::Spend)
    );
    assert_eq!(IntakeRisk::Spend.policy_alignment(), "human");
}
