use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_engine::NodeResult;
use nano_prebuilt::{Message, ModelOutput, ToolCall, ToolContext, ToolOutput};
use nano_runtime::{
    BoundaryContext, ContentSource, HarnessContext, HarnessState, InputEvent, Middleware,
    MiddlewareStack, ModelCallRequest, OutputEvent, StateUpdates, ToolGate,
};
use nano_types::Result;
use nano_types::StreamEnvelope;

struct Recorder {
    name: &'static str,
    log: Arc<Mutex<Vec<String>>>,
    short_circuit: bool,
}

#[async_trait]
impl Middleware for Recorder {
    fn name(&self) -> &str {
        self.name
    }

    async fn before_model(
        &self,
        _ctx: &HarnessContext<'_>,
        _req: &mut ModelCallRequest,
    ) -> Result<()> {
        self.log
            .lock()
            .expect("log")
            .push(format!("{}:before_model", self.name));
        Ok(())
    }

    async fn after_model(
        &self,
        _ctx: &HarnessContext<'_>,
        _output: &mut ModelOutput,
        _updates: &mut StateUpdates,
    ) -> Result<()> {
        self.log
            .lock()
            .expect("log")
            .push(format!("{}:after_model", self.name));
        Ok(())
    }

    async fn before_tool(
        &self,
        _ctx: &ToolContext<'_>,
        _call: &mut ToolCall,
    ) -> NodeResult<ToolGate> {
        self.log
            .lock()
            .expect("log")
            .push(format!("{}:before_tool", self.name));
        if self.short_circuit {
            Ok(ToolGate::ShortCircuit(ToolOutput::ok(serde_json::json!(
                "short"
            ))))
        } else {
            Ok(ToolGate::Proceed)
        }
    }

    async fn after_tool(
        &self,
        _ctx: &ToolContext<'_>,
        _call: &ToolCall,
        _output: &mut ToolOutput,
    ) -> Result<()> {
        self.log
            .lock()
            .expect("log")
            .push(format!("{}:after_tool", self.name));
        Ok(())
    }

    async fn before_input(
        &self,
        _ctx: &BoundaryContext<'_>,
        _input: &mut InputEvent,
    ) -> Result<()> {
        self.log
            .lock()
            .expect("log")
            .push(format!("{}:before_input", self.name));
        Ok(())
    }

    async fn before_output(
        &self,
        _ctx: &BoundaryContext<'_>,
        _output: &mut OutputEvent,
    ) -> Result<()> {
        self.log
            .lock()
            .expect("log")
            .push(format!("{}:before_output", self.name));
        Ok(())
    }

    async fn on_event(&self, _ctx: &BoundaryContext<'_>, _event: &StreamEnvelope) -> Result<()> {
        self.log
            .lock()
            .expect("log")
            .push(format!("{}:on_event", self.name));
        Ok(())
    }
}

#[tokio::test]
async fn middleware_stack_orders_before_fifo_and_after_lifo() {
    // Ordering is verified without a live NodeContext by calling stack helpers
    // through a tiny graph node in the second test. This test covers the
    // stack's public before/after sequencing using a compiled graph.
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut stack = MiddlewareStack::new();
    stack.push(Recorder {
        name: "A",
        log: Arc::clone(&log),
        short_circuit: false,
    });
    stack.push(Recorder {
        name: "B",
        log: Arc::clone(&log),
        short_circuit: false,
    });

    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", {
            let stack = stack.clone();
            move |ctx, state| {
                let stack = stack.clone();
                let ctx = ctx.clone();
                async move {
                    let harness_ctx = HarnessContext {
                        node_ctx: &ctx,
                        state: &state,
                        thread_id: None,
                    };
                    let mut req = ModelCallRequest {
                        messages: vec![Message::user("hi")],
                        tools: Vec::new(),
                        system_prompts: Vec::new(),
                    };
                    stack.before_model(&harness_ctx, &mut req).await.unwrap();
                    let mut output = ModelOutput::new(Message::assistant("ok"));
                    let mut updates = StateUpdates::default();
                    stack
                        .after_model(&harness_ctx, &mut output, &mut updates)
                        .await
                        .unwrap();

                    let tool_ctx = ToolContext {
                        tool_call_id: "c1",
                        node: ctx.node(),
                        node_ctx: &ctx,
                        remaining_timeout: None,
                        tool_call_index: 0,
                    };
                    let mut call = ToolCall::new("c1", "demo", serde_json::json!({}));
                    let _ = stack.before_tool(&tool_ctx, &mut call).await.unwrap();
                    let mut tool_out = ToolOutput::ok(serde_json::json!("done"));
                    stack
                        .after_tool(&tool_ctx, &call, &mut tool_out)
                        .await
                        .unwrap();
                    let boundary = BoundaryContext {
                        session_id: None,
                        state: &state,
                    };
                    let mut input = InputEvent {
                        text: "hi".into(),
                        source: ContentSource::User,
                    };
                    stack.before_input(&boundary, &mut input).await.unwrap();
                    let mut output_event = OutputEvent {
                        text: "ok".into(),
                        source: ContentSource::System,
                    };
                    stack
                        .before_output(&boundary, &mut output_event)
                        .await
                        .unwrap();
                    let event = StreamEnvelope::new(
                        "evt",
                        1,
                        "s",
                        None,
                        None,
                        None,
                        1,
                        nano_runtime_stream_part(),
                    );
                    stack.on_event(&boundary, &event).await.unwrap();
                    Ok(nano_engine::NodeOutput::new())
                }
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");

    compiled
        .invoke(serde_json::json!({}), &nano_types::RunnableConfig::new())
        .await
        .expect("invoke");

    assert_eq!(
        log.lock().expect("log").clone(),
        vec![
            "A:before_model",
            "B:before_model",
            "B:after_model",
            "A:after_model",
            "A:before_tool",
            "B:before_tool",
            "B:after_tool",
            "A:after_tool",
            "A:before_input",
            "B:before_input",
            "B:before_output",
            "A:before_output",
            "A:on_event",
            "B:on_event",
        ]
    );
}

fn nano_runtime_stream_part() -> nano_types::StreamPart {
    nano_types::StreamPart::Custom {
        ns: Vec::new(),
        data: serde_json::json!({ "ok": true }),
    }
}

#[tokio::test]
async fn before_tool_short_circuit_skips_execution() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut stack = MiddlewareStack::new();
    stack.push(Recorder {
        name: "A",
        log: Arc::clone(&log),
        short_circuit: true,
    });
    stack.push(Recorder {
        name: "B",
        log: Arc::clone(&log),
        short_circuit: false,
    });

    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", {
            let stack = stack.clone();
            move |ctx, _state| {
                let stack = stack.clone();
                let ctx = ctx.clone();
                async move {
                    let tool_ctx = ToolContext {
                        tool_call_id: "c1",
                        node: ctx.node(),
                        node_ctx: &ctx,
                        remaining_timeout: None,
                        tool_call_index: 0,
                    };
                    let mut call = ToolCall::new("c1", "demo", serde_json::json!({}));
                    let gate = stack.before_tool(&tool_ctx, &mut call).await.unwrap();
                    assert!(matches!(gate, ToolGate::ShortCircuit(_)));
                    Ok(nano_engine::NodeOutput::new())
                }
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");

    compiled
        .invoke(serde_json::json!({}), &nano_types::RunnableConfig::new())
        .await
        .expect("invoke");

    assert_eq!(log.lock().expect("log").clone(), vec!["A:before_tool"]);
}
