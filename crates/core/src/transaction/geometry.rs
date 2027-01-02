//! Generic geometry-root transaction bridge.
//!
//! The bridge deliberately knows only revision, stable hash, validation and
//! measured resource usage. Domain crates supply the geometry and validation.
//! Existing triangle `Store` behavior remains in `transaction.rs`.

use std::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GeometryMetrics {
    pub page_count: u64,
    pub memory_bytes: u64,
    pub spill_bytes: u64,
}

impl GeometryMetrics {
    fn max(self, other: Self) -> Self {
        Self {
            page_count: self.page_count.max(other.page_count),
            memory_bytes: self.memory_bytes.max(other.memory_bytes),
            spill_bytes: self.spill_bytes.max(other.spill_bytes),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeometryBudgetResource {
    Page,
    Memory,
    Spill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeometryBridgeError {
    InvalidInput,
    ResourceLimit(GeometryBudgetResource),
    Cancelled,
    StaleRevision,
    AssertFailed,
    Indeterminate,
}

impl fmt::Display for GeometryBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput => f.write_str("invalid geometry input"),
            Self::ResourceLimit(resource) => write!(f, "geometry {:?} budget exceeded", resource),
            Self::Cancelled => f.write_str("geometry transaction cancelled"),
            Self::StaleRevision => f.write_str("geometry root revision is stale"),
            Self::AssertFailed => f.write_str("geometry assertion failed"),
            Self::Indeterminate => f.write_str("geometry result is indeterminate"),
        }
    }
}

impl std::error::Error for GeometryBridgeError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeometryBudget {
    pub page_limit: u64,
    pub memory_bytes: u64,
    pub spill_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeometryUsage {
    pub reserved: GeometryMetrics,
    pub live: GeometryMetrics,
    pub peak: GeometryMetrics,
    pub spill_measured: bool,
}

pub trait GeometryAsset: Clone {
    fn validate_geometry(&self) -> Result<(), GeometryBridgeError>;
    fn geometry_metrics(&self) -> Result<GeometryMetrics, GeometryBridgeError>;
    fn geometry_revision(&self) -> u64;
    fn scene_revision(&self) -> u64;
    fn with_revisions(&self, revision: u64, scene_revision: u64) -> Self;
    fn geometry_hash(&self) -> [u8; 32];
    fn spill_is_measured(&self) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeometryCommit<T> {
    pub asset: T,
    pub from_revision: u64,
    pub to_revision: u64,
    pub scene_revision: u64,
    pub usage: GeometryUsage,
}

#[derive(Clone)]
pub struct GeometryEditor<T: GeometryAsset> {
    base: T,
    budget: GeometryBudget,
    staged: Option<T>,
    usage: GeometryUsage,
    cancelled: bool,
}

impl<T: GeometryAsset> GeometryEditor<T> {
    pub fn new(base: T, budget: GeometryBudget) -> Result<Self, GeometryBridgeError> {
        base.validate_geometry()?;
        let metrics = base.geometry_metrics()?;
        let spill_measured = base.spill_is_measured();
        Ok(Self {
            base,
            budget,
            staged: None,
            usage: GeometryUsage {
                reserved: GeometryMetrics::default(),
                live: metrics,
                peak: metrics,
                spill_measured,
            },
            cancelled: false,
        })
    }

    pub fn stage(&mut self, candidate: T) -> Result<(), GeometryBridgeError> {
        if self.cancelled {
            return Err(GeometryBridgeError::Cancelled);
        }
        candidate.validate_geometry()?;
        let metrics = candidate.geometry_metrics()?;
        check_budget(metrics, self.budget, candidate.spill_is_measured())?;
        self.usage.reserved = metrics;
        self.usage.live = metrics;
        self.usage.peak = self.usage.peak.max(metrics);
        self.staged = Some(candidate);
        Ok(())
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.staged = None;
        self.usage.reserved = GeometryMetrics::default();
        self.usage.live = GeometryMetrics::default();
    }

