use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nano_runtime::{
    Backend, CompositeBackend, ExecRequest, LocalFsBackend, SandboxBackend, StateBackend,
    StoreBackend, normalize_virtual_path,
};
use nano_store::MemoryStore;

fn temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("nano-runtime-{label}-{nanos}"));
    std::fs::create_dir_all(&path).expect("temp dir");
    path
}

#[test]
fn normalize_path_rejects_traversal_and_nul() {
    assert!(normalize_virtual_path("../secret").is_err());
    assert!(normalize_virtual_path("/foo/../../etc/passwd").is_err());
    assert!(normalize_virtual_path("/ok/\0/x").is_err());
    assert_eq!(
        normalize_virtual_path("/workspace/./a/../b.rs").expect("normalize"),
        "/workspace/b.rs"
    );
}

#[tokio::test]
async fn local_fs_blocks_parent_traversal_and_symlink_escape() {
    let root = temp_dir("fs-root");
    let outside = temp_dir("fs-out");
    std::fs::write(outside.join("secret.txt"), "nope").expect("secret");
    std::os::unix::fs::symlink(&outside, root.join("link")).expect("symlink");

    let backend = LocalFsBackend::new(&root).expect("backend");
    assert!(backend.read("../secret.txt", 0, 0).await.is_err());
    assert!(backend.read("/etc/passwd", 0, 0).await.is_err());
    assert!(backend.read("/link/secret.txt", 0, 0).await.is_err());
    assert!(
        backend
            .write("/link/new.txt", "escaped", false)
            .await
            .is_err()
    );
    assert!(
        backend
            .edit("/link/secret.txt", "nope", "pwned", false)
            .await
            .is_err()
    );

    std::os::unix::fs::symlink(outside.join("created-outside.txt"), root.join("dangling"))
        .expect("dangling symlink");
    assert!(backend.write("/dangling", "escaped", false).await.is_err());
    assert!(!outside.join("created-outside.txt").exists());
}

#[tokio::test]
async fn local_fs_edit_requires_unique_match_unless_replace_all() {
    let root = temp_dir("fs-edit");
    let backend = LocalFsBackend::new(&root).expect("backend");
    backend
        .write("/note.txt", "aa aa", false)
        .await
        .expect("write");
    assert!(backend.edit("/note.txt", "aa", "bb", false).await.is_err());
    let edited = backend
        .edit("/note.txt", "aa", "bb", true)
        .await
        .expect("replace all");
    assert_eq!(edited.replacements, 2);
    let content = backend.read("/note.txt", 0, 0).await.expect("read");
    assert_eq!(content.content, "bb bb");
}

#[tokio::test]
async fn local_fs_execute_respects_timeout_and_truncates_output() {
    let root = temp_dir("fs-exec");
    let backend = LocalFsBackend::new(&root)
        .expect("backend")
        .with_exec_enabled(true)
        .with_max_output_bytes(8);
    let timed = backend
        .execute(ExecRequest {
            argv: vec!["sleep".into(), "2".into()],
            command: None,
            cwd: None,
            env: Default::default(),
            timeout_ms: Some(50),
            shell: false,
        })
        .await
        .expect("timeout exec");
    assert!(timed.timed_out);

    let truncated = backend
        .execute(ExecRequest {
            argv: vec!["printf".into(), "0123456789abcdef".into()],
            command: None,
            cwd: None,
            env: Default::default(),
            timeout_ms: Some(2_000),
            shell: false,
        })
        .await
        .expect("truncate exec");
    assert!(truncated.truncated);
    assert!(truncated.stdout.len() <= 8);
}

#[tokio::test]
async fn composite_routes_by_longest_prefix() {
    let store = Arc::new(MemoryStore::new());
    let memories = Arc::new(StoreBackend::new(store, vec!["memories".into()]));
    let workspace_root = temp_dir("composite-ws");
    let workspace = Arc::new(LocalFsBackend::new(&workspace_root).expect("local"));
    let state = Arc::new(StateBackend::new());
    let composite = CompositeBackend::new(state)
        .mount("/memories", memories)
        .expect("mount memories")
        .mount("/workspace", workspace)
        .expect("mount workspace");

    composite
        .write("/memories/a.md", "memory", false)
        .await
        .expect("write memory");
    composite
        .write("/workspace/b.rs", "fn main() {}", false)
        .await
        .expect("write workspace");
    composite
        .write("/scratch.txt", "state", false)
        .await
        .expect("write state");

    assert_eq!(
        composite
            .read("/memories/a.md", 0, 0)
            .await
            .expect("read memory")
            .content,
        "memory"
    );
    assert_eq!(
        composite
            .read("/workspace/b.rs", 0, 0)
            .await
            .expect("read workspace")
            .content,
        "fn main() {}"
    );
    assert_eq!(
        composite
            .read("/scratch.txt", 0, 0)
            .await
            .expect("read state")
            .content,
        "state"
    );
}

#[tokio::test]
async fn store_backend_roundtrip_crud_glob_grep() {
    let store = Arc::new(MemoryStore::new());
    let backend = StoreBackend::new(store, vec!["files".into()]);
    backend
        .write("/docs/readme.md", "hello world\nsecond", false)
        .await
        .expect("write");
    let read = backend.read("/docs/readme.md", 0, 1).await.expect("read");
    assert_eq!(read.content, "hello world");
    assert!(read.truncated);
    backend
        .edit("/docs/readme.md", "hello", "hi", false)
        .await
        .expect("edit");
    let globbed = backend.glob("**/*.md", "/").await.expect("glob");
    assert!(globbed.iter().any(|path| path.ends_with("readme.md")));
    let hits = backend.grep("second", "/", 10).await.expect("grep");
    assert_eq!(hits.len(), 1);
}
