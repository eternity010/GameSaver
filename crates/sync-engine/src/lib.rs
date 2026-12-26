pub mod baidu;
pub mod body_ext;
pub mod crypto;
pub mod dag;
pub mod error;
pub mod pack;
pub mod storage;

pub use baidu::{
    build_baidu_authorize_url, exchange_baidu_oauth_code, refresh_baidu_oauth_token,
    BaiduAdapterConfig, BaiduNetdiskStorage, BaiduOAuthToken, BaiduTokenRefreshCallback,
    DEFAULT_BAIDU_OAUTH_BASE, DEFAULT_BAIDU_REDIRECT_URI,
};
pub use body_ext::{BodyExclusionProvider, VaultBodyExclusionProvider};
pub use crypto::{
    hex_decode, hex_encode, AeadCodec, KdfParams, KeyEnvelope, MasterKey, PayloadCodec, PlainCodec,
    RecoveryKey, RepoMetadata, GSEC_CIPHER_CHACHA20_POLY1305, GSEC_FORMAT_VERSION, GSEC_MAGIC,
};
#[cfg(windows)]
pub use crypto::{dpapi_seal, dpapi_unseal};
pub use dag::{
    init_or_open_remote_repo, unlock_remote_with_recovery_key, BootstrapGameTarget,
    BootstrapOptions, BootstrapReport, ConflictComparisonView, ConflictResolutionChoice,
    ConflictResolutionResult, DagRelation, DeviceIdentity, ImportCatalogGameReport,
    MergedRemoteCatalogGame, RemoteBranchRef, RemoteCatalogDeviceDoc, RemoteCatalogGameEntry,
    RemoteRepoHandle, SyncCoordinator, SyncExecutionOutcome, SyncExecutionReport,
    SyncStageProgressFn, SyncStatusReport,
};
pub use error::SyncError;
pub use pack::{
    build_packs, decode_pack_index, encode_pack_index, verify_and_unpack_all, BuiltPack, PackIndex,
    PackIndexEntry, PackInputEntry, UnpackedObject, GSPK_FORMAT_VERSION, GSPK_MAGIC,
};
pub use storage::{
    CancelFlag, FaultInjectableMemoryStorage, FileTransferOptions, MultipartResumeState,
    OpenDalDriverConfig, OpenDalStorage, RemoteCapabilities, RemoteEntry, RemoteStorage,
    ResumeCheckpointFn, TransferProgressFn, DEFAULT_TARGET_PACK_BYTES,
};
