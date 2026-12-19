//! In-memory registry of live surfaces.
//!
//! The registry answers three questions for the bridge: has this surface
//! already been created on the renderer (so a node replay after resume must
//! not emit `createSurface` again), which interrupt a surface is waiting on,
//! and which catalog/thread a surface belongs to. Records are removed by
//! `deleteSurface`, after which the id may be reused.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use nano_agent_types::{Interrupt, StreamPart};
use serde_json::Value;
use thiserror::Error;

/// Bookkeeping for one live surface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceRecord {
    /// Surface identifier, unique within the renderer conversation.
    pub surface_id: String,
    /// Graph thread the surface was created for, when known.
    pub thread_id: Option<String>,
    /// Catalog the surface was created against, when known.
    pub catalog_id: Option<String>,
    /// Pending interrupt this surface is waiting on, once raised.
    pub interrupt_id: Option<String>,
}

impl SurfaceRecord {
    /// Creates an empty record for `surface_id`.
    pub fn new(surface_id: impl Into<String>) -> Self {
        Self {
            surface_id: surface_id.into(),
            ..Self::default()
        }
    }

    /// Sets the owning thread id.
    pub fn with_thread(mut self, thread_id: impl Into<String>) -> Self {
        self.thread_id = Some(thread_id.into());
        self
    }

    /// Sets the catalog id.
    pub fn with_catalog(mut self, catalog_id: impl Into<String>) -> Self {
        self.catalog_id = Some(catalog_id.into());
        self
    }
}

/// Error returned by registry operations.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum RegistryError {
    /// The surface id is already active under a different thread/catalog.
    #[error("surface {surface_id} already active with different ownership")]
    Conflict {
        /// Conflicting surface id.
        surface_id: String,
    },
    /// No live surface with that id.
    #[error("unknown surface {surface_id}")]
    UnknownSurface {
        /// Missing surface id.
        surface_id: String,
    },
}

#[derive(Debug, Default)]
struct RegistryState {
    surfaces: BTreeMap<String, SurfaceRecord>,
    /// Interrupt bindings observed before the corresponding surface was
    /// registered as live. They are adopted by `register_create` without
    /// making the surface appear created.
    pending: BTreeMap<String, String>,
}

/// Tracks live surfaces for one agent process. Clone-cheap via `Arc` at the
/// call site; internally shared behind a mutex.
#[derive(Clone, Debug, Default)]
pub struct SurfaceRegistry {
    state: Arc<Mutex<RegistryState>>,
}

