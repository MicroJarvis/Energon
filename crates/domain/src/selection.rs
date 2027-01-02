//! Snapshot-bound, read-only selection. Use `at` for a store root, `new` for
//! an unpublished scene. Indexes borrow their input. They cannot be retargeted
//! and frozen results never retain any asset pages. Always resolve against
//! the intended entry snapshot and include its revision in the transaction.
//!
//! World-space points are canonical metres, including any import origin
//! shift. Screen IDs come from a caller's explicit visibility pass.
//! No global "current selection", automatic re-query or domain conversion.

pub(crate) mod geometry;
mod lineage;
mod query;
mod rebind;
pub use lineage::Lineage;
pub(crate) use lineage::Transition;
#[cfg(test)]
mod tests;

pub use energon_core::{
    Handle as ObjectHandle,
    selection::{Domain, SetOp},
};
pub use query::{Attribute, Channel, Comparison, Predicate};
pub use rebind::{Mapping, Rebound};

use crate::mesh::features::FeatureGraph;
use crate::{Gaussians, Mesh, Object, Scene};
use energon_core::{ActiveRows, StorageError, selection::Members, transaction::Root};
use std::{
    cell::OnceCell,
    sync::atomic::{AtomicU64, Ordering},
};

/// Content tickets distinguish independent mutations of cloned scene roots.
/// History can restore the same content with a *new* published object rev.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    data: u64,
    topology: u64,
}

fn ticket() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .expect("asset revision exhausted")
}

impl Stamp {
    pub(crate) fn new() -> Self {
        let data = ticket();
        Self {
            data,
            topology: data,
        }
    }
    pub(crate) fn edit(&mut self) {
        self.data = ticket();
    }
    pub(crate) fn topology_changed(&mut self) {
        *self = Self::new();
    }

