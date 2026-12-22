use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_prebuilt::{FnModel, Message};
use nano_runtime::{MemoryExecutionStore, SessionManager, create_deep_agent};
use nano_store::MemoryStore;

#[tokio::test]
async fn session_send_history_and_fork_branch() {
    let turns = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let turns = Arc::clone(&turns);
        move |messages: &[Message]| {
            let n = turns.fetch_add(1, Ordering::SeqCst);
            let last = messages
                .iter()
                .rev()
                .find_map(Message::text)
                .unwrap_or_default();
            Ok(Message::assistant(format!("turn{n}:{last}")))
        }
    });
    let execution_store = Arc::new(MemoryExecutionStore::new());
    let execution_reader = execution_store.checkpoint_reader();
    let store = Arc::new(MemoryStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(execution_store, execution_reader)
        .store(Arc::clone(&store) as Arc<_>)
        .compile()
        .expect("compile");
    let manager = SessionManager::new(agent, Some(store));
    let session = manager.create("parent");
    session.send("hello").await.expect("first");
    let history = session.history().await.expect("history");
    assert!(history.len() >= 2);
    let checkpoint_id = history
        .iter()
        .rev()
        .find_map(|snapshot| snapshot.config.checkpoint_id.clone())
        .expect("checkpoint");
    session.send("again").await.expect("second");
    let parent_after = session.state().await.expect("parent state");
    let child = session.fork(&checkpoint_id, "child").await.expect("fork");
    child.send("branch").await.expect("child send");
    let child_state = child.state().await.expect("child state");
    let parent_final = session.state().await.expect("parent final");
    assert_eq!(parent_final.messages, parent_after.messages);
    assert_ne!(child_state.messages, parent_final.messages);
}
