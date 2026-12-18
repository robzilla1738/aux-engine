//! Generation-carrying identifiers for the host contract.
//!
//! Every handle a host holds is a value, never a pointer and never a borrow of
//! engine state. A handle is only accepted while its generation still matches
//! the live slot, so a destroyed or replaced view can never be addressed
//! through a stale value.
//!
//! Spec: Aux Engine SPEC §21 (`Engine`/`StoragePartition`/`WebView` handles);
//! `docs/ROADMAP-EXECUTION-GRAPH.md` contract row "Engine → Partition → View"
//! (stable handles with generation numbers, one owner per mutable document,
//! revocation on destroy or replace).

/// Generation of one partition slot.
///
/// Generations start at `1`, increase monotonically for the lifetime of the
/// [`Host`](super::Host), and are never reused. `0` is reserved for "no slot".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartitionGeneration(u32);

impl PartitionGeneration {
    /// Wraps a raw generation. `0` never matches a live slot.
    #[must_use]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Raw generation number.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Generation of one view slot.
///
/// Like [`PartitionGeneration`], generations are monotonic for the host's
/// lifetime, so "destroy then recreate in the same slot" invalidates every
/// previously issued handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewGeneration(u32);

impl ViewGeneration {
    /// Wraps a raw generation. `0` never matches a live slot.
    #[must_use]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Raw generation number.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Identity of one partition slot inside a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartitionId(u32);

impl PartitionId {
    /// Wraps a raw slot index.
    #[must_use]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Raw slot index.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Identity of one view slot inside a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewId(u32);

impl ViewId {
    /// Wraps a raw slot index.
    #[must_use]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Raw slot index.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Identity of one submitted command.
///
/// Command IDs are host-unique and never reused, which is what lets a late
/// completion be recognised instead of being applied to a newer document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommandId(u64);

impl CommandId {
    /// Wraps a raw command number. `0` is reserved for "no command".
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw command number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identity of one navigation (minted per accepted navigation request).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NavigationId(u64);

impl NavigationId {
    /// Wraps a raw navigation number.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw navigation number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identity of one prompt or download request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PromptId(u64);

impl PromptId {
    /// Wraps a raw request number.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw request number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identity of one download request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DownloadId(u64);

impl DownloadId {
    /// Wraps a raw request number.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw request number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identity of one script task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(u64);

impl TaskId {
    /// Wraps a raw task number.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw task number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identity of one layout pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LayoutId(u64);

impl LayoutId {
    /// Wraps a raw layout number.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw layout number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identity of one presentation (the frame is on screen at this point).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PresentationId(u64);

impl PresentationId {
    /// Wraps a raw presentation number.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw presentation number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identity of one submitted frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameId(u64);

impl FrameId {
    /// Wraps a raw frame number. `0` is reserved for "no frame".
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw frame number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Generation of one surface binding.
///
/// Every bind, reattach, and resize mints a new generation. Frames carry the
/// generation they were produced for, so a frame from a superseded binding is
/// rejected as stale instead of being presented against a newer geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceGeneration(u64);

impl SurfaceGeneration {
    /// Wraps a raw generation. `0` means "never bound".
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw generation number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Whether this is the "never bound" value.
    #[must_use]
    pub const fn is_unbound(self) -> bool {
        self.0 == 0
    }
}

/// Handle to one storage partition.
///
/// The handle is `Copy` and survives moving it between host-side structures,
/// but not the destruction of the partition it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartitionHandle {
    id: PartitionId,
    generation: PartitionGeneration,
    scope: StorageScope,
}

impl PartitionHandle {
    /// Builds a handle from its parts.
    #[must_use]
    pub const fn new(
        id: PartitionId,
        generation: PartitionGeneration,
        scope: StorageScope,
    ) -> Self {
        Self {
            id,
            generation,
            scope,
        }
    }

    /// Slot identity.
    #[must_use]
    pub const fn id(self) -> PartitionId {
        self.id
    }

    /// Storage scope this partition was minted with.
    #[must_use]
    pub const fn scope(self) -> StorageScope {
        self.scope
    }

    /// Generation this handle was minted for.
    #[must_use]
    pub const fn generation(self) -> PartitionGeneration {
        self.generation
    }
}

/// Handle to one view, plus the partition that owns it and a view generation.
///
/// `partition_generation` is carried too: destroying and reminting a partition
/// also revokes every view handle minted under the old partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewHandle {
    partition: PartitionId,
    partition_generation: PartitionGeneration,
    view: ViewId,
    generation: ViewGeneration,
}

impl ViewHandle {
    /// Builds a handle from its parts.
    #[must_use]
    pub const fn new(partition: PartitionHandle, view: ViewId, generation: ViewGeneration) -> Self {
        Self {
            partition: partition.id(),
            partition_generation: partition.generation(),
            view,
            generation,
        }
    }

    /// Owning partition slot.
    #[must_use]
    pub const fn partition_id(self) -> PartitionId {
        self.partition
    }

    /// Owning partition generation.
    #[must_use]
    pub const fn partition_generation(self) -> PartitionGeneration {
        self.partition_generation
    }

    /// View slot identity.
    #[must_use]
    pub const fn view_id(self) -> ViewId {
        self.view
    }

    /// View generation last observed by the holder.
    #[must_use]
    pub const fn generation(self) -> ViewGeneration {
        self.generation
    }

    /// Same view, newer generation (used after an explicit replacement).
    #[must_use]
    pub const fn with_generation(self, generation: ViewGeneration) -> Self {
        Self { generation, ..self }
    }
}

/// Where a partition's storage lives.
///
/// Normal and ephemeral storage are separate namespaces by construction: the
/// scope is part of every [`StorageKey`], so a persistent and an ephemeral
/// partition never share a key even when their names match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StorageScope {
    /// Survives process exit (normal browsing).
    Persistent,
    /// Released with the partition (private windows, one-shot automation).
    Ephemeral,
}

impl StorageScope {
    /// One-word label for traces and diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Persistent => "persistent",
            Self::Ephemeral => "ephemeral",
        }
    }
}

/// One namespaced storage key inside a partition.
///
/// The host passes this to whatever disk, cache, or cookie store it wires up
/// later; the engine never lets two partitions collide.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StorageKey {
    scope: StorageScope,
    partition: PartitionId,
    namespace: String,
}

impl StorageKey {
    /// Scope of the owning partition.
    #[must_use]
    pub const fn scope(&self) -> StorageScope {
        self.scope
    }

    /// Owning partition slot.
    #[must_use]
    pub const fn partition(&self) -> PartitionId {
        self.partition
    }

    /// Caller-supplied namespace (cookies, local storage, cache, …).
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Stable `scope://partition/namespace` form.
    #[must_use]
    pub fn to_key_string(&self) -> String {
        format!(
            "{}://{}/{}",
            self.scope.label(),
            self.partition.raw(),
            self.namespace
        )
    }
}

impl std::fmt::Display for StorageKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.to_key_string())
    }
}

impl PartitionHandle {
    /// Builds the storage key `namespace` for this partition.
    #[must_use]
    pub fn storage_key(&self, namespace: &str) -> StorageKey {
        StorageKey {
            scope: self.scope,
            partition: self.id,
            namespace: namespace.to_owned(),
        }
    }
}