    pub(crate) const fn revisions(self) -> (u64, u64) {
        (self.data, self.topology)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionError {
    Storage(StorageError),
    InvalidDomain,
    InvalidPredicate,
    MissingAttribute,
    InvalidValue,
    StaleSelection,
    StaleTopology,
    StaleView,
    StaleRev,
    /// A one-to-one correspondence was not proved. Require a new preview.
    AmbiguousMapping,
    EmptySelection,
}

impl From<StorageError> for SelectionError {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}

type Result<T> = std::result::Result<T, SelectionError>;

/// Use the same closed-boundary test for selection and hard cropping.
pub(crate) fn closed_box(
    lo: [f64; 3],
    hi: [f64; 3],
) -> Result<impl Fn([f64; 3], [f64; 3]) -> bool> {
    let bounds = geometry::Bounds { lo, hi };
    if !bounds.valid() {
        return Err(SelectionError::InvalidPredicate);
    }
    Ok(move |point, shift| geometry::Shape::Box(bounds).contains(point, shift))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub object: ObjectHandle,
    pub rev: u64,
    pub topology_rev: u64,
    pub domain: Domain,
    session: Option<u64>,
    data: u64,
    splat_family: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub camera: u64,
    pub view_rev: u64,
    pub layer: u64,
    pub depth_policy: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Screen {
    view: View,
    occluders: Vec<(ObjectHandle, u64)>,
}

#[derive(Debug, Clone)]
pub struct FrozenSelection {
    binding: Binding,
    mesh_revision: u64,
    screen: Option<Screen>,
    members: Members,
    predicate: Option<Predicate>,
    feature_graph_revision: Option<u64>,
    feature_graph_hash: Option<[u8; 32]>,
}

impl FrozenSelection {
    pub(crate) fn matches_mesh(&self, mesh: &Mesh) -> bool {
        (self.binding.data, self.binding.topology_rev) == mesh.stamp.revisions()
    }

    /// Return both terms of a fraction from the same mesh version.
    pub fn mesh_counts(&self, mesh: &Mesh) -> Result<(usize, usize)> {
        if !self.matches_mesh(mesh) {
            return Err(SelectionError::StaleSelection);
        }
        let rows = match self.binding.domain {
            Domain::Vertex => mesh.vertices(),
            Domain::Face => mesh.faces(),
            _ => return Err(SelectionError::InvalidDomain),
        };
        Ok((self.members.len(), rows.count()?))
    }

    pub fn binding(&self) -> Binding {
        self.binding
    }
    pub fn mesh_revision(&self) -> u64 {
        self.mesh_revision
    }

    pub fn with_mesh_revision(mut self, revision: u64) -> Self {
        self.mesh_revision = revision;
        self
    }
    pub fn view(&self) -> Option<View> {
        self.screen.as_ref().map(|s| s.view)
    }
    /// Return the pinned occluders for the adapter's read-only visibility
    /// validation. The handles and revisions remain snapshot-bound.
    pub fn occluders(&self) -> Option<Vec<(ObjectHandle, u64)>> {
        self.screen.as_ref().map(|screen| screen.occluders.clone())
    }
    /// Original query for inspection. Explicit IDs and derived sets have no dynamic predicate.
    pub fn predicate(&self) -> Option<&Predicate> {
        self.predicate.as_ref()
    }
    /// Original preview, even after edits. Use SelectionIndex::resolve for writes.
    pub fn members(&self) -> &Members {
        &self.members
    }

    /// Validate the immutable data and topology tickets captured by this
    /// selection against the exact triangle mesh used by a quad conversion.
    /// This keeps stale selection rejection in one place instead of letting a
    /// conversion inspect only the topology ticket.
    pub fn validate_mesh(&self, mesh: &Mesh) -> Result<()> {
        if self.binding.domain != Domain::Face
            || self.mesh_revision != mesh.stamp.data
            || !self.matches_mesh(mesh)
        {
            return Err(SelectionError::StaleSelection);
        }
        for row in self.members.iter() {
            if row as usize >= mesh.columns().corner_vertices.len() / 3
                || !mesh.faces().is_active(row)?
            {
                return Err(SelectionError::StaleSelection);
            }
        }
        Ok(())
    }

    /// Bind the exact FeatureGraph provenance during preview. A selector using
    /// a different graph revision or hash must reject the selection as stale.
    pub fn with_feature_graph(self, graph: &FeatureGraph) -> Self {
        self.with_feature_graph_provenance(graph.revision, graph.graph_hash())
    }

    pub fn with_feature_graph_provenance(mut self, revision: u64, hash: [u8; 32]) -> Self {
        self.feature_graph_revision = Some(revision);
        self.feature_graph_hash = Some(hash);
        self
    }

    /// Bind a FeatureGraph hash during preview. Callers that use this legacy
    /// helper must also bind its revision with `with_feature_graph_provenance`.
    pub fn with_feature_graph_hash(mut self, hash: [u8; 32]) -> Self {
        self.feature_graph_hash = Some(hash);
        self
    }

    pub fn with_feature_graph_revision(mut self, revision: u64) -> Self {
        self.feature_graph_revision = Some(revision);
        self
    }

    pub fn feature_graph_revision(&self) -> Option<u64> {
        self.feature_graph_revision
    }

    pub fn feature_graph_hash(&self) -> Option<[u8; 32]> {
        self.feature_graph_hash
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
    RequireNonEmpty,
    AllowEmptyColorEdit,
}

#[derive(Debug)]
pub enum Target<'a> {
    Members(&'a Members),
    Unchanged,
}

pub struct SelectionIndex<'a> {
    scene: &'a Scene,
    root: Option<&'a Root<Mesh, Gaussians>>,
    object: &'a Object<Mesh, Gaussians>,
    binding: Binding,
    screen: Option<Screen>,
    rows: &'a ActiveRows,
    limit: u32,
    components: OnceCell<Vec<u32>>,
    pages: query::Pages,
    feature_graph: Option<(u64, [u8; 32])>,
}

impl<'a> SelectionIndex<'a> {
    pub fn new(scene: &'a Scene, id: ObjectHandle, domain: Domain) -> Result<Self> {
        Self::from_object(scene, id, domain, scene.get(id)?)
    }

    fn from_object(
        scene: &'a Scene,
        id: ObjectHandle,
        domain: Domain,
        object: &'a Object<Mesh, Gaussians>,
    ) -> Result<Self> {
        let (stamp, rows, count) = match (object, domain) {
            (Object::Mesh(m), Domain::Vertex | Domain::Component) => {
                (m.stamp, m.vertices(), m.columns().positions[0].len())
            }
            (Object::Mesh(m), Domain::Face) => {
                (m.stamp, m.faces(), m.columns().corner_vertices.len() / 3)
            }
            (Object::Gaussians(g), Domain::Gaussian) => {
                (g.stamp, g.active(), g.columns().opacity_logits.len())
            }
            _ => return Err(SelectionError::InvalidDomain),
        };
        Ok(Self {
            scene,
            root: None,
            object,
            rows,
            limit: count as u32,
            binding: Binding {
                object: id,
                rev: stamp.data,
                topology_rev: stamp.topology,
                domain,
                session: None,
                data: stamp.data,
                splat_family: match object {
                    Object::Gaussians(g) => Some(g.family),
                    _ => None,
                },
            },
            screen: None,
            components: OnceCell::new(),
            pages: query::Pages::default(),
            feature_graph: None,
        })
    }

    pub fn at(root: &'a Root<Mesh, Gaussians>, id: ObjectHandle, domain: Domain) -> Result<Self> {
        let mut index = Self::new(root.state().objects(), id, domain)?;
        index.binding.session = Some(root.session_id());
        index.root = Some(root);
        index.binding.rev = index.revision(id)?;
        Ok(index)
    }

    pub fn preview_mesh_draft(
        &self,
        mesh: &Mesh,
        predicate: &Predicate,
    ) -> Result<FrozenSelection> {
        self.with_mesh_draft(mesh, |draft| draft.preview(predicate))
    }

    /// Preview, validate or rebind against the exact working copy. Preserve
    /// the published read dependencies, including any view and occluders,
    /// but derive rows, data and topology tickets from the draft.
    pub fn with_mesh_draft<T>(
        &self,
        mesh: &Mesh,
        query: impl FnOnce(&mut SelectionIndex<'_>) -> Result<T>,
    ) -> Result<T> {
        if !matches!(self.object, Object::Mesh(_)) {
            return Err(SelectionError::InvalidPredicate);
        }
        self.with_draft(Object::Mesh(mesh.clone()), query)
    }
    pub fn with_gaussian_draft<T>(
        &self,
        g: &Gaussians,
        query: impl FnOnce(&mut SelectionIndex<'_>) -> Result<T>,
    ) -> Result<T> {
        if !matches!(self.object, Object::Gaussians(_)) {
            return Err(SelectionError::InvalidPredicate);
        }
        self.with_draft(Object::Gaussians(g.clone()), query)
    }
    fn with_draft<T>(
        &self,
        object: Object<Mesh, Gaussians>,
        query: impl FnOnce(&mut SelectionIndex<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut index = SelectionIndex::from_object(
            self.scene,
            self.binding.object,
            self.binding.domain,
            &object,
        )?;
        index.binding.session = self.binding.session;
        index.binding.rev = self.binding.rev;
        index.root = self.root;
        index.screen.clone_from(&self.screen);
        index.feature_graph = self.feature_graph;
        query(&mut index)
    }

    pub fn binding(&self) -> Binding {
        self.binding
    }

    pub fn with_feature_graph(&mut self, graph: &FeatureGraph) -> &mut Self {
        self.feature_graph = Some((graph.revision, graph.graph_hash()));
        self
    }

    fn revision(&self, id: ObjectHandle) -> Result<u64> {
        if let Some(root) = self.root {
            return root
                .state()
                .metadata(id)
                .map(|m| m.rev)
                .ok_or(SelectionError::StaleRev);
        }
        Ok(match self.scene.get(id)? {
            Object::Mesh(m) => m.stamp.data,
            Object::Gaussians(g) => g.stamp.data,
        })
    }

    /// Pin every additional visibility input. A changed camera, viewport,
    /// layer, depth policy or occluder invalidates even an explicit rebind.
    pub fn with_view(mut self, view: View, occluders: &[ObjectHandle]) -> Result<Self> {
        let occluders = occluders
            .iter()
            .map(|&id| Ok((id, self.revision(id)?)))
            .collect::<Result<_>>()?;
        self.screen = Some(Screen { view, occluders });
        Ok(self)
    }

    pub fn explicit(&self, ids: impl IntoIterator<Item = u32>) -> Result<FrozenSelection> {
        let members = Members::ordered(self.limit, ids)?;
        for id in members.iter() {
            self.require_active(id)?;
        }
        Ok(self.freeze(members, None))
    }

    fn freeze(&self, members: Members, predicate: Option<Predicate>) -> FrozenSelection {
        FrozenSelection {
            binding: self.binding,
            mesh_revision: self.binding.data,
            screen: self.screen.clone(),
            members,
            predicate,
            feature_graph_revision: self.feature_graph.map(|(revision, _)| revision),
            feature_graph_hash: self.feature_graph.map(|(_, hash)| hash),
        }
    }

    fn require_active(&self, row: u32) -> Result<()> {
        self.rows.require_active(row)?;
        if self.binding.domain == Domain::Component && self.component(row)? != row {
            return Err(SelectionError::Storage(StorageError::InactiveRow));
        }
        Ok(())
    }

    fn check_scope(&self, s: &FrozenSelection) -> Result<()> {
        if s.binding.object != self.binding.object || s.binding.session != self.binding.session {
            return Err(SelectionError::StaleSelection);
        }
        if s.binding.domain != self.binding.domain {
            return Err(SelectionError::InvalidDomain);
        }
        if s.view() != self.screen.as_ref().map(|v| v.view) {
            return Err(SelectionError::StaleView);
        }
        if s.screen != self.screen {
            return Err(SelectionError::StaleRev);
        }
        Ok(())
    }

    // A matching topology ticket proves stable IDs. Also check each
    // selected mesh row before using that proof on a working version.
    fn check_mesh_members(&self, s: &FrozenSelection) -> Result<()> {
        if matches!(self.object, Object::Mesh(_)) {
            for row in s.members.iter() {
                if row >= self.limit || !self.rows.is_active(row)? {
                    return Err(SelectionError::AmbiguousMapping);
                }
            }
        }
        Ok(())
    }

    pub fn validate<'s>(&self, s: &'s FrozenSelection) -> Result<&'s Members> {
        self.check_scope(s)?;
        if s.binding.topology_rev != self.binding.topology_rev {
            return Err(SelectionError::StaleTopology);
        }
        if s.binding != self.binding {
            return Err(SelectionError::StaleSelection);
        }
        self.check_mesh_members(s)?;
        Ok(&s.members)
    }

    pub fn resolve<'s>(&self, s: &'s FrozenSelection, write: Write) -> Result<Target<'s>> {
        let rows = self.validate(s)?;
        if write == Write::AllowEmptyColorEdit && self.binding.domain != Domain::Gaussian {
            return Err(SelectionError::InvalidDomain);
        }
        if !rows.is_empty() {
            return Ok(Target::Members(rows));
        }
        match write {
            Write::AllowEmptyColorEdit => Ok(Target::Unchanged),
            Write::RequireNonEmpty => Err(SelectionError::EmptySelection),
        }
    }

    pub fn combine(
        &self,
        left: &FrozenSelection,
        op: SetOp,
        right: &FrozenSelection,
    ) -> Result<FrozenSelection> {
        let members = self
            .validate(left)?
            .combine(op, self.validate(right)?, self.limit)?;
        Ok(self.freeze(members, None))
    }

    fn component(&self, vertex: u32) -> Result<u32> {
        let Object::Mesh(mesh) = self.object else {
            unreachable!()
        };
        if let Some(ids) = self.components.get() {
            return Ok(ids[vertex as usize]);
        }
        let ids = components(mesh)?;
        Ok(self.components.get_or_init(|| ids)[vertex as usize])
    }
}

fn components(mesh: &Mesh) -> std::result::Result<Vec<u32>, StorageError> {
    fn find(parent: &mut [u32], mut v: u32) -> u32 {
        while parent[v as usize] != v {
            parent[v as usize] = parent[parent[v as usize] as usize];
            v = parent[v as usize];
        }
        v
    }
    let mut parent: Vec<_> = (0..mesh.columns().positions[0].len() as u32).collect();
    for f in mesh.faces().iter()? {
        let [a, b, c] = mesh.triangle(f)?;
        for v in [b, c] {
            let x = find(&mut parent, a);
            let y = find(&mut parent, v);
            parent[x.max(y) as usize] = x.min(y);
        }
    }
    for v in mesh.vertices().iter()? {
        find(&mut parent, v);
    }
    Ok(parent)
}
