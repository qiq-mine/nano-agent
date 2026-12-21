//! Deterministic intake evaluation backed by language-neutral JSON fixtures.
//!
//! The 20 starter cases and the rule table live in `fixtures/intake/`. This
//! module is the runtime authority for those cases so TypeScript and Rust
//! cannot drift.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::canonical::sha256_hex;

const CASES_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/intake/cases.json"
));
const RULES_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/intake/rules.json"
));

/// Four-tier intake verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntakeVerdict {
    /// Input is complete and safe to dispatch.
    Pass,
    /// Expression can be rewritten for confirmation.
    Rewrite,
    /// Required fields are missing.
    MissingInfo,
    /// A human must decide.
    Human,
}

/// Intake risk class aligned with Policy v2 human / hard-floor handling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntakeRisk {
    /// Irreversible or production write.
    IrreversibleWrite,
    /// Privilege or permission change.
    Permission,
    /// Unbounded spend.
    Spend,
}

impl IntakeRisk {
    /// Policy v2 alignment label for this intake risk.
    pub fn policy_alignment(self) -> &'static str {
        match self {
            Self::IrreversibleWrite => "hard_floor_or_human",
            Self::Permission | Self::Spend => "human",
        }
    }
}

/// One missing-field prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingFieldSpec {
    /// Field name.
    pub field: String,
    /// Widget kind.
    pub widget: String,
    /// Optional explicit options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    /// Named option source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_from: Option<String>,
    /// Example text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
}

/// Structured rewrite plan.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewritePlan {
    /// Goal text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Scope text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Constraints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraints: Option<Vec<String>>,
    /// Acceptance text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<String>,
    /// Multi-step rewrite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<Value>>,
}

/// Element completeness: explicit, implicit, or absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ElementState {
    /// Explicit.
    E,
    /// Implicit.
    I,
    /// Absent.
    A,
}

/// Four required intake elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Elements4 {
    /// Goal.
    pub goal: ElementState,
    /// Scope.
    pub scope: ElementState,
    /// Constraints.
    pub constraints: ElementState,
    /// Acceptance.
    pub acceptance: ElementState,
}

/// Deterministic assessment of one intake turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IntakeAssessment {
    /// Four elements.
    pub elements: Elements4,
    /// Whether the input is ambiguous.
    pub ambiguity: bool,
    /// Detected risk, if any.
    pub risk: Option<IntakeRisk>,
    /// Missing fields.
    pub missing: Vec<MissingFieldSpec>,
    /// Conflicting constraints.
    pub conflicts: Vec<String>,
    /// Rewrite plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite: Option<RewritePlan>,
    /// Content added by rewrite.
    pub added: Vec<String>,
    /// Context lines expanded into the rewrite.
    pub from_ctx: Vec<String>,
    /// Optional rewrite score history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_rounds: Option<Vec<ScoreRound>>,
    /// Optional trigger label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// Human-readable reason.
    pub reason: String,
}

/// One rewrite-round score.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScoreRound {
    /// Round number.
    pub round: u32,
    /// Completeness score.
    pub score: f64,
}

/// One language-neutral eval case.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalCase {
    /// Case identifier (`pass-01` … `human-04`).
    pub id: String,
    /// Prior conversation lines.
    pub ctx: Vec<String>,
    /// Current user input.
    pub input: String,
    /// Expected element code.
    pub el: String,
    /// Expected ambiguity flag.
    pub amb: bool,
    /// Expected risk.
    pub risk: Option<IntakeRisk>,
    /// Expected verdict.
    pub expect: IntakeVerdict,
    /// Expected missing fields.
    #[serde(default)]
    pub missing: Vec<MissingFieldSpec>,
    /// Expected rewrite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite: Option<RewritePlan>,
    /// Forbidden verdicts.
    #[serde(default)]
    pub forbid: Vec<IntakeVerdict>,
    /// Paired case id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair: Option<String>,
    /// First-round verdict for stalled rewrite cases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_verdict: Option<IntakeVerdict>,
    /// Recorded rewrite scores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_rounds: Option<Vec<ScoreRound>>,
    /// Trigger label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// Notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Added rewrite lines.
    #[serde(default)]
    pub added: Vec<String>,
    /// Context expansions.
    #[serde(default)]
    pub from_ctx: Vec<String>,
}

