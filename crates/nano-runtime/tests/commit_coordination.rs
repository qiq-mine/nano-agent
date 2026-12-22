use nano_runtime::execution_batch::PendingConsume;
use nano_runtime::{
    ApprovalAction, ApprovalResponse, CheckpointWrite, CommitOutcome, CommitResolution,
    ExecutionBatch, ExecutionCommitter, ExecutionIdentity, ExecutionStore, FaultInjectingCommitter,
    FaultMode, MemoryExecutionStore, ToolExecution, resolve_commit,
};

fn identity() -> ExecutionIdentity {
    ExecutionIdentity {
        session_id: "s".into(),
        submission_id: "sub".into(),
        attempt_id: "att".into(),
        tool_call_index: 0,
        call_id: "call-1".into(),
    }
}

fn record() -> ToolExecution {
    ToolExecution::proposed(&identity(), "write_file", "args-hash", 1_000)
}

fn checkpoint() -> CheckpointWrite {
    CheckpointWrite {
        thread_id: "s".into(),
        checkpoint_ns: "".into(),
        checkpoint_id: "cp-1".into(),
        parent_checkpoint_id: None,
        type_tag: "json".into(),
        checkpoint: b"{}".to_vec(),
        metadata_type_tag: "json".into(),
        metadata: b"{}".to_vec(),
        created_at: "2026-01-01T00:00:00Z".into(),
    }
}

fn failing_consume() -> PendingConsume {
    PendingConsume {
        approval_id: "missing-approval".into(),
        nonce: "n".into(),
        args_hash: "h".into(),
        now_ms: 2_000,
        response: ApprovalResponse {
            approval_id: "missing-approval".into(),
            nonce: "n".into(),
            args_hash: "h".into(),
            action: ApprovalAction::Approve,
            arguments: None,
            grant_scope: None,
            grant_ttl_ms: None,
            reason: None,
        },
    }
}

#[tokio::test]
async fn atomic_batch_commits_journal_and_checkpoint_together() {
    let store = MemoryExecutionStore::new();
    let batch = ExecutionBatch {
        insert_executions: vec![record()],
        checkpoint: Some(checkpoint()),
        ..ExecutionBatch::new()
    };
    assert_eq!(store.commit(batch.clone()).await, CommitOutcome::Committed);
    assert!(
        store
            .get_execution(&record().execution_id)
            .await
            .expect("read journal")
            .is_some()
    );
    assert!(
        store
            .get_checkpoint("s", "", "cp-1")
            .await
            .expect("read checkpoint")
            .is_some()
    );
    assert_eq!(
        resolve_commit(&store, &batch).await.expect("resolve"),
        CommitResolution::Committed
    );
}

#[tokio::test]
async fn journal_write_rolls_back_when_later_write_in_batch_fails() {
    let store = MemoryExecutionStore::new();
    // The journal insert is applied first and the failing consume comes later:
    // an atomic store must leave neither the journal row nor the checkpoint.
    let batch = ExecutionBatch {
        insert_executions: vec![record()],
        consume_pending: vec![failing_consume()],
        checkpoint: Some(checkpoint()),
        ..ExecutionBatch::new()
    };
    let outcome = store.commit(batch).await;
    assert!(matches!(outcome, CommitOutcome::RolledBack { .. }));
    assert!(
        store
            .get_execution(&record().execution_id)
            .await
            .expect("read journal")
            .is_none()
    );
    assert!(
        store
            .get_checkpoint("s", "", "cp-1")
            .await
            .expect("read checkpoint")
            .is_none()
    );
}

#[tokio::test]
async fn fault_before_commit_reports_rollback_and_writes_nothing() {
    let store = MemoryExecutionStore::new();
    let committer = FaultInjectingCommitter::new(store.clone(), FaultMode::BeforeCommit);
    let batch = ExecutionBatch {
        insert_executions: vec![record()],
        checkpoint: Some(checkpoint()),
        ..ExecutionBatch::new()
    };
    let outcome = committer.commit(batch.clone()).await;
    assert!(matches!(outcome, CommitOutcome::RolledBack { .. }));
    assert!(
        store
            .get_execution(&record().execution_id)
            .await
            .expect("read journal")
            .is_none()
    );
    assert_eq!(
        resolve_commit(&store, &batch).await.expect("resolve"),
        CommitResolution::RolledBack
    );
}

#[tokio::test]
async fn fault_after_commit_reports_unknown_and_resolves_committed() {
    let store = MemoryExecutionStore::new();
    let committer = FaultInjectingCommitter::new(store.clone(), FaultMode::AfterCommit);
    let batch = ExecutionBatch {
        insert_executions: vec![record()],
        checkpoint: Some(checkpoint()),
        ..ExecutionBatch::new()
    };
    let outcome = committer.commit(batch.clone()).await;
    assert!(outcome.is_unknown(), "acknowledgement was lost");
    assert_eq!(
        resolve_commit(&store, &batch).await.expect("resolve"),
        CommitResolution::Committed
    );
}

#[tokio::test]
async fn partial_journal_then_unknown_resolves_partial() {
    let store = MemoryExecutionStore::new();
    let committer =
        FaultInjectingCommitter::new(store.clone(), FaultMode::PartialJournalThenUnknown);
    let batch = ExecutionBatch {
        insert_executions: vec![record()],
        checkpoint: Some(checkpoint()),
        ..ExecutionBatch::new()
    };
    assert_eq!(
        committer.commit(batch.clone()).await,
        CommitOutcome::Unknown {
            reason: "injected partial commit: journal only".into()
        }
    );
    assert!(
        store
            .get_execution(&record().execution_id)
            .await
            .expect("read journal")
            .is_some()
    );
    assert!(
        store
            .get_checkpoint("s", "", "cp-1")
            .await
            .expect("read checkpoint")
            .is_none()
    );
    assert_eq!(
        resolve_commit(&store, &batch).await.expect("resolve"),
        CommitResolution::Partial
    );
}

#[tokio::test]
async fn partial_checkpoint_then_unknown_resolves_partial() {
    let store = MemoryExecutionStore::new();
    let committer =
        FaultInjectingCommitter::new(store.clone(), FaultMode::PartialCheckpointThenUnknown);
    let batch = ExecutionBatch {
        insert_executions: vec![record()],
        checkpoint: Some(checkpoint()),
        ..ExecutionBatch::new()
    };
    assert_eq!(
        committer.commit(batch.clone()).await,
        CommitOutcome::Unknown {
            reason: "injected partial commit: checkpoint only".into()
        }
    );
    assert!(
        store
            .get_execution(&record().execution_id)
            .await
            .expect("read journal")
            .is_none()
    );
    assert!(
        store
            .get_checkpoint("s", "", "cp-1")
            .await
            .expect("read checkpoint")
            .is_some()
    );
    assert_eq!(
        resolve_commit(&store, &batch).await.expect("resolve"),
        CommitResolution::Partial
    );
}

#[tokio::test]
async fn empty_batch_resolves_committed() {
    let store = MemoryExecutionStore::new();
    let batch = ExecutionBatch::new();
    assert_eq!(
        resolve_commit(&store, &batch).await.expect("resolve"),
        CommitResolution::Committed
    );
}