impl SurfaceRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, RegistryState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers creation of a surface.
    ///
    /// Returns `Ok(true)` when the caller should emit `createSurface` now,
    /// and `Ok(false)` when the surface is already live (idempotent replay:
    /// resumed nodes re-execute from the top and must not create it twice).
    /// A live record owned by another thread or catalog is a conflict,
    /// because a surface's catalog is fixed at creation time.
    ///
    /// If an interrupt was bound before this call via
    /// [`bind_interrupts`](Self::bind_interrupts), the pending binding is
    /// adopted while the surface still reports as newly created.
    pub fn register_create(&self, record: SurfaceRecord) -> Result<bool, RegistryError> {
        let mut state = self.lock();
        if state.surfaces.contains_key(&record.surface_id) {
            let same_thread = state
                .surfaces
                .get(&record.surface_id)
                .is_some_and(|existing| {
                    existing.thread_id.is_none()
                        || record.thread_id.is_none()
                        || existing.thread_id == record.thread_id
                });
            let same_catalog = state
                .surfaces
                .get(&record.surface_id)
                .is_some_and(|existing| {
                    existing.catalog_id.is_none()
                        || record.catalog_id.is_none()
                        || existing.catalog_id == record.catalog_id
                });
            if same_thread && same_catalog {
                let pending = state.pending.remove(&record.surface_id);
                if let Some(pending) = pending
                    && let Some(existing) = state.surfaces.get_mut(&record.surface_id)
                    && existing.interrupt_id.is_none()
                {
                    existing.interrupt_id = Some(pending);
                }
                return Ok(false);
            }
            return Err(RegistryError::Conflict {
                surface_id: record.surface_id,
            });
        }
        let mut record = record;
        let pending = state.pending.remove(&record.surface_id);
        if record.interrupt_id.is_none() {
            record.interrupt_id = pending;
        }
        state.surfaces.insert(record.surface_id.clone(), record);
        Ok(true)
    }

    /// Records the interrupt a live surface is waiting on.
    pub fn bind_interrupt(
        &self,
        surface_id: &str,
        interrupt_id: impl Into<String>,
    ) -> Result<(), RegistryError> {
        let mut state = self.lock();
        {
            let record = state.surfaces.get_mut(surface_id).ok_or_else(|| {
                RegistryError::UnknownSurface {
                    surface_id: surface_id.to_owned(),
                }
            })?;
            record.interrupt_id = Some(interrupt_id.into());
        }
        state.pending.remove(surface_id);
        Ok(())
    }

    /// Binds interrupts found in a streamed `values` part (or any interrupt
    /// list) whose payload names a `surfaceId`, returning pairs bound.
    pub fn bind_stream_interrupts(&self, part: &StreamPart) -> usize {
        let StreamPart::Values { interrupts, .. } = part else {
            return 0;
        };
        self.bind_interrupts(interrupts)
    }

    /// Binds a slice of interrupts by their payload `surfaceId`.
    ///
    /// Unknown surfaces are recorded as pending interrupt bindings only:
    /// they are not treated as created, so a later real
    /// [`register_create`](Self::register_create) still returns `Ok(true)`
    /// and adopts the pending interrupt.
    pub fn bind_interrupts(&self, interrupts: &[Interrupt]) -> usize {
        let mut bound = 0;
        let mut state = self.lock();
        for interrupt in interrupts {
            if let Some(surface_id) = interrupt_surface_id(&interrupt.value) {
                if let Some(record) = state.surfaces.get_mut(&surface_id) {
                    record.interrupt_id = Some(interrupt.id.clone());
                } else {
                    state.pending.insert(surface_id, interrupt.id.clone());
                }
                bound += 1;
            }
        }
        bound
    }

    /// Removes a surface (after `deleteSurface`); its id may be reused.
    pub fn remove(&self, surface_id: &str) -> bool {
        let mut state = self.lock();
        state.pending.remove(surface_id);
        state.surfaces.remove(surface_id).is_some()
    }

    /// Looks up one live surface.
    pub fn get(&self, surface_id: &str) -> Option<SurfaceRecord> {
        self.lock().surfaces.get(surface_id).cloned()
    }

    /// Returns whether the surface is currently live.
    pub fn contains(&self, surface_id: &str) -> bool {
        self.lock().surfaces.contains_key(surface_id)
    }

    /// Returns the interrupt id a surface is waiting on, if bound.
    pub fn interrupt_for_surface(&self, surface_id: &str) -> Option<String> {
        let state = self.lock();
        state
            .surfaces
            .get(surface_id)
            .and_then(|record| record.interrupt_id.clone())
            .or_else(|| state.pending.get(surface_id).cloned())
    }

    /// Returns the surface waiting on `interrupt_id`, if any.
    pub fn surface_for_interrupt(&self, interrupt_id: &str) -> Option<String> {
        let state = self.lock();
        state
            .surfaces
            .values()
            .find(|record| record.interrupt_id.as_deref() == Some(interrupt_id))
            .map(|record| record.surface_id.clone())
            .or_else(|| {
                state
                    .pending
                    .iter()
                    .find(|(_, pending)| pending.as_str() == interrupt_id)
                    .map(|(surface_id, _)| surface_id.clone())
            })
    }

    /// Lists all live surface records.
    pub fn list(&self) -> Vec<SurfaceRecord> {
        self.lock().surfaces.values().cloned().collect()
    }

    /// Number of live surfaces.
    pub fn len(&self) -> usize {
        self.lock().surfaces.len()
    }

    /// Returns `true` when no surface is live.
    pub fn is_empty(&self) -> bool {
        self.lock().surfaces.is_empty()
    }
}