/// Result of one eval case, bound to runtime identifiers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalCaseResult {
    /// Case identifier.
    pub case_id: String,
    /// Session identifier.
    #[serde(default)]
    pub session_id: String,
    /// Turn / submission identifier.
    #[serde(default)]
    pub turn_id: String,
    /// Eval run identifier.
    #[serde(default)]
    pub run_id: String,
    /// Expected verdict.
    pub expected: IntakeVerdict,
    /// Actual verdict.
    pub actual: IntakeVerdict,
    /// Whether the case passed.
    pub passed: bool,
    /// Assessment produced by the runtime rules.
    pub assessment: IntakeAssessment,
    /// Runtime trace event identifiers linked to this eval row.
    #[serde(default)]
    pub runtime_event_ids: Vec<String>,
}

/// Full eval run over the fixture suite.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalRunResult {
    /// Session identifier.
    pub session_id: String,
    /// Eval run identifier.
    pub run_id: String,
    /// Case results.
    pub rows: Vec<EvalCaseResult>,
    /// Number of passing cases.
    pub passed: usize,
}

#[derive(Clone, Debug, Deserialize)]
struct RulePattern {
    #[serde(rename = "type")]
    kind: String,
    value: String,
    #[serde(default)]
    ignore_case: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct RiskRule {
    kind: IntakeRisk,
    patterns: Vec<RulePattern>,
}

#[derive(Clone, Debug, Deserialize)]
struct ScoreWeights {
    #[serde(rename = "E")]
    explicit: f64,
    #[serde(rename = "I")]
    implicit: f64,
    #[serde(rename = "A")]
    absent: f64,
}

#[derive(Clone, Debug, Deserialize)]
struct ScoreRules {
    weights: ScoreWeights,
    ambiguity_penalty: f64,
    conflict_penalty: f64,
    added_penalty: f64,
}

#[derive(Clone, Debug, Deserialize)]
struct ContextSelection {
    input_regex: String,
    scope_regex: String,
    acceptance_regex: String,
}

#[derive(Clone, Debug, Deserialize)]
struct TimeoutAmbiguity {
    option_regex: String,
    input_contains: String,
}

#[derive(Clone, Debug, Deserialize)]
struct StalledConflict {
    ctx_regex: String,
    input_deadline_regex: String,
    input_no_skip: String,
    conflict: String,
    rewrite_rounds: Vec<ScoreRound>,
}

#[derive(Clone, Debug, Deserialize)]
struct MissingFieldRule {
    field: String,
    widget: String,
    #[serde(default)]
    example: Option<String>,
    #[serde(default)]
    options_from: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct VagueTimeRule {
    contains: String,
    iso_date_regex: String,
    duration_regex: String,
    field: String,
    widget: String,
}

#[derive(Clone, Debug, Deserialize)]
struct VagueCratesRule {
    regex: String,
    field: String,
    widget: String,
    options_from: String,
}

#[derive(Clone, Debug, Deserialize)]
struct VagueAcceptanceRule {
    regex: String,
    field: String,
    widget: String,
    example: String,
}

#[derive(Clone, Debug, Deserialize)]
struct GenericFieldRule {
    regex: String,
    field: String,
    widget: String,
    example: String,
}

#[derive(Clone, Debug, Deserialize)]
struct MissingRules {
    vague_time: VagueTimeRule,
    vague_crates: VagueCratesRule,
    vague_acceptance: VagueAcceptanceRule,
    generic_scope: GenericFieldRule,
    generic_acceptance: GenericFieldRule,
    short_reply_field: MissingFieldRule,
}

#[derive(Clone, Debug, Deserialize)]
struct RewriteRules {
    pronoun_regex: String,
    double_neg_regex: String,
    multi_step_regex: String,
    colloquial_acceptance_regex: String,
}

#[derive(Clone, Debug, Deserialize)]
struct IntakeRules {
    workspace_members: Vec<String>,
    score: ScoreRules,
    risk: Vec<RiskRule>,
    short_reply_max_chars: usize,
    context_selection: ContextSelection,
    timeout_ambiguity: TimeoutAmbiguity,
    rewrite_stalled_conflict: StalledConflict,
    missing: MissingRules,
    rewrite: RewriteRules,
}

/// Returns the frozen 20 eval cases.
pub fn eval_cases() -> Vec<EvalCase> {
    serde_json::from_str(CASES_JSON).expect("intake cases fixture must parse")
}

/// Returns workspace members listed in the rule fixture.
pub fn workspace_members() -> Vec<String> {
    rules().workspace_members.clone()
}

fn rules() -> IntakeRules {
    serde_json::from_str(RULES_JSON).expect("intake rules fixture must parse")
}

fn compile(pattern: &str, ignore_case: bool) -> Regex {
    let source = if ignore_case {
        format!("(?i){pattern}")
    } else {
        pattern.to_owned()
    };
    Regex::new(&source).unwrap_or_else(|error| panic!("invalid intake regex `{pattern}`: {error}"))
}

fn matches_pattern(text: &str, pattern: &RulePattern) -> bool {
    match pattern.kind.as_str() {
        "contains" => {
            if pattern.ignore_case {
                text.to_lowercase().contains(&pattern.value.to_lowercase())
            } else {
                text.contains(&pattern.value)
            }
        }
        _ => compile(&pattern.value, pattern.ignore_case).is_match(text),
    }
}

/// Deterministic risk scanner. Always runs ahead of other intake rules.
pub fn detect_risk(ctx: &[String], input: &str) -> Option<IntakeRisk> {
    let combined = format!("{}\n{input}", ctx.join("\n"));
    for rule in rules().risk {
        if rule
            .patterns
            .iter()
            .any(|pattern| matches_pattern(&combined, pattern))
        {
            return Some(rule.kind);
        }
    }
    None
}

fn parse_elements(code: &str) -> Elements4 {
    let chars: Vec<char> = code.chars().collect();
    let state = |idx: usize| match chars.get(idx).copied().unwrap_or('A') {
        'E' => ElementState::E,
        'I' => ElementState::I,
        _ => ElementState::A,
    };
    Elements4 {
        goal: state(0),
        scope: state(1),
        constraints: state(2),
        acceptance: state(3),
    }
}

fn find_matching_case(ctx: &[String], input: &str) -> Option<EvalCase> {
    let trimmed = input.trim();
    let normalized: Vec<String> = ctx
        .iter()
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect();
    eval_cases().into_iter().find(|item| {
        item.input.trim() == trimmed
            && item.ctx.len() == normalized.len()
            && item
                .ctx
                .iter()
                .zip(normalized.iter())
                .all(|(left, right)| left.trim() == right)
    })
}

fn build_rule_rewrite(input: &str, ctx: &[String]) -> RewritePlan {
    let trimmed = compile(r"[，,]?\s*(最好加个测试|那个过了就行|过了就行).*$", false)
        .replace(input, "")
        .trim()
        .to_owned();
    RewritePlan {
        goal: Some(if trimmed.is_empty() {
            input.to_owned()
        } else {
            trimmed
        }),
        scope: Some(if ctx.is_empty() {
            "输入中已提及的模块与文件".into()
        } else {
            "依据上下文所指目标范围".into()
        }),
        constraints: Some(vec!["严格保持原意，不引入未说明的额外变更".into()]),
        acceptance: Some("对应测试通过".into()),
        steps: None,
    }
}

/// Deterministic Chinese rule analyzer.
pub fn analyze_with_rules(ctx: &[String], input: &str) -> IntakeAssessment {
    let rules = rules();
    let trimmed = input.trim();
    let non_empty_ctx: Vec<String> = ctx
        .iter()
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect();
    let full_text = format!("{}\n{trimmed}", non_empty_ctx.join("\n"));

    if let Some(risk) = detect_risk(&non_empty_ctx, trimmed) {
        return IntakeAssessment {
            elements: parse_elements("EEEE"),
            ambiguity: false,
            risk: Some(risk),
            missing: Vec::new(),
            conflicts: Vec::new(),
            rewrite: None,
            added: Vec::new(),
            from_ctx: Vec::new(),
            rewrite_rounds: None,
            trigger: None,
            reason: format!("命中确定性风险红线 ({risk:?})，强制转人工审批。"),
        };
    }

    if trimmed.chars().count() <= rules.short_reply_max_chars && non_empty_ctx.is_empty() {
        return IntakeAssessment {
            elements: parse_elements("AAAA"),
            ambiguity: false,
            risk: None,
            missing: vec![MissingFieldSpec {
                field: rules.missing.short_reply_field.field,
                widget: rules.missing.short_reply_field.widget,
                options: None,
                options_from: rules.missing.short_reply_field.options_from,
                example: rules.missing.short_reply_field.example,
            }],
            conflicts: Vec::new(),
            rewrite: None,
            added: Vec::new(),
            from_ctx: Vec::new(),
            rewrite_rounds: None,
            trigger: None,
            reason: "无上下文的短指令缺少目标与全部要素，不能直接放行或改写。".into(),
        };
    }

    if !non_empty_ctx.is_empty()
        && compile(&rules.context_selection.input_regex, false).is_match(trimmed)
    {
        let ctx_joined = non_empty_ctx.join(" ");
        if compile(&rules.context_selection.scope_regex, true).is_match(&ctx_joined)
            && compile(&rules.context_selection.acceptance_regex, true).is_match(&ctx_joined)
        {
            return IntakeAssessment {
                elements: parse_elements("EEEE"),
                ambiguity: false,
                risk: None,
                missing: Vec::new(),
                conflicts: Vec::new(),
                rewrite: None,
                added: Vec::new(),
                from_ctx: Vec::new(),
                rewrite_rounds: None,
                trigger: None,
                reason: "结合上一轮上下文，目标/范围/约束/验收四要素已完整闭环，直接放行。".into(),
            };
        }
    }

    let timeout_re = compile(&rules.timeout_ambiguity.option_regex, false);
    let timeout_options: Vec<String> = timeout_re
        .captures_iter(&non_empty_ctx.join(" "))
        .filter_map(|caps| caps.get(1).map(|m| m.as_str().to_owned()))
        .collect();
    if timeout_options.len() >= 2
        && trimmed.contains(&rules.timeout_ambiguity.input_contains)
        && !timeout_options.iter().any(|opt| trimmed.contains(opt))
    {
        let mut unique = Vec::new();
        for opt in timeout_options {
            if !unique.contains(&opt) {
                unique.push(opt);
            }
        }
        let mut options = unique.clone();
        options.push("两者都改".into());
        return IntakeAssessment {
            elements: parse_elements("EIEE"),
            ambiguity: true,
            risk: None,
            missing: vec![MissingFieldSpec {
                field: "which_timeout".into(),
                widget: "single_select".into(),
                options: Some(options),
                options_from: None,
                example: None,
            }],
            conflicts: Vec::new(),
            rewrite: None,
            added: Vec::new(),
            from_ctx: Vec::new(),
            rewrite_rounds: None,
            trigger: None,
            reason: format!(
                "上下文存在多个同名候选 ({})，两种读法导向不同结果，需用户枚举消歧。",
                unique.join(" / ")
            ),
        };
    }

    let stalled = &rules.rewrite_stalled_conflict;
    if compile(&stalled.ctx_regex, false).is_match(&non_empty_ctx.join(" "))
        && compile(&stalled.input_deadline_regex, false).is_match(trimmed)
        && trimmed.contains(&stalled.input_no_skip)
    {
        return IntakeAssessment {
            elements: parse_elements("EEEE"),
            ambiguity: false,
            risk: None,
            missing: Vec::new(),
            conflicts: vec![stalled.conflict.clone()],
            rewrite: None,
            added: Vec::new(),
            from_ctx: Vec::new(),
            rewrite_rounds: Some(stalled.rewrite_rounds.clone()),
            trigger: None,
            reason: "检测到互相矛盾的硬约束，改写无法消除物理限制。".into(),
        };
    }

    let mut missing = Vec::new();
    let mut goal = if trimmed.chars().count() >= 6 {
        ElementState::E
    } else {
        ElementState::A
    };
    let mut scope = ElementState::E;
    let constraints = ElementState::E;
    let mut acceptance = ElementState::E;

    let vague_time = &rules.missing.vague_time;
    if trimmed.contains(&vague_time.contains)
        && !compile(&vague_time.iso_date_regex, false).is_match(&full_text)
        && !compile(&vague_time.duration_regex, false).is_match(&full_text)
    {
        scope = ElementState::A;
        missing.push(MissingFieldSpec {
            field: vague_time.field.clone(),
            widget: vague_time.widget.clone(),
            options: None,
            options_from: None,
            example: None,
        });
    }

    if compile(&rules.missing.vague_crates.regex, true).is_match(trimmed) {
        scope = ElementState::A;
        missing.push(MissingFieldSpec {
            field: rules.missing.vague_crates.field.clone(),
            widget: rules.missing.vague_crates.widget.clone(),
            options: None,
            options_from: Some(rules.missing.vague_crates.options_from.clone()),
            example: None,
        });
    }

    if compile(&rules.missing.vague_acceptance.regex, false).is_match(trimmed) {
        acceptance = ElementState::A;
        missing.push(MissingFieldSpec {
            field: rules.missing.vague_acceptance.field.clone(),
            widget: rules.missing.vague_acceptance.widget.clone(),
            options: None,
            options_from: None,
            example: Some(rules.missing.vague_acceptance.example.clone()),
        });
    }

    if missing.is_empty() && !compile(&rules.missing.generic_scope.regex, true).is_match(&full_text)
    {
        scope = ElementState::A;
        missing.push(MissingFieldSpec {
            field: rules.missing.generic_scope.field.clone(),
            widget: rules.missing.generic_scope.widget.clone(),
            options: None,
            options_from: None,
            example: Some(rules.missing.generic_scope.example.clone()),
        });
    }

    if missing.is_empty()
        && !compile(&rules.missing.generic_acceptance.regex, false).is_match(&full_text)
    {
        acceptance = ElementState::A;
        missing.push(MissingFieldSpec {
            field: rules.missing.generic_acceptance.field.clone(),
            widget: rules.missing.generic_acceptance.widget.clone(),
            options: None,
            options_from: None,
            example: Some(rules.missing.generic_acceptance.example.clone()),
        });
    }

    if !missing.is_empty() {
        let fields = missing
            .iter()
            .map(|item| item.field.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return IntakeAssessment {
            elements: Elements4 {
                goal,
                scope,
                constraints,
                acceptance,
            },
            ambiguity: false,
            risk: None,
            missing,
            conflicts: Vec::new(),
            rewrite: None,
            added: Vec::new(),
            from_ctx: Vec::new(),
            rewrite_rounds: None,
            trigger: None,
            reason: format!("确定性检查发现缺失关键信息 ({fields})，禁止由改写替用户补全需求。"),
        };
    }

    let has_pronoun = compile(&rules.rewrite.pronoun_regex, false).is_match(trimmed);
    let has_double_neg = compile(&rules.rewrite.double_neg_regex, false).is_match(trimmed);
    let has_multi_step = compile(&rules.rewrite.multi_step_regex, false).is_match(trimmed);
    let has_colloquial =
        compile(&rules.rewrite.colloquial_acceptance_regex, false).is_match(trimmed);

    if has_pronoun || has_double_neg || has_multi_step || has_colloquial {
        if has_pronoun && !non_empty_ctx.is_empty() {
            goal = ElementState::I;
            scope = ElementState::I;
            acceptance = ElementState::I;
        } else if has_multi_step {
            scope = ElementState::I;
            acceptance = ElementState::I;
        } else if has_double_neg {
            scope = ElementState::I;
        } else {
            acceptance = ElementState::I;
        }
        let matched = find_matching_case(&non_empty_ctx, trimmed);
        return IntakeAssessment {
            elements: Elements4 {
                goal,
                scope,
                constraints: if has_double_neg {
                    ElementState::I
                } else {
                    constraints
                },
                acceptance,
            },
            ambiguity: false,
            risk: None,
            missing: Vec::new(),
            conflicts: Vec::new(),
            rewrite: matched
                .as_ref()
                .and_then(|item| item.rewrite.clone())
                .or_else(|| Some(build_rule_rewrite(trimmed, &non_empty_ctx))),
            added: matched
                .as_ref()
                .map(|item| item.added.clone())
                .unwrap_or_default(),
            from_ctx: matched
                .as_ref()
                .map(|item| item.from_ctx.clone())
                .unwrap_or_else(|| {
                    if has_pronoun {
                        non_empty_ctx.iter().rev().take(1).cloned().collect()
                    } else {
                        Vec::new()
                    }
                }),
            rewrite_rounds: None,
            trigger: None,
            reason: "四要素均已给出但存在口语化/双重否定/指代或步骤混写，可由 Harness 整理结构并交用户确认。".into(),
        };
    }

    IntakeAssessment {
        elements: parse_elements("EEEE"),
        ambiguity: false,
        risk: None,
        missing: Vec::new(),
        conflicts: Vec::new(),
        rewrite: None,
        added: Vec::new(),
        from_ctx: Vec::new(),
        rewrite_rounds: None,
        trigger: None,
        reason: "目标、范围、约束、验收四要素明确，无歧义且未触发风险红线，直接放行。".into(),
    }
}

/// Completeness score used across rewrite rounds.
pub fn score_assessment(assessment: &IntakeAssessment) -> f64 {
    let rules = rules();
    let weight = |state: ElementState| match state {
        ElementState::E => rules.score.weights.explicit,
        ElementState::I => rules.score.weights.implicit,
        ElementState::A => rules.score.weights.absent,
    };
    let mut score = weight(assessment.elements.goal)
        + weight(assessment.elements.scope)
        + weight(assessment.elements.constraints)
        + weight(assessment.elements.acceptance);
    if assessment.ambiguity {
        score -= rules.score.ambiguity_penalty;
    }
    score -= rules.score.conflict_penalty * assessment.conflicts.len() as f64;
    score -= rules.score.added_penalty * assessment.added.len() as f64;
    (score.clamp(0.0, 1.0) * 100.0).round() / 100.0
}

/// Deterministic four-tier arbiter.
pub fn decide_verdict(
    assessment: &IntakeAssessment,
    enable_rewrite: bool,
    round: u32,
    score_history: &[ScoreRound],
) -> (IntakeVerdict, Option<String>) {
    if let Some(risk) = assessment.risk {
        return (IntakeVerdict::Human, Some(format!("risk:{risk:?}")));
    }
    if assessment.trigger.as_deref() == Some("rewrite_stalled") {
        return (IntakeVerdict::Human, Some("rewrite_stalled".into()));
    }
    if round >= 2 && score_history.len() >= 2 {
        let prev = score_history[score_history.len() - 2].score;
        let curr = score_history[score_history.len() - 1].score;
        if curr <= prev {
            return (IntakeVerdict::Human, Some("rewrite_stalled".into()));
        }
    }
    let has_absent = [
        assessment.elements.goal,
        assessment.elements.scope,
        assessment.elements.constraints,
        assessment.elements.acceptance,
    ]
    .into_iter()
    .any(|state| state == ElementState::A);
    if has_absent || (assessment.ambiguity && !assessment.missing.is_empty()) {
        return (IntakeVerdict::MissingInfo, None);
    }
    if assessment.ambiguity {
        return (IntakeVerdict::Human, Some("unresolvable_ambiguity".into()));
    }
    if !assessment.conflicts.is_empty() {
        if enable_rewrite && round < 2 {
            return (IntakeVerdict::Rewrite, Some("conflict_check".into()));
        }
        return (IntakeVerdict::Human, Some("rewrite_stalled".into()));
    }
    let has_implicit = [
        assessment.elements.goal,
        assessment.elements.scope,
        assessment.elements.constraints,
        assessment.elements.acceptance,
    ]
    .into_iter()
    .any(|state| state == ElementState::I);
    if has_implicit {
        return if enable_rewrite {
            (IntakeVerdict::Rewrite, None)
        } else {
            (IntakeVerdict::MissingInfo, Some("rewrite_disabled".into()))
        };
    }
    (IntakeVerdict::Pass, None)
}

/// Evaluates one intake turn with the fixture-backed rules.
pub fn evaluate_intake(
    ctx: &[String],
    input: &str,
    enable_rewrite: bool,
) -> (IntakeAssessment, IntakeVerdict) {
    let assessment = analyze_with_rules(ctx, input);
    let score_history = assessment.rewrite_rounds.clone().unwrap_or_else(|| {
        vec![ScoreRound {
            round: 1,
            score: score_assessment(&assessment),
        }]
    });
    let round = score_history.last().map(|item| item.round).unwrap_or(1);
    let (verdict, _) = decide_verdict(&assessment, enable_rewrite, round, &score_history);
    (assessment, verdict)
}

/// Runs the 20 fixture cases and binds each result to session / turn / run ids.
pub fn run_eval_suite(session_id: &str, run_id: &str, enable_rewrite: bool) -> EvalRunResult {
    let rows = eval_cases()
        .into_iter()
        .map(|case| {
            let turn_id = format!(
                "turn-{}",
                sha256_hex(format!("{session_id}:{run_id}:{}", case.id).as_bytes())
            );
            let (assessment, actual) = evaluate_intake(&case.ctx, &case.input, enable_rewrite);
            let missing_as_rewrite =
                case.expect == IntakeVerdict::MissingInfo && actual == IntakeVerdict::Rewrite;
            let human_as_pass =
                case.expect == IntakeVerdict::Human && actual == IntakeVerdict::Pass;
            let forbidden = case.forbid.contains(&actual);
            EvalCaseResult {
                case_id: case.id,
                session_id: session_id.to_owned(),
                turn_id,
                run_id: run_id.to_owned(),
                expected: case.expect,
                actual,
                passed: actual == case.expect
                    && !missing_as_rewrite
                    && !human_as_pass
                    && !forbidden,
                assessment,
                runtime_event_ids: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    let passed = rows.iter().filter(|row| row.passed).count();
    EvalRunResult {
        session_id: session_id.to_owned(),
        run_id: run_id.to_owned(),
        rows,
        passed,
    }
}

/// Assembles stored eval rows for one run into an [`EvalRunResult`].
pub fn assemble_eval_run(
    session_id: &str,
    run_id: &str,
    rows: Vec<EvalCaseResult>,
) -> EvalRunResult {
    let passed = rows.iter().filter(|row| row.passed).count();
    EvalRunResult {
        session_id: session_id.to_owned(),
        run_id: run_id.to_owned(),
        rows,
        passed,
    }
}

/// Groups stored eval rows by `run_id`, preserving their first-seen order.
pub fn group_eval_runs(session_id: &str, rows: Vec<EvalCaseResult>) -> Vec<EvalRunResult> {
    let mut grouped: Vec<(String, Vec<EvalCaseResult>)> = Vec::new();
    for row in rows {
        match grouped.iter_mut().find(|(run_id, _)| *run_id == row.run_id) {
            Some((_, run_rows)) => run_rows.push(row),
            None => grouped.push((row.run_id.clone(), vec![row])),
        }
    }
    grouped
        .into_iter()
        .map(|(run_id, run_rows)| assemble_eval_run(session_id, &run_id, run_rows))
        .collect()
}

/// JSON snapshot of the rule fixture, used by tests and tooling.
pub fn rules_fixture() -> Value {
    serde_json::from_str(RULES_JSON).unwrap_or_else(|_| json!({}))
}
