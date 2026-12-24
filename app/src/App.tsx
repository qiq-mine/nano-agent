import { useCallback, useEffect, useRef, useState } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import {
  NanoAgentClient,
  type AuditEvent,
  type PendingInteraction,
  type SessionSummary,
} from "./sdk";

const client = new NanoAgentClient({
  baseUrl: "/api",
  principal: { id: "operator", kind: "user", display_name: "Operator" },
});

interface SessionItem {
  id: string;
  title: string;
  createdAt: number;
}

interface ToolCall {
  id: string;
  name: string;
  args: string;
}

interface Msg {
  role: string;
  content: string;
  toolCalls: ToolCall[];
  toolCallId?: string;
}

const SESSIONS_KEY = "nano-sessions";
const THEME_KEY = "nano-theme";

function loadSessions(): SessionItem[] {
  try {
    const raw = localStorage.getItem(SESSIONS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter((x): x is SessionItem => !!x && typeof x === "object" && typeof (x as SessionItem).id === "string")
      .map((x) => ({ id: x.id, title: String(x.title ?? "新会话"), createdAt: Number(x.createdAt ?? Date.now()) }));
  } catch {
    return [];
  }
}

function parseMessages(summary: SessionSummary | null): Msg[] {
  if (!summary) return [];
  return (summary.state.messages ?? []).flatMap((rec) => {
    const m = rec.message as Record<string, unknown> | null;
    if (!m || typeof m !== "object") return [];
    const role = String(m.role ?? "");
    if (role === "system") return [];
    const content = typeof m.content === "string" ? m.content : JSON.stringify(m.content ?? "");
    const rawCalls = Array.isArray(m.tool_calls) ? m.tool_calls : [];
    const toolCalls = rawCalls.map((c) => {
      const call = c as Record<string, unknown>;
      return {
        id: String(call.id ?? ""),
        name: String(call.name ?? "tool"),
        args: JSON.stringify(call.arguments ?? {}),
      };
    });
    return [{ role, content, toolCalls, toolCallId: m.tool_call_id ? String(m.tool_call_id) : undefined }];
  });
}

function formatTime(ts: number): string {
  const d = new Date(ts);
  const now = new Date();
  if (d.toDateString() === now.toDateString()) {
    return d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" });
  }
  return d.toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

const Icon = ({ d, size = 18 }: { d: string; size?: number }) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.8"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden
  >
    <path d={d} />
  </svg>
);

const I = {
  logo: "M12 2 3 7l9 5 9-5-9-5z M3 17l9 5 9-5 M3 12l9 5 9-5",
  chat: "M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z",
  assistant: "M12 8V4H8 M4 12h1 M19 12h1 M5 20h14a2 2 0 0 0 2-2V10a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2z M9 14h.01 M15 14h.01",
  discover: "M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20z M15.5 8.5l-2 5-5 2 2-5 5-2z",
  file: "M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z M14 2v6h6 M16 13H8 M16 17H8 M10 9H8",
  settings: "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z",
  search: "M21 21l-4.35-4.35M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16z",
  plus: "M12 5v14M5 12h14",
  menu: "M4 6h16M4 12h16M4 18h16",
  list: "M8 6h13M8 12h13M8 18h13M3.5 6h.01M3.5 12h.01M3.5 18h.01",
  sun: "M12 17a5 5 0 1 0 0-10 5 5 0 0 0 0 10z M12 1v2M12 21v2M4.22 4.22l1.42 1.42M18.36 18.36l1.42 1.42M1 12h2M21 12h2M4.22 19.78l1.42-1.42M18.36 5.64l1.42-1.42",
  moon: "M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z",
  send: "M12 19V5M5 12l7-7 7 7",
  stop: "M6 6h12v12H6z",
  shield: "M12 22s8-3.6 8-10V5l-8-3-8 3v7c0 6.4 8 10 8 10z",
  check: "M20 6 9 17l-5-5",
  x: "M18 6 6 18M6 6l12 12",
  chevron: "m9 6 6 6-6 6",
  wrench: "M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z",
  terminal: "M4 17l6-6-6-6 M12 19h8",
  spark: "M12 3v18 M3 12h18 M5.64 5.64l12.72 12.72 M18.36 5.64L5.64 18.36",
  paperclip: "m21.44 11.05-9.19 9.19a6 6 0 1 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 1 1-2.83-2.83l8.49-8.48",
  folder: "M3 7v10a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V9a2 2 0 0 0-2-2h-7l-2-2H5a2 2 0 0 0-2 2z",
  pen: "M12 20h9 M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z",
  info: "M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20z M12 16v-4 M12 8h.01",
};

const SUGGESTIONS = [
  {
    icon: I.folder,
    title: "列目录看看",
    desc: "查看当前工作区里有哪些文件",
    prompt: "请列出当前目录下的文件。",
  },
  {
    icon: I.pen,
    title: "帮我写文件",
    desc: "创建或修改文件（会先走审批）",
    prompt: "请帮我写一个文件，先告诉我你打算怎么做。",
  },
  {
    icon: I.terminal,
    title: "执行命令",
    desc: "运行一条本地命令并查看结果",
    prompt: "请执行命令 `pwd`，并告诉我结果。",
  },
  {
    icon: I.info,
    title: "介绍一下你自己",
    desc: "了解这个前端和运行时的能力边界",
    prompt: "介绍一下你自己，以及你现在能做什么。",
  },
] as const;

export default function App() {
  const [sessions, setSessions] = useState<SessionItem[]>(() => loadSessions());
  const [activeId, setActiveId] = useState<string | null>(null);
  const [messages, setMessages] = useState<Msg[]>([]);
  const [pending, setPending] = useState<PendingInteraction[]>([]);
  const [audit, setAudit] = useState<AuditEvent[]>([]);
  const [auditOpen, setAuditOpen] = useState(false);
  const [health, setHealth] = useState<boolean | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [theme, setTheme] = useState<"light" | "dark">(() =>
    localStorage.getItem(THEME_KEY) === "dark" ? "dark" : "light",
  );
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [input, setInput] = useState("");
  const [running, setRunning] = useState(false);
  const [deciding, setDeciding] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [notice, setNotice] = useState<string | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const abortRef = useRef<AbortController | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    localStorage.setItem(SESSIONS_KEY, JSON.stringify(sessions));
  }, [sessions]);

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
    localStorage.setItem(THEME_KEY, theme);
  }, [theme]);

  useEffect(() => {
    const check = () => {
      void client
        .health()
        .then(() => setHealth(true))
        .catch(() => setHealth(false));
    };
    check();
    const t = window.setInterval(check, 8000);
    return () => window.clearInterval(t);
  }, []);

  useEffect(() => {
    scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: "smooth" });
  }, [messages.length, pending.length, running]);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "0px";
    const next = Math.min(el.scrollHeight, 180);
    el.style.height = `${Math.max(24, next)}px`;
  }, [input]);

  const refresh = useCallback(async (id: string) => {
    const [s, p] = await Promise.all([client.getSession(id), client.pending(id)]);
    setMessages(parseMessages(s));
    setPending(p.filter((x) => x.status === "pending"));
  }, []);

  useEffect(() => {
    if (!activeId) return;
    void refresh(activeId).catch((e) => setError(e instanceof Error ? e.message : String(e)));
    const t = window.setInterval(() => {
      void client
        .pending(activeId)
        .then((p) => setPending(p.filter((x) => x.status === "pending")))
        .catch(() => undefined);
    }, 3000);
    return () => window.clearInterval(t);
  }, [activeId, refresh]);

  const openSession = async (id: string) => {
    setActiveId(id);
    setSidebarOpen(false);
    setError(null);
    setNotice(null);
    setAuditOpen(false);
    try {
      await refresh(id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const newSession = async (firstText?: string) => {
    const id = `s-${Date.now().toString(36)}`;
    try {
      await client.createSession(id);
      const item: SessionItem = {
        id,
        title: firstText ? firstText.slice(0, 28) : "新会话",
        createdAt: Date.now(),
      };
      setSessions((prev) => [item, ...prev.filter((s) => s.id !== id)]);
      setActiveId(id);
      setMessages([]);
      setPending([]);
      setAudit([]);
      setAuditOpen(false);
      setError(null);
      setNotice(null);
      setSidebarOpen(false);
      return id;
    } catch (e) {
      setError(`创建会话失败：${e instanceof Error ? e.message : String(e)}`);
      return null;
    }
  };

  const send = async (raw?: string) => {
    const text = (raw ?? input).trim();
    if (!text || running) return;
    setInput("");
    setError(null);
    setNotice(null);
    let id = activeId;
    if (!id) id = await newSession(text);
    if (!id) return;
    if (!activeId) setActiveId(id);
    setSessions((prev) =>
      prev.map((s) => (s.id === id && s.title === "新会话" ? { ...s, title: text.slice(0, 28) } : s)),
    );
    setRunning(true);
    const controller = new AbortController();
    abortRef.current = controller;
    try {
      for await (const _env of client.streamMessage(id, text, { signal: controller.signal })) {
        // 流式事件到达时刷新会话快照，保证消息与审批状态及时可见。
        void refresh(id).catch(() => undefined);
      }
    } catch (e) {
      if (!(e instanceof DOMException && e.name === "AbortError")) {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      setRunning(false);
      abortRef.current = null;
      try {
        await refresh(id);
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      }
    }
  };

  const stopRun = () => {
    abortRef.current?.abort();
  };

  const decide = async (p: PendingInteraction, action: "approve" | "reject" | "allow_session") => {
    if (!activeId || p.kind !== "tool_approval") return;
    setError(null);
    setDeciding(p.interaction_id);
    try {
      await client.respond(activeId, {
        interaction_id: p.interaction_id,
        nonce: p.nonce,
        args_hash: p.args_hash,
        action,
      });
      await refresh(activeId);
      if (auditOpen) setAudit(await client.audit(activeId));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setDeciding(null);
    }
  };

  const toggleAudit = async () => {
    const next = !auditOpen;
    setAuditOpen(next);
    if (next && activeId) {
      try {
        setAudit(await client.audit(activeId));
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      }
    }
  };

  const onComposerKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void send();
    }
  };

  const showUnavailable = (label: string) => {
    setNotice(`${label} 当前没有后端功能接入，仅保留入口。`);
  };

  const filteredSessions = sessions.filter((s) => {
    const q = search.trim().toLowerCase();
    if (!q) return true;
    return s.title.toLowerCase().includes(q) || s.id.toLowerCase().includes(q);
  });

  const toolResults = new Map<string, string>();
  for (const m of messages) {
    if (m.role === "tool" && m.toolCallId) toolResults.set(m.toolCallId, m.content);
  }
  const activeTitle = sessions.find((s) => s.id === activeId)?.title ?? "nano-agent";
  const railItems = [
    { key: "chat", icon: I.chat, label: "聊天" },
    { key: "assistant", icon: I.assistant, label: "助手" },
    { key: "discover", icon: I.discover, label: "发现" },
    { key: "files", icon: I.file, label: "文件" },
    { key: "settings", icon: I.settings, label: "设置" },
  ] as const;
  const showEmpty = !activeId && messages.length === 0;

  return (
    <div className="app">
      <aside className="rail" aria-label="主导航">
        <div className="rail-logo" title="nano-agent">
          <Icon d={I.logo} size={20} />
        </div>
        <nav className="rail-nav">
          {railItems.map((item) => (
            <button
              key={item.key}
              type="button"
              className={`rail-btn ${item.key === "chat" ? "active" : ""}`}
              title={item.key === "chat" ? item.label : `${item.label}（暂无后端功能）`}
              onClick={() => {
                if (item.key !== "chat") showUnavailable(item.label);
              }}
            >
              <Icon d={item.icon} size={20} />
            </button>
          ))}
        </nav>
        <div className="rail-bottom">
          <button
            type="button"
            className="rail-btn"
            title={theme === "light" ? "切换到深色" : "切换到浅色"}
            onClick={() => setTheme((t) => (t === "light" ? "dark" : "light"))}
          >
            <Icon d={theme === "light" ? I.moon : I.sun} size={18} />
          </button>
          <div className="rail-avatar" title="Operator">
            O
          </div>
        </div>
      </aside>

      <aside className={`sidebar ${sidebarOpen ? "open" : ""}`}>
        <div className="sidebar-head">
          <div className="search-box">
            <span className="search-icon">
              <Icon d={I.search} size={15} />
            </span>
            <input
              className="search-input"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="搜索会话"
              aria-label="搜索会话"
            />
          </div>
          <button type="button" className="new-chat-btn" onClick={() => void newSession()}>
            <Icon d={I.plus} size={14} /> 新建会话
          </button>
        </div>

        <div className="sidebar-section-label">最近会话</div>
        <div className="session-list">
          {filteredSessions.length === 0 ? (
            <div className="session-empty">
              {sessions.length === 0 ? "还没有会话。点击上方“新建会话”开始。" : "没有匹配的会话。"}
            </div>
          ) : (
            filteredSessions.map((s) => (
              <button
                key={s.id}
                type="button"
                className={`session-item ${s.id === activeId ? "active" : ""}`}
                onClick={() => void openSession(s.id)}
              >
                <div className="session-title">{s.title}</div>
                <div className="session-meta">
                  <span className="mono session-id">{s.id}</span>
                  <span>{formatTime(s.createdAt)}</span>
                </div>
              </button>
            ))
          )}
        </div>

        <div className="sidebar-foot">
          <span className={`status-dot ${health === null ? "checking" : health ? "ok" : "bad"}`} />
          <span className="status-text">
            {health === null ? "检查后端连接中" : health ? "后端已连接" : "后端离线"}
          </span>
          <span className="mono status-addr">/api</span>
        </div>
      </aside>
      {sidebarOpen && <div className="scrim" onClick={() => setSidebarOpen(false)} />}

      <main className="main">
        <header className="topbar">
          <button
            type="button"
            className="icon-btn mobile-menu"
            aria-label="打开会话列表"
            onClick={() => setSidebarOpen(true)}
          >
            <Icon d={I.menu} size={18} />
          </button>
          <div className="topbar-title-wrap">
            <div className="topbar-title">{activeTitle}</div>
            <div className="model-pill" title="当前运行时模型">
              <span className="model-dot" />
              nano-agent
            </div>
          </div>
          <div className="topbar-spacer" />
          {pending.length > 0 && <div className="pending-badge">待审批 {pending.length}</div>}
          <button
            type="button"
            className={`icon-btn ${auditOpen ? "active" : ""}`}
            title="审计记录"
            onClick={() => void toggleAudit()}
            disabled={!activeId}
          >
            <Icon d={I.list} size={18} />
          </button>
        </header>

        <div className="content">
          <div className="messages" ref={scrollRef}>
            {notice && <div className="notice">{notice}</div>}
            {error && <div className="error-banner">{error}</div>}
            {health === false && (
              <div className="error-banner">后端未连接（/api）。请先启动 nano-agent server，再刷新。</div>
            )}

            {showEmpty ? (
              <div className="empty-state">
                <div className="empty-icon">
                  <Icon d={I.logo} size={28} />
                </div>
                <h2 className="empty-title">有什么可以帮你？</h2>
                <p className="empty-desc">
                  我是 nano-agent 本地助手。消息会发送到本地运行时，写操作会进入审批，执行结果以服务端状态为准。
                </p>
                <div className="suggestions" aria-label="建议操作">
                  {SUGGESTIONS.map((s) => (
                    <button
                      key={s.title}
                      type="button"
                      className="suggestion-card"
                      onClick={() => void send(s.prompt)}
                    >
                      <div className="suggestion-icon">
                        <Icon d={s.icon} size={18} />
                      </div>
                      <div className="suggestion-text">
                        <div className="suggestion-title">{s.title}</div>
                        <div className="suggestion-desc">{s.desc}</div>
                      </div>
                    </button>
                  ))}
                </div>
              </div>
            ) : (
              <div className="message-list">
                {messages.map((m, idx) => {
                  if (m.role === "tool") {
                    const matched = messages.some(
                      (x) => x.role !== "tool" && x.toolCalls.some((tc) => tc.id && tc.id === m.toolCallId),
                    );
                    if (matched) return null;
                    return (
                      <div key={`${idx}-t`} className="msg msg-assistant">
                        <div className="assistant-avatar-col">
                          <div className="assistant-avatar">
                            <Icon d={I.spark} size={18} />
                          </div>
                          <div className="assistant-name">nano-agent</div>
                        </div>
                        <div className="assistant-body">
                          <details className="tool-row">
                            <summary>
                              <span className="tool-row-icon">
                                <Icon d={I.terminal} size={14} />
                              </span>
                              <span className="tool-row-name mono">tool</span>
                              <span className="tool-row-args mono">{m.toolCallId ?? ""}</span>
                              <span className="tool-row-status done">
                                <span className="tool-status-dot" />
                                已执行
                              </span>
                            </summary>
                            <div className="tool-row-body">
                              <pre className="tool-code-block mono">{m.content || "(empty)"}</pre>
                            </div>
                          </details>
                        </div>
                      </div>
                    );
                  }
                  if (m.role === "user") {
                    return (
                      <div key={`${idx}-u`} className="msg msg-user">
                        <div className="user-bubble">{m.content}</div>
                      </div>
                    );
                  }
                  return (
                    <div key={`${idx}-a`} className="msg msg-assistant">
                      <div className="assistant-avatar-col">
                        <div className="assistant-avatar">
                          <Icon d={I.spark} size={18} />
                        </div>
                        <div className="assistant-name">nano-agent</div>
                      </div>
                      <div className="assistant-body">
                        {m.content && (
                          <div className="assistant-content markdown-body">
                            <ReactMarkdown
                              remarkPlugins={[remarkGfm]}
                              components={{
                                a: ({ href, children }) => (
                                  <a href={href} target="_blank" rel="noreferrer noopener">
                                    {children}
                                  </a>
                                ),
                              }}
                            >
                              {m.content}
                            </ReactMarkdown>
                          </div>
                        )}
                        {m.toolCalls.length > 0 && (
                          <div className="tool-calls">
                            {m.toolCalls.map((tc) => {
                              const result = tc.id ? toolResults.get(tc.id) : undefined;
                              const executed = result !== undefined;
                              return (
                                <details key={tc.id || tc.name} className="tool-row">
                                  <summary>
                                    <span className="tool-row-icon">
                                      <Icon d={I.wrench} size={14} />
                                    </span>
                                    <span className="tool-row-name mono">{tc.name}</span>
                                    <span className="tool-row-args mono">{tc.args}</span>
                                    <span className={`tool-row-status ${executed ? "done" : ""}`}>
                                      <span className="tool-status-dot" />
                                      {executed ? "已执行" : "运行中"}
                                    </span>
                                  </summary>
                                  <div className="tool-row-body">
                                    <div className="tool-code-label">参数</div>
                                    <pre className="tool-code-block mono">{tc.args}</pre>
                                    {executed && (
                                      <>
                                        <div className="tool-code-label">结果</div>
                                        <pre className="tool-code-block mono">{result || "(empty)"}</pre>
                                      </>
                                    )}
                                  </div>
                                </details>
                              );
                            })}
                          </div>
                        )}
                      </div>
                    </div>
                  );
                })}
                {running && (
                  <div className="msg msg-assistant">
                    <div className="assistant-avatar-col">
                      <div className="assistant-avatar">
                        <Icon d={I.spark} size={18} />
                      </div>
                      <div className="assistant-name">nano-agent</div>
                    </div>
                    <div className="assistant-body">
                      <div className="thinking">
                        <span className="thinking-dots">
                          <span />
                          <span />
                          <span />
                        </span>
                        <span>正在思考…</span>
                      </div>
                    </div>
                  </div>
                )}
              </div>
            )}

            {pending.length > 0 && (
              <div className="pending-panel">
                <div className="panel-title">
                  <Icon d={I.shield} size={15} /> 待处理审批
                </div>
                {pending.map((p) => {
                  if (p.kind !== "tool_approval") {
                    return (
                      <div key={p.interaction_id} className="pending-card">
                        <div className="pending-kind">问题</div>
                        <div className="pending-question">{p.question}</div>
                      </div>
                    );
                  }
                  const payload = p.payload as Record<string, unknown>;
                  const toolName = String(payload.tool_name ?? "tool");
                  const reason = String(payload.reason ?? "");
                  const argsPreview = payload.arguments_preview ?? payload.arguments ?? {};
                  const risk = payload.risk;
                  const effects = payload.effects;
                  const processing = deciding === p.interaction_id;
                  return (
                    <div key={p.interaction_id} className="pending-card">
                      <div className="pending-head">
                        <div className="pending-title">
                          <Icon d={I.shield} size={16} />
                          <span>需要你的批准</span>
                        </div>
                        {risk !== undefined && risk !== null && (
                          <span className="pending-risk">{String(risk)}</span>
                        )}
                      </div>
                      <div className="pending-tool mono">{toolName}</div>
                      {reason && <div className="pending-reason">{reason}</div>}
                      <pre className="pending-args mono">{JSON.stringify(argsPreview, null, 2)}</pre>
                      <div className="pending-meta">
                        {effects !== undefined && effects !== null && (
                          <span>
                            effects:{" "}
                            <span className="mono">
                              {Array.isArray(effects) ? effects.join(", ") : String(effects)}
                            </span>
                          </span>
                        )}
                        {p.args_hash && (
                          <span>
                            args_hash: <span className="mono">{p.args_hash}</span>
                          </span>
                        )}
                      </div>
                      <div className="pending-actions">
                        <button
                          type="button"
                          className="btn primary"
                          disabled={processing}
                          onClick={() => void decide(p, "approve")}
                        >
                          <Icon d={I.check} size={14} /> 批准
                        </button>
                        <button
                          type="button"
                          className="btn"
                          disabled={processing}
                          onClick={() => void decide(p, "allow_session")}
                        >
                          本会话免审
                        </button>
                        <button
                          type="button"
                          className="btn danger"
                          disabled={processing}
                          onClick={() => void decide(p, "reject")}
                        >
                          <Icon d={I.x} size={14} /> 拒绝
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}

            {auditOpen && (
              <div className="audit-panel">
                <div className="panel-title">
                  <Icon d={I.list} size={15} /> 审计记录
                </div>
                {audit.length === 0 ? (
                  <div className="audit-empty">暂无审计事件。</div>
                ) : (
                  <div className="audit-list">
                    {audit.map((evt) => (
                      <div key={evt.event_id} className="audit-item">
                        <div className="audit-main">
                          <span className="mono audit-kind">{evt.kind}</span>
                          {evt.tool_name && <span className="mono audit-tool">{evt.tool_name}</span>}
                          {evt.decision && <span className={`audit-decision ${evt.decision}`}>{evt.decision}</span>}
                        </div>
                        <div className="audit-meta mono">
                          <span>{new Date(evt.ts_ms).toLocaleString("zh-CN")}</span>
                          {evt.args_hash && <span>hash:{evt.args_hash.slice(0, 10)}</span>}
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>

          <div className="composer-wrap">
            <div className="composer">
              <textarea
                ref={textareaRef}
                className="composer-input"
                rows={1}
                placeholder={activeId ? "输入消息，Enter 发送，Shift+Enter 换行…" : "输入消息开始新会话，Enter 发送…"}
                value={input}
                onChange={(e) => setInput(e.target.value)}
                onKeyDown={onComposerKeyDown}
              />
              <div className="composer-bar">
                <div className="composer-tools">
                  <button
                    type="button"
                    className="composer-icon-btn"
                    title="添加附件（暂无后端功能）"
                    aria-label="添加附件"
                    onClick={() => showUnavailable("附件")}
                  >
                    <Icon d={I.paperclip} size={18} />
                  </button>
                  <button
                    type="button"
                    className="composer-icon-btn"
                    title="工具（暂无后端功能）"
                    aria-label="工具"
                    onClick={() => showUnavailable("工具")}
                  >
                    <Icon d={I.wrench} size={18} />
                  </button>
                </div>
                <div className="composer-bar-right">
                  {activeId && <span className="composer-session mono">session: {activeId}</span>}
                  {running ? (
                    <button type="button" className="send-btn stop" onClick={stopRun} title="停止生成" aria-label="停止生成">
                      <Icon d={I.stop} size={14} />
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="send-btn"
                      onClick={() => void send()}
                      disabled={!input.trim()}
                      title="发送"
                      aria-label="发送"
                    >
                      <Icon d={I.send} size={16} />
                    </button>
                  )}
                </div>
              </div>
            </div>
            <div className="composer-note">本地运行时 · 写操作需审批，执行结果以服务端审计为准</div>
          </div>
        </div>
      </main>
    </div>
  );
}