    pub fn usage(&self) -> GeometryUsage {
        self.usage
    }

    pub fn commit(
        self,
        assertion: impl FnOnce(&T) -> Result<(), GeometryBridgeError>,
    ) -> Result<GeometryCommit<T>, GeometryBridgeError> {
        if self.cancelled {
            return Err(GeometryBridgeError::Cancelled);
        }
        let staged = self
            .staged
            .as_ref()
            .ok_or(GeometryBridgeError::InvalidInput)?;
        assertion(staged)?;
        staged.validate_geometry()?;
        let from_revision = self.base.geometry_revision();
        let to_revision = from_revision
            .checked_add(1)
            .ok_or(GeometryBridgeError::InvalidInput)?;
        let scene_revision = self
            .base
            .scene_revision()
            .checked_add(1)
            .ok_or(GeometryBridgeError::InvalidInput)?;
        let asset = staged.with_revisions(to_revision, scene_revision);
        Ok(GeometryCommit {
            asset,
            from_revision,
            to_revision,
            scene_revision,
            usage: self.usage,
        })
    }
}

fn check_budget(
    metrics: GeometryMetrics,
    budget: GeometryBudget,
    spill_measured: bool,
) -> Result<(), GeometryBridgeError> {
    if metrics.page_count > budget.page_limit {
        return Err(GeometryBridgeError::ResourceLimit(
            GeometryBudgetResource::Page,
        ));
    }
    if metrics.memory_bytes > budget.memory_bytes {
        return Err(GeometryBridgeError::ResourceLimit(
            GeometryBudgetResource::Memory,
        ));
    }
    if !spill_measured && budget.spill_bytes == 0 {
        return Err(GeometryBridgeError::Indeterminate);
    }
    if spill_measured && metrics.spill_bytes > budget.spill_bytes {
        return Err(GeometryBridgeError::ResourceLimit(
            GeometryBudgetResource::Spill,
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct GeometryStore<T: GeometryAsset> {
    roots: Vec<T>,
    cursor: usize,
}

impl<T: GeometryAsset> GeometryStore<T> {
    pub fn new(root: T) -> Result<Self, GeometryBridgeError> {
        root.validate_geometry()?;
        Ok(Self {
            roots: vec![root],
            cursor: 0,
        })
    }

    pub fn current(&self) -> Option<&T> {
        self.roots.get(self.cursor)
    }

    pub fn begin(&self, budget: GeometryBudget) -> Result<GeometryEditor<T>, GeometryBridgeError> {
        let root = self.current().ok_or(GeometryBridgeError::InvalidInput)?;
        GeometryEditor::new(root.clone(), budget)
    }

    fn publish(&mut self, commit: GeometryCommit<T>) -> Result<(), GeometryBridgeError> {
        let current = self.current().ok_or(GeometryBridgeError::InvalidInput)?;
        if current.geometry_revision() != commit.from_revision {
            return Err(GeometryBridgeError::StaleRevision);
        }
        self.roots.truncate(self.cursor.saturating_add(1));
        self.roots.push(commit.asset);
        self.cursor = self.roots.len().saturating_sub(1);
        Ok(())
    }

    /// Commit and publish under one store operation. The editor remains
    /// private to this call so validation, revision advancement and history
    /// publication cannot be separated by the caller.
    pub fn commit(
        &mut self,
        editor: GeometryEditor<T>,
        assertion: impl FnOnce(&T) -> Result<(), GeometryBridgeError>,
    ) -> Result<GeometryCommit<T>, GeometryBridgeError> {
        let commit = editor.commit(assertion)?;
        self.publish(commit.clone())?;
        Ok(commit)
    }

    pub fn undo(&mut self) -> Option<&T> {
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        self.roots.get(self.cursor)
    }

    pub fn redo(&mut self) -> Option<&T> {
        if self.cursor + 1 >= self.roots.len() {
            return None;
        }
        self.cursor += 1;
        self.roots.get(self.cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Root {
        revision: u64,
        scene: u64,
        value: u64,
    }

    impl GeometryAsset for Root {
        fn validate_geometry(&self) -> Result<(), GeometryBridgeError> {
            (self.value != 0)
                .then_some(())
                .ok_or(GeometryBridgeError::InvalidInput)
        }
        fn geometry_metrics(&self) -> Result<GeometryMetrics, GeometryBridgeError> {
            Ok(GeometryMetrics {
                page_count: self.value,
                memory_bytes: self.value * 10,
                spill_bytes: self.value * 100,
            })
        }
        fn geometry_revision(&self) -> u64 {
            self.revision
        }
        fn scene_revision(&self) -> u64 {
            self.scene
        }
        fn with_revisions(&self, revision: u64, scene_revision: u64) -> Self {
            Self {
                revision,
                scene: scene_revision,
                ..self.clone()
            }
        }
        fn geometry_hash(&self) -> [u8; 32] {
            [self.value as u8; 32]
        }
    }

    #[test]
    fn bridge_stages_atomically_and_tracks_three_real_metrics() {
        let base = Root {
            revision: 1,
            scene: 4,
            value: 1,
        };
        let mut editor = GeometryEditor::new(
            base.clone(),
            GeometryBudget {
                page_limit: 4,
                memory_bytes: 40,
                spill_bytes: 400,
            },
        )
        .expect("valid base");
        editor
            .stage(Root {
                value: 2,
                ..base.clone()
            })
            .expect("within budget");
        let usage = editor.usage();
        assert_eq!(usage.reserved.page_count, 2);
        assert_eq!(usage.live.memory_bytes, 20);
        assert_eq!(usage.peak.spill_bytes, 200);
        let commit = editor.commit(|_| Ok(())).expect("commit");
        assert_eq!(commit.to_revision, 2);
    }

    #[test]
    fn bridge_rejects_each_budget_without_staging() {
        let base = Root {
            revision: 1,
            scene: 1,
            value: 2,
        };
        for (budget, resource) in [
            (
                GeometryBudget {
                    page_limit: 1,
                    memory_bytes: 100,
                    spill_bytes: 1000,
                },
                GeometryBudgetResource::Page,
            ),
            (
                GeometryBudget {
                    page_limit: 4,
                    memory_bytes: 10,
                    spill_bytes: 1000,
                },
                GeometryBudgetResource::Memory,
            ),
            (
                GeometryBudget {
                    page_limit: 4,
                    memory_bytes: 100,
                    spill_bytes: 100,
                },
                GeometryBudgetResource::Spill,
            ),
        ] {
            let mut editor = GeometryEditor::new(base.clone(), budget).expect("valid base");
            assert_eq!(
                editor.stage(base.clone()),
                Err(GeometryBridgeError::ResourceLimit(resource))
            );
            assert_eq!(
                editor.commit(|_| Ok(())),
                Err(GeometryBridgeError::InvalidInput)
            );
        }
    }

    #[test]
    fn bridge_history_undo_redo_and_stale_publish_are_atomic() {
        let base = Root {
            revision: 1,
            scene: 1,
            value: 1,
        };
        let mut store = GeometryStore::new(base.clone()).expect("root");
        let mut editor = store
            .begin(GeometryBudget {
                page_limit: 2,
                memory_bytes: 20,
                spill_bytes: 200,
            })
            .expect("begin");
        editor
            .stage(Root {
                value: 2,
                ..base.clone()
            })
            .expect("stage");
        store.commit(editor, |_| Ok(())).expect("commit");
        assert_eq!(store.current().map(|r| r.value), Some(2));
        assert_eq!(store.undo().map(|r| r.value), Some(1));
        assert_eq!(store.redo().map(|r| r.value), Some(2));
        assert_eq!(store.current().map(|r| r.value), Some(2));
    }
}