/// Extracts the `surfaceId` named by an interrupt payload, if present.
pub fn interrupt_surface_id(value: &Value) -> Option<String> {
    value
        .get("surfaceId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

/// Builds a collision-resistant surface id from a thread and a local name,
/// e.g. subgraphs or concurrent agents sharing one renderer conversation.
///
/// `%` and `:` inside either component are percent-escaped, so distinct
/// `(thread_id, name)` pairs cannot alias (for example `("a:b", "c")` and
/// `("a", "b:c")`).
pub fn scoped_surface_id(thread_id: &str, name: &str) -> String {
    fn escape(value: &str) -> String {
        let mut escaped = String::with_capacity(value.len());
        for ch in value.chars() {
            match ch {
                '%' => escaped.push_str("%25"),
                ':' => escaped.push_str("%3A"),
                _ => escaped.push(ch),
            }
        }
        escaped
    }
    format!("{}:{}", escape(thread_id), escape(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn create_is_idempotent_until_deleted() {
        let registry = SurfaceRegistry::new();
        let record = || {
            SurfaceRecord::new("s1")
                .with_thread("t1")
                .with_catalog("basic")
        };
        assert!(registry.register_create(record()).expect("first create"));
        // Replay after resume: same ownership, caller must not re-emit.
        assert!(!registry.register_create(record()).expect("replay"));
        assert!(registry.remove("s1"));
        assert!(
            registry
                .register_create(record())
                .expect("recreate after delete")
        );
    }

    #[test]
    fn conflicting_ownership_is_an_error() {
        let registry = SurfaceRegistry::new();
        registry
            .register_create(SurfaceRecord::new("s1").with_catalog("basic"))
            .expect("create");
        let error = registry
            .register_create(SurfaceRecord::new("s1").with_catalog("travel:flights"))
            .expect_err("catalog is fixed at creation");
        assert!(matches!(error, RegistryError::Conflict { .. }));
    }

    #[test]
    fn binds_interrupt_from_payload_without_faking_surface_creation() {
        let registry = SurfaceRegistry::new();
        let interrupt = Interrupt::new(json!({ "surfaceId": "approval:1", "kind": "approval" }))
            .with_id("0:review:0");
        assert_eq!(
            registry.bind_interrupts(std::slice::from_ref(&interrupt)),
            1
        );
        assert_eq!(
            registry.interrupt_for_surface("approval:1").as_deref(),
            Some("0:review:0")
        );
        assert_eq!(
            registry.surface_for_interrupt("0:review:0").as_deref(),
            Some("approval:1")
        );
        // Binding an interrupt before create does not make the surface live.
        assert!(registry.is_empty());
        assert!(registry.get("approval:1").is_none());

        // The real create still emits and adopts the pending binding.
        assert!(
            registry
                .register_create(SurfaceRecord::new("approval:1"))
                .expect("real create")
        );
        assert_eq!(registry.len(), 1);
        assert_eq!(
            registry.interrupt_for_surface("approval:1").as_deref(),
            Some("0:review:0")
        );
        assert!(
            !registry
                .register_create(SurfaceRecord::new("approval:1"))
                .expect("replay create")
        );

        let part = StreamPart::Values {
            ns: Vec::new(),
            data: json!({}),
            interrupts: vec![Interrupt::new(json!({ "surfaceId": "approval:2" })).with_id("i2")],
        };
        assert_eq!(registry.bind_stream_interrupts(&part), 1);
        assert_eq!(registry.len(), 1);
        assert!(
            registry
                .register_create(SurfaceRecord::new("approval:2"))
                .expect("create 2")
        );
        assert_eq!(registry.len(), 2);
    }

    #[test]
    fn scoped_ids_and_empty_registry() {
        let registry = SurfaceRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(
            scoped_surface_id("thread-1", "approval"),
            "thread-1:approval"
        );
        assert_ne!(scoped_surface_id("a:b", "c"), scoped_surface_id("a", "b:c"));
        assert_ne!(
            scoped_surface_id("a%3Ab", "c"),
            scoped_surface_id("a:b", "c")
        );
        assert_eq!(scoped_surface_id("a:b", "c"), "a%3Ab:c");
        assert_eq!(registry.interrupt_for_surface("nope"), None);
    }
}
