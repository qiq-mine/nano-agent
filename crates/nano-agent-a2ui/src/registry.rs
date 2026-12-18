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

/// Tracks live surfaces for one agent process. Clone-cheap via `Arc` at the
/// call site; internally shared behind a mutex.
#[derive(Clone, Debug, Default)]
pub struct SurfaceRegistry {
    surfaces: Arc<Mutex<BTreeMap<String, SurfaceRecord>>>,
}

impl SurfaceRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, SurfaceRecord>> {
        self.surfaces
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
    pub fn register_create(&self, record: SurfaceRecord) -> Result<bool, RegistryError> {
        let mut surfaces = self.lock();
        if let Some(existing) = surfaces.get(&record.surface_id) {
            let same_thread = existing.thread_id.is_none()
                || record.thread_id.is_none()
                || existing.thread_id == record.thread_id;
            let same_catalog = existing.catalog_id.is_none()
                || record.catalog_id.is_none()
                || existing.catalog_id == record.catalog_id;
            if same_thread && same_catalog {
                return Ok(false);
            }
            return Err(RegistryError::Conflict {
                surface_id: record.surface_id,
            });
        }
        surfaces.insert(record.surface_id.clone(), record);
        Ok(true)
    }

    /// Records the interrupt a surface is waiting on.
    pub fn bind_interrupt(
        &self,
        surface_id: &str,
        interrupt_id: impl Into<String>,
    ) -> Result<(), RegistryError> {
        let mut surfaces = self.lock();
        let record = surfaces
            .get_mut(surface_id)
            .ok_or_else(|| RegistryError::UnknownSurface {
                surface_id: surface_id.to_owned(),
            })?;
        record.interrupt_id = Some(interrupt_id.into());
        Ok(())
    }

    /// Binds interrupts found in a streamed `values` part (or any interrupt
    /// list) whose payload names a `surfaceId`, returning pairs bound.
    /// Surfaces not yet registered are registered implicitly so resume
    /// routing works even when the create path ran elsewhere.
    pub fn bind_stream_interrupts(&self, part: &StreamPart) -> usize {
        let StreamPart::Values { interrupts, .. } = part else {
            return 0;
        };
        self.bind_interrupts(interrupts)
    }

    /// Binds a slice of interrupts by their payload `surfaceId`.
    pub fn bind_interrupts(&self, interrupts: &[Interrupt]) -> usize {
        let mut bound = 0;
        for interrupt in interrupts {
            if let Some(surface_id) = interrupt_surface_id(&interrupt.value) {
                let _ = self.register_create(SurfaceRecord::new(surface_id.clone()));
                if self
                    .bind_interrupt(&surface_id, interrupt.id.clone())
                    .is_ok()
                {
                    bound += 1;
                }
            }
        }
        bound
    }

    /// Removes a surface (after `deleteSurface`); its id may be reused.
    pub fn remove(&self, surface_id: &str) -> bool {
        self.lock().remove(surface_id).is_some()
    }

    /// Looks up one live surface.
    pub fn get(&self, surface_id: &str) -> Option<SurfaceRecord> {
        self.lock().get(surface_id).cloned()
    }

    /// Returns whether the surface is currently live.
    pub fn contains(&self, surface_id: &str) -> bool {
        self.lock().contains_key(surface_id)
    }

    /// Returns the interrupt id a surface is waiting on, if bound.
    pub fn interrupt_for_surface(&self, surface_id: &str) -> Option<String> {
        self.lock()
            .get(surface_id)
            .and_then(|record| record.interrupt_id.clone())
    }

    /// Returns the surface waiting on `interrupt_id`, if any.
    pub fn surface_for_interrupt(&self, interrupt_id: &str) -> Option<String> {
        self.lock()
            .values()
            .find(|record| record.interrupt_id.as_deref() == Some(interrupt_id))
            .map(|record| record.surface_id.clone())
    }

    /// Lists all live surface records.
    pub fn list(&self) -> Vec<SurfaceRecord> {
        self.lock().values().cloned().collect()
    }

    /// Number of live surfaces.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Returns `true` when no surface is live.
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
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
pub fn scoped_surface_id(thread_id: &str, name: &str) -> String {
    format!("{thread_id}:{name}")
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
    fn binds_interrupt_from_payload() {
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

        let part = StreamPart::Values {
            ns: Vec::new(),
            data: json!({}),
            interrupts: vec![Interrupt::new(json!({ "surfaceId": "approval:2" })).with_id("i2")],
        };
        assert_eq!(registry.bind_stream_interrupts(&part), 1);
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
        assert_eq!(registry.interrupt_for_surface("nope"), None);
    }
}
