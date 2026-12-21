use std::collections::BTreeMap;
use std::sync::Arc;

use nano_runtime::{
    Backend, HarnessContext, HarnessState, MemoryMiddleware, Middleware, ModelCallRequest,
    SkillManifest, SkillsMiddleware, StateBackend, VirtualFile,
};
use nano_types::RunnableConfig;
use serde_json::json;

#[tokio::test]
async fn memory_middleware_injects_agents_md_and_skips_missing() {
    let backend = Arc::new(StateBackend::new());
    backend
        .write("/memories/AGENTS.md", "Always write tests.", false)
        .await
        .expect("write agents");
    let middleware = MemoryMiddleware::new(
        Arc::clone(&backend) as Arc<dyn Backend>,
        vec!["/memories/AGENTS.md".into(), "/missing.md".into()],
    );
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, state| {
            let ctx = ctx.clone();
            let middleware = middleware.clone();
            async move {
                let harness_ctx = HarnessContext {
                    node_ctx: &ctx,
                    state: &state,
                    thread_id: None,
                };
                let mut req = ModelCallRequest::default();
                middleware
                    .before_model(&harness_ctx, &mut req)
                    .await
                    .expect("memory");
                assert_eq!(req.system_prompts.len(), 1);
                assert!(req.system_prompts[0].contains("Always write tests."));
                Ok(nano_engine::NodeOutput::new())
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("invoke");
}

fn skill_document(body: &str) -> String {
    let template = format!(
        "---\nname: demo\ndescription: demo skill\nversion: 1.0.0\nsource: test\ncontent_hash: {}\npermissions:\n  tools: [read_file]\n  paths: []\n  network_hosts: []\n---\n{body}",
        "0".repeat(64)
    );
    let hash = SkillManifest::compute_content_hash(&template).expect("skill hash");
    template.replacen(&"0".repeat(64), &hash, 1)
}

#[tokio::test]
async fn skills_middleware_discloses_metadata_only() {
    let mut files = BTreeMap::new();
    files.insert(
        "/skills/demo/SKILL.md".into(),
        VirtualFile {
            content: skill_document("SECRET BODY TEXT THAT SHOULD NOT LEAK"),
            created_at_ms: 1,
            updated_at_ms: 1,
        },
    );
    let backend = Arc::new(StateBackend::from_files(files));
    let middleware = SkillsMiddleware::new(
        Arc::clone(&backend) as Arc<dyn Backend>,
        vec!["/skills".into()],
    );
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, state| {
            let ctx = ctx.clone();
            let middleware = middleware.clone();
            async move {
                let harness_ctx = HarnessContext {
                    node_ctx: &ctx,
                    state: &state,
                    thread_id: None,
                };
                let mut req = ModelCallRequest::default();
                middleware
                    .before_model(&harness_ctx, &mut req)
                    .await
                    .expect("skills");
                let prompt = req.system_prompts.join("\n");
                assert!(prompt.contains("demo"));
                assert!(prompt.contains("demo skill"));
                assert!(prompt.contains("/skills/demo/SKILL.md"));
                assert!(!prompt.contains("SECRET BODY TEXT THAT SHOULD NOT LEAK"));
                Ok(nano_engine::NodeOutput::new())
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("invoke");
    let full = backend
        .read("/skills/demo/SKILL.md", 0, 0)
        .await
        .expect("read skill");
    assert!(
        full.content
            .contains("SECRET BODY TEXT THAT SHOULD NOT LEAK")
    );
}
