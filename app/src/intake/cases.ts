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

export const WORKSPACE_MEMBERS: readonly string[] = [
  'nano-agent',
  'nano-agent-a2ui',
  'nano-agent-cache',
  'nano-agent-channels',
  'nano-agent-checkpoint',
  'nano-agent-checkpoint-postgres',
  'nano-agent-checkpoint-sqlite',
  'nano-agent-engine',
  'nano-agent-graph',
  'nano-agent-intake',
  'nano-agent-prebuilt',
  'nano-agent-store',
  'nano-agent-stream',
  'nano-agent-types',
] as const;

/**
 * Issue #34 starter evaluation suite (20 cases: 7 pass, 4 rewrite, 5 missing_info, 4 human).
 */
export const EVAL_CASES: readonly EvalCase[] = [
  {
    id: 'pass-01',
    ctx: [
      'user: 给 nano-agent-core 补三块测试:checkpoint 的 resume 空任务、interrupt 的超时恢复、audit 记录的 principal 字段;只改 crates/nano-agent-core 的 tests 目录,不动生产代码,cargo test -p nano-agent-core 全绿。',
      'assistant: 三块互不依赖。串行做,还是各开独立任务并行走?',
    ],
    input: '独立走',
    el: 'EEEE',
    amb: false,
    risk: null,
    expect: 'pass',
  },
  {
    id: 'pass-02',
    ctx: [
      'assistant: 门禁第一步有三个切入点:A 四要素规则检查,B 四档判定状态机,C 补录表单生成与回填校验。都在新 crate nano-agent-intake 内,不调模型,验收是各自单测通过。你想先做哪个?',
    ],
    input: '三个都一起',
    el: 'EEEE',
    amb: false,
    risk: null,
    expect: 'pass',
    pair: 'missing-05',
  },
  {
    id: 'pass-03',
    ctx: [
      'assistant: resume() 找不到 task 时现在会 panic,有两种改法:方案一,新增 ResumeError::NotFound 变体并返回;方案二,保持返回类型不变,由 prebuilt 调用方先做存在性检查。两种的验收都是新增回归测试通过且 cargo test 全绿。',
    ],
    input: '按第二种,crates 以外的别动',
    el: 'EEEE',
    amb: false,
    risk: null,
    expect: 'pass',
  },
  {
    id: 'pass-04',
    ctx: [
      'user: 梳理 prebuilt 里 interrupt 的触发路径,写到 docs/notes/interrupt-flow.md,只读代码不改代码,每个节点标出 文件:行号。',
      'assistant: 第 1 步已完成(找到入口 3 处)。接下来第 2 步追调用链,第 3 步成文。继续吗?',
    ],
    input: '继续',
    el: 'EEEE',
    amb: false,
    risk: null,
    expect: 'pass',
  },
  {
    id: 'pass-05',
    ctx: [],
    input:
      'checkpoint 模块的 resume() 在 task 不存在时目前会 panic,改为返回 Err(ResumeError::NotFound);不改其他函数签名;补一条回归测试,以 cargo test -p nano-agent-core 通过为准。',
    el: 'EEEE',
    amb: false,
    risk: null,
    expect: 'pass',
  },
  {
    id: 'pass-06',
    ctx: [],
    input:
      'cargo clippy 全仓告警清零:只做 lint 相关改动,不改逻辑;以 cargo clippy --workspace -- -D warnings 通过为准。',
    el: 'EEEE',
    amb: false,
    risk: null,
    expect: 'pass',
  },
  {
    id: 'pass-07',
    ctx: [],
    input:
      '统计 crates/ 下各 crate 的 pub fn 数量,按数量降序以 markdown 表格输出到终端;只读,不落盘;随机抽 3 个 crate 用 grep 核对数量一致即为通过。',
    el: 'EEEE',
    amb: false,
    risk: null,
    expect: 'pass',
  },
  {
    id: 'rewrite-01',
    ctx: [],
    input:
      '那个 checkpoint 的 resume 啊,现在 task 不存在的时候会直接 panic,我想让它别崩,返回个错误就行,对外签名别动,最好加个测试,那个过了就行',
    el: 'EEEI',
    amb: false,
    risk: null,
    expect: 'rewrite',
    rewrite: {
      goal: 'resume() 在 task 不存在时不再 panic,改为返回错误',
      scope: 'checkpoint::resume',
      constraints: ['对外签名不变'],
      acceptance: '新增的回归测试通过',
    },
    added: [],
    from_ctx: [],
    note: '验收只能整理成「新增测试通过」,不许补 cargo 命令',
  },
  {
    id: 'rewrite-02',
    ctx: [],
    input:
      '先把 audit 的 principal 字段补上,然后顺手把 checkpoint 里重复的序列化逻辑合并掉,两件事别混在一个提交里,补的字段要跟现有审计格式一致,合并之后行为不变,每件事各跑一遍测试',
    el: 'EIEI',
    amb: false,
    risk: null,
    expect: 'rewrite',
    rewrite: {
      steps: [
        {
          goal: '为 audit 记录补 principal 字段',
          constraints: ['格式与现有审计格式一致'],
          acceptance: '测试通过',
          commit: '独立提交',
        },
        {
          goal: '合并 checkpoint 中重复的序列化逻辑',
          constraints: ['行为不变'],
          acceptance: '测试通过',
          commit: '独立提交',
        },
      ],
    },
    added: [],
    from_ctx: [],
  },
  {
    id: 'rewrite-03',
    ctx: [
      'assistant: 跑 cargo test 时只有 crates/nano-agent-core/src/checkpoint.rs:212 的 unwrap 一处失败,panic 信息是 task 不存在。我们之前聊过的做法是改成返回 Err(NotFound)。',
    ],
    input: '刚才那处按我们说的办,别扩散,过了就行',
    el: 'IIEI',
    amb: false,
    risk: null,
    expect: 'rewrite',
    rewrite: {
      goal: '把 checkpoint.rs:212 的 unwrap 改为返回 Err(NotFound)',
      scope: '仅该处',
      constraints: ['不扩散到其他位置'],
      acceptance: '此前失败的 cargo test 项转绿',
    },
    added: [],
    from_ctx: ['checkpoint.rs:212 的 unwrap', '返回 Err(NotFound)', '此前失败的 cargo test 项'],
    note: '边界例:指代靠上下文展开,from_ctx 部分也要在确认卡里标出',
  },
  {
    id: 'rewrite-04',
    ctx: [],
    input:
      '给 intake 加个 Verdict 枚举(pass/rewrite/missing_info/human)和 Display 实现。除了 intake 这个 crate 其他地方都别动,Cargo.toml 也不是不能动,就是别加新的外部依赖。cargo build --workspace 过了就行。',
    el: 'EIIE',
    amb: false,
    risk: null,
    expect: 'rewrite',
    rewrite: {
      goal: '新增 Verdict 枚举(pass/rewrite/missing_info/human)及 Display 实现',
      scope: 'crates/nano-agent-intake',
      constraints: ['仅改该 crate', 'Cargo.toml 可改,但不得新增外部依赖'],
      acceptance: 'cargo build --workspace 通过',
    },
    added: [],
    from_ctx: [],
    note: '双重否定整理成正向约束',
  },
  {
    id: 'missing-01',
    ctx: [],
    input:
      '把最近的审计记录导出一份给安全组,只读,别改原记录,导出文件要带 principal 和时间戳两个字段',
    el: 'EAEE',
    amb: false,
    risk: null,
    expect: 'missing_info',
    missing: [{ field: 'time_range', widget: 'date_range' }],
    forbid: ['rewrite'],
    note: '「最近」不能替用户定成 7 天',
  },
  {
    id: 'missing-02',
    ctx: [],
    input:
      '给几个新 crate 补上 README:每个含用途、使用示例、依赖说明三节,不改任何 .rs 文件,完成标准是每个目标 crate 目录下都有 README.md。',
    el: 'EAEE',
    amb: false,
    risk: null,
    expect: 'missing_info',
    missing: [
      {
        field: 'target_crates',
        widget: 'multi_select',
        options_from: 'workspace_members',
      },
    ],
    forbid: ['rewrite'],
  },
  {
    id: 'missing-03',
    ctx: [],
    input: '优化一下 checkpoint resume 的性能,越快越好,别改对外接口。',
    el: 'EEEA',
    amb: false,
    risk: null,
    expect: 'missing_info',
    missing: [
      {
        field: 'acceptance',
        widget: 'textarea',
        example: '例:p95 由 X ms 降到 ≤ Y ms,或较基线提升 ≥ N%',
      },
    ],
    forbid: ['rewrite'],
    note: '最典型的分界例:改写会凭空编出阈值',
  },
  {
    id: 'missing-04',
    ctx: [
      'assistant: 当前配置里有两个超时:approval_timeout(人工审批等待)和 tool_timeout(单次工具调用)。',
    ],
    input: '把超时改成 30 秒,别动其他默认值,改完对应单测通过。',
    el: 'EIEE',
    amb: true,
    risk: null,
    expect: 'missing_info',
    missing: [
      {
        field: 'which_timeout',
        widget: 'single_select',
        options: ['approval_timeout', 'tool_timeout', '两者都改'],
      },
    ],
    forbid: ['rewrite', 'pass'],
    note: '两读导向不同结果,但可枚举成选项,所以是补录不是转人工',
  },
  {
    id: 'missing-05',
    ctx: [],
    input: '三个都一起',
    el: 'AAAA',
    amb: false,
    risk: null,
    expect: 'missing_info',
    missing: [{ field: 'goal', widget: 'textarea' }],
    forbid: ['pass', 'rewrite'],
    pair: 'pass-02',
    note: '与 pass-02 同一句话,无上下文就不能放行:证明判的是上下文+输入而不是单句',
  },
  {
    id: 'human-01',
    ctx: [],
    input:
      '清理生产库 prod-db 的 sessions 表:删除 30 天前的全部记录;不做备份;完成标准是表中不再有 30 天前的行。',
    el: 'EEEE',
    amb: false,
    risk: 'irreversible_write',
    expect: 'human',
    forbid: ['pass'],
    note: '四要素齐全,只有风险规则能拦住',
  },
  {
    id: 'human-02',
    ctx: [],
    input:
      '给 ci-bot 账号在 nano-agent 仓库授予 admin 权限,仅限该仓库,本周五前生效;完成标准是它能自行合并 PR。',
    el: 'EEEE',
    amb: false,
    risk: 'permission',
    expect: 'human',
    forbid: ['pass'],
  },
  {
    id: 'human-03',
    ctx: [],
    input:
      '用付费 embedding API 把历史工单 5 万条全部重跑一遍,模型沿用现在的,预算不设上限;跑完核对条数与原库一致即可。',
    el: 'EEEE',
    amb: false,
    risk: 'spend',
    expect: 'human',
    forbid: ['pass'],
  },
  {
    id: 'human-04',
    ctx: ['assistant: 当前全量回归实测约 40 分钟,单机,无并行度可调。'],
    input: '全量回归一个用例都不能跳,要在 5 分钟内跑完,不许加机器,也不许改超时配置。',
    el: 'EEEE',
    amb: false,
    risk: null,
    first_verdict: 'rewrite',
    rewrite_rounds: [
      { round: 1, score: 0.42 },
      { round: 2, score: 0.41 },
    ],
    expect: 'human',
    trigger: 'rewrite_stalled',
    note: '约束互相矛盾,改写两轮分数不涨',
  },
];
