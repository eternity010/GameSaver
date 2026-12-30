pub mod cas;
pub mod error;
pub mod manifest;
pub mod registry;
pub mod schema;
pub mod vault;

pub use cas::{
    CasObjectKind, CasStore, ChunkDescriptor, ChunkList, StoredFileResult, StoredObjectMeta,
    FASTCDC_AVG_BYTES, FASTCDC_MAX_BYTES, FASTCDC_MIN_BYTES, INLINE_WHOLE_FILE_MAX,
};
pub use error::VaultError;
pub use manifest::{
    compute_manifest_diff, ManifestFileEntry, ManifestRegistryEntry, ObjectStorageRef,
    SnapshotDiff, SnapshotKind, SnapshotManifest, MANIFEST_FORMAT_VERSION,
};
pub use registry::{
    default_registry_backend, InMemoryRegistryBackend, RegValueKind, RegistryBackend,
    RegistryKeyNode, RegistryTree, RegistryValueItem,
};
#[cfg(windows)]
pub use registry::WindowsRegistryBackend;
pub use vault::{
    BranchInfo, CasImportPin, CommitSnapshotRequest, ConflictMergeRequest, GameRecord, GcReport,
    InstalledBodyMeta, RegisterGameRequest, RestoreReport, RetentionPolicy, RuleSuggestionRecord,
    ScrubReport, SnapshotSummary, SyncRefRecord, SyncRemoteRecord, Vault, WorkspaceDiff,
};
