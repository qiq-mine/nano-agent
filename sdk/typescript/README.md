# @nano-agent/sdk

Zero-runtime-dependency TypeScript client for the nano-agent HTTP/SSE API.

```ts
import { NanoAgentClient } from "@nano-agent/sdk";

const client = new NanoAgentClient({
  baseUrl: "http://127.0.0.1:8787",
  principal: { id: "alice", kind: "user", display_name: "Alice" },
});

await client.createSession("session-1");
const reply = await client.sendMessage("session-1", "hello");
const pending = await client.pending("session-1");

for await (const envelope of client.streamMessage("session-1", "stream me")) {
  console.log(envelope.event_id, envelope.seq, envelope.part.type);
}
```

The client covers health, sessions, messages, SSE stream, pending/respond/cancel,
audit/trace/eval, reconcile, and environments. Non-2xx responses throw
`NanoAgentApiError` with `{ status, code, message }`. The application must verify
the caller identity and pass a `Principal`; the SDK sends it via
`x-nano-principal-id` headers and does not perform authentication.

Build, typecheck and run tests:

```bash
npm install
npm run typecheck
npm test
```

See `docs/服务HTTP接口.md` in the repository for the full endpoint and schema
contract.
