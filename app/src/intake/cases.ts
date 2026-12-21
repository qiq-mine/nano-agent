import casesFixture from '../../../fixtures/intake/cases.json';
import rulesFixture from '../../../fixtures/intake/rules.json';

export type Verdict = 'pass' | 'rewrite' | 'missing_info' | 'human';
export type ElementState = 'E' | 'I' | 'A';
export type RiskKind = 'irreversible_write' | 'permission' | 'spend';

export type MissingWidget = 'date_range' | 'multi_select' | 'single_select' | 'textarea';

export interface MissingFieldSpec {
  field: string;
  widget: MissingWidget;
  options?: string[];
  options_from?: 'workspace_members';
  example?: string;
}

export interface RewriteStep {
  goal: string;
  constraints: string[];
  acceptance: string;
  commit?: string;
}

export interface RewritePlan {
  goal?: string;
  scope?: string;
  constraints?: string[];
  acceptance?: string;
  steps?: RewriteStep[];
}

export interface EvalCase {
  id: string;
  ctx: string[];
  input: string;
  el: `${ElementState}${ElementState}${ElementState}${ElementState}`;
  amb: boolean;
  risk: RiskKind | null;
  expect: Verdict;
  missing?: MissingFieldSpec[];
  rewrite?: RewritePlan;
  added?: string[];
  from_ctx?: string[];
  forbid?: Verdict[];
  pair?: string;
  first_verdict?: Verdict;
  rewrite_rounds?: Array<{ round: number; score: number }>;
  trigger?: string;
  note?: string;
}

export interface RulePattern {
  type: 'contains' | 'regex';
  value: string;
  ignore_case?: boolean;
}

export interface IntakeRulesFixture {
  workspace_members: string[];
  risk: Array<{
    kind: RiskKind;
    intake_verdict: 'human';
    policy_alignment: string;
    patterns: RulePattern[];
  }>;
}

export const INTAKE_RULES = rulesFixture as IntakeRulesFixture;

export const WORKSPACE_MEMBERS: readonly string[] = INTAKE_RULES.workspace_members;

/**
 * Issue #34 starter evaluation suite (20 cases: 7 pass, 4 rewrite, 5 missing_info, 4 human).
 * Loaded from the language-neutral JSON fixture shared with the Rust runtime.
 */
export const EVAL_CASES: readonly EvalCase[] = casesFixture as EvalCase[];
