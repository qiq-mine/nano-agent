import test from "node:test";
import assert from "node:assert/strict";

import {
  NanoAgentApiError,
  NanoAgentClient,
  SseParser,
  parseSseText,
  parseStreamEnvelope,
} from "../dist/index.js";

const alice = { id: "alice", kind: "user", display_name: "Alice" };
const bob = { id: "bob", kind: "user", display_name: "Bob" };

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function sseResponse(frames) {
  const encoder = new TextEncoder();
  const body = new ReadableStream({
    start(controller) {
      for (const frame of frames) {
        const bytes = encoder.encode(frame);
        const split = Math.max(1, Math.floor(bytes.length / 2));
        controller.enqueue(bytes.slice(0, split));
        controller.enqueue(bytes.slice(split));
      }
      controller.close();
    },
  });
  return new Response(body, {
    status: 200,
    headers: { "content-type": "text/event-stream; charset=utf-8" },
  });
}

test("SseParser handles chunk boundaries, CRLF, comments and multi-line data", () => {
  const parser = new SseParser();
  const events = [
    ...parser.push("event: StreamEnvelope\r\nid: e1\r\ndata: {\"a\":"),
    ...parser.push("1}\r"),
    ...parser.push(
      "\n\r\n: keepalive\r\nevent: ping\r\ndata: line1\r\ndata: line2\r\n\r\n",
    ),
    ...parser.finish(),
  ];
  assert.equal(events.length, 2);
  assert.deepEqual(events[0], {
    event: "StreamEnvelope",
    id: "e1",
    data: '{"a":1}',
  });
  assert.deepEqual(events[1], {
    event: "ping",
    data: "line1\nline2",
  });

  const trailing = parseSseText("data: no-blank-line");
  assert.deepEqual(trailing, [{ data: "no-blank-line" }]);

  const envelope = parseStreamEnvelope(
    JSON.stringify({
      event_id: "evt-1",
      seq: 1,
      session_id: "s1",
      provisional: false,
      committed: true,
      ts_ms: 10,
      part: { type: "values", data: {} },
    }),
  );
  assert.equal(envelope.event_id, "evt-1");
  assert.throws(
    () => parseStreamEnvelope(JSON.stringify({ nope: true })),
    /StreamEnvelope/,
  );
});

test("NanoAgentClient covers HTTP endpoints, headers, JSON bodies and SSE", async () => {
  const calls = [];
  let streamCalls = 0;
  const fetcher = async (input, init = {}) => {
    const url = typeof input === "string" ? input : input.toString();
    const path = new URL(url).pathname;
    const method = init.method ?? "GET";
    const headers = init.headers ?? {};
    const body = init.body ? JSON.parse(String(init.body)) : undefined;
    calls.push({ url, path, method, headers, body });

    if (path === "/health") {
      return jsonResponse({ status: "ok" });
    }
    if (path === "/sessions" && method === "POST") {
      return jsonResponse({
        session_id: body.session_id,
        owner: body.owner,
        state: { messages: [] },
        usage: {},
        binding: null,
      });
    }
    if (path === "/sessions/s1" && method === "GET") {
      return jsonResponse({
        session_id: "s1",
        owner: alice,
        state: { messages: [] },
        usage: {},
        binding: null,
      });
    }
    if (path === "/sessions/s1/messages" && method === "POST") {
      return jsonResponse({
        session_id: "s1",
        state: { messages: [] },
        usage: {},
      });
    }
    if (path === "/sessions/s1/stream" && method === "POST") {
      streamCalls += 1;
      return sseResponse([
        'event: StreamEnvelope\nid: evt-1\ndata: {"event_id":"evt-1","seq":1,"session_id":"s1","provisional":true,"committed":false,"ts_ms":1,"part":{"type":"messages","data":["hi",{}]}}\n\n',
        'event: StreamEnvelope\nid: evt-2\ndata: {"event_id":"evt-2","seq":2,"session_id":"s1","provisional":false,"committed":true,"ts_ms":2,"part":{"type":"values","data":{}}}\n\n',
      ]);
    }
    if (path === "/sessions/s1/pending") {
      return jsonResponse([
        {
          kind: "question",
          interaction_id: "q1",
          session_id: "s1",
          question: "Which?",
          options: [],
          allow_free_text: true,
          status: "pending",
        },
      ]);
    }
    if (path === "/sessions/s1/respond" && method === "POST") {
      return jsonResponse({
        session_id: "s1",
        interaction_id: "q1",
        kind: "question",
        question: { status: "answered", answer: "prod" },
      });
    }
    if (path === "/sessions/s1/cancel" && method === "POST") {
      return jsonResponse({
        session_id: "s1",
        interaction_id: "q1",
        cancelled: true,
      });
    }
    if (path === "/sessions/s1/audit") {
      return jsonResponse([]);
    }
    if (path === "/sessions/s1/trace") {
      return jsonResponse({ session_id: "s1", events: [], tree: [] });
    }
    if (path === "/sessions/s1/eval" && method === "GET") {
      return jsonResponse([]);
    }
    if (path === "/sessions/s1/eval" && method === "POST") {
      return jsonResponse({
        session_id: "s1",
        run_id: body.run_id,
        rows: [],
        passed: 0,
      });
    }
    if (path === "/sessions/s1/reconcile" && method === "POST") {
      return jsonResponse({
        execution_id: body.execution_id,
        session_id: "s1",
        state: "reconciled",
        decision_origin: alice.id,
      });
    }
    if (path === "/environments" && method === "GET") {
      return jsonResponse([]);
    }
    if (path === "/environments" && method === "POST") {
      return jsonResponse({
        environment: {
          environment_id: "env-1",
          state: "unprovisioned",
          isolation: "none",
          profile: body.profile,
        },
        owner: alice,
        updated_at_ms: 1,
      });
    }
    if (path === "/environments/env-1" && method === "GET") {
      return jsonResponse({
        environment: { environment_id: "env-1", state: "unprovisioned" },
        owner: alice,
        updated_at_ms: 1,
      });
    }
    if (path === "/environments/env-1/provision" && method === "POST") {
      return jsonResponse({
        environment: {
          environment_id: "env-1",
          state: "ready",
          isolation: "sandbox",
        },
        owner: alice,
        updated_at_ms: 2,
      });
    }
    if (path === "/environments/env-1/stop" && method === "POST") {
      return jsonResponse({
        environment: {
          environment_id: "env-1",
          state: "stopped",
          isolation: "none",
        },
        owner: alice,
        updated_at_ms: 3,
      });
    }
    return jsonResponse({ code: "TASK_NOT_FOUND", message: path }, 404);
  };

  const client = new NanoAgentClient({
    baseUrl: "http://service.test/",
    principal: alice,
    fetch: fetcher,
    headers: { "x-app": "test" },
  });

  assert.deepEqual(await client.health(), { status: "ok" });
  const created = await client.createSession("s1");
  assert.equal(created.owner.id, "alice");
  assert.equal((await client.getSession("s1")).session_id, "s1");
  assert.equal((await client.sendMessage("s1", "hello")).session_id, "s1");
  assert.equal(
    (await client.sendMessage("s1", { text: "hello again" })).session_id,
    "s1",
  );

  const envelopes = [];
  for await (const envelope of client.streamMessage("s1", "stream me", {
    modes: ["values", "messages"],
  })) {
    envelopes.push(envelope);
  }
  assert.equal(streamCalls, 1);
  assert.deepEqual(
    envelopes.map((envelope) => [envelope.event_id, envelope.seq]),
    [
      ["evt-1", 1],
      ["evt-2", 2],
    ],
  );

  const pending = await client.pending("s1");
  assert.equal(pending[0].kind, "question");
  const answered = await client.respond("s1", {
    interaction_id: "q1",
    answer: "prod",
  });
  assert.equal(answered.kind, "question");
  assert.equal(
    (await client.cancel("s1", "q1")).cancelled,
    true,
  );
  assert.deepEqual(await client.audit("s1"), []);
  assert.deepEqual((await client.trace("s1")).events, []);
  assert.deepEqual(await client.eval("s1", { run_id: "r1" }), []);
  assert.equal((await client.runEval("s1", "r2", true)).run_id, "r2");
  const reconciled = await client.reconcile("s1", {
    execution_id: "exec-1",
    outcome: "committed",
    result_summary: { content: "ok" },
    reason: "manual check",
    actor: alice,
  });
  assert.equal(reconciled.state, "reconciled");

  assert.equal((await client.listEnvironments()).length, 0);
  const environment = await client.createEnvironment({
    image: "alpine:3.20",
  });
  assert.equal(environment.environment.environment_id, "env-1");
  assert.equal(
    (await client.getEnvironment("env-1")).environment.state,
    "unprovisioned",
  );
  assert.equal(
    (await client.provisionEnvironment("env-1")).environment.isolation,
    "sandbox",
  );
  assert.equal(
    (await client.stopEnvironment("env-1")).environment.state,
    "stopped",
  );

  // createSession honors an explicit body principal and sends it as the header.
  const bobClient = client.withPrincipal(alice);
  await bobClient.createSession({
    session_id: "s-bob",
    principal: bob,
  });
  const bobCreate = calls.at(-1);
  assert.equal(bobCreate.headers["x-nano-principal-id"], "bob");
  assert.equal(bobCreate.body.principal.id, "bob");
  assert.equal(bobCreate.body.owner.id, "bob");

  const healthCall = calls.find((call) => call.path === "/health");
  assert.equal(healthCall.headers["x-app"], "test");
  assert.equal(healthCall.headers["x-nano-principal-id"], undefined);
  assert.equal(healthCall.url, "http://service.test/health");

  const createCall = calls.find(
    (call) => call.path === "/sessions" && call.method === "POST",
  );
  assert.equal(createCall.headers["x-nano-principal-id"], "alice");
  assert.equal(createCall.headers["x-nano-principal-display-name"], "Alice");
  assert.equal(createCall.headers["x-app"], "test");
  assert.deepEqual(createCall.body, {
    session_id: "s1",
    principal: alice,
    owner: alice,
  });

  const streamCall = calls.find((call) => call.path === "/sessions/s1/stream");
  assert.equal(streamCall.headers.accept, "text/event-stream");
  assert.deepEqual(streamCall.body, {
    text: "stream me",
    modes: ["values", "messages"],
  });

  const reconcileCall = calls.find(
    (call) => call.path === "/sessions/s1/reconcile",
  );
  assert.deepEqual(reconcileCall.body, {
    execution_id: "exec-1",
    outcome: "committed",
    reason: "manual check",
    result_summary: { content: "ok" },
    actor: alice,
  });

  const evalCall = calls.find(
    (call) => call.path === "/sessions/s1/eval" && call.method === "GET",
  );
  assert.equal(evalCall.url, "http://service.test/sessions/s1/eval?run_id=r1");
  const triggerCall = calls.find(
    (call) => call.path === "/sessions/s1/eval" && call.method === "POST",
  );
  assert.deepEqual(triggerCall.body, {
    run_id: "r2",
    enable_rewrite: true,
  });
});

test("NanoAgentClient maps uniform JSON errors and requires a principal", async () => {
  const failing = new NanoAgentClient({
    baseUrl: "http://service.test",
    principal: alice,
    fetch: async () =>
      jsonResponse(
        { code: "POLICY_DENIED", message: "ownership denied" },
        403,
      ),
  });
  await assert.rejects(
    () => failing.getSession("s1"),
    (error) =>
      error instanceof NanoAgentApiError &&
      error.status === 403 &&
      error.code === "POLICY_DENIED" &&
      error.message === "ownership denied",
  );

  const streamFailure = new NanoAgentClient({
    baseUrl: "http://service.test",
    principal: alice,
    fetch: async () =>
      jsonResponse(
        { code: "SESSION_EXECUTION_MISMATCH", message: "definition changed" },
        409,
      ),
  });
  await assert.rejects(async () => {
    for await (const _envelope of streamFailure.streamMessage("s1", "hi")) {
      // unreachable
    }
  }, (error) => error instanceof NanoAgentApiError && error.code === "SESSION_EXECUTION_MISMATCH");

  let fetched = false;
  const missingPrincipal = new NanoAgentClient({
    baseUrl: "http://service.test",
    fetch: async () => {
      fetched = true;
      return jsonResponse({});
    },
  });
  await assert.rejects(
    () => missingPrincipal.getSession("s1"),
    (error) =>
      error instanceof NanoAgentApiError &&
      error.status === 0 &&
      error.code === "POLICY_DENIED",
  );
  assert.equal(fetched, false);

  const fallback = await new NanoAgentClient({
    baseUrl: "http://service.test",
    principal: alice,
    fetch: async () => new Response("not json", { status: 500 }),
  })
    .health()
    .catch((error) => error);
  assert.equal(fallback.status, 500);
  assert.equal(fallback.code, "INTERNAL");
});
