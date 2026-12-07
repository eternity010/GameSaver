mod common;

use common::mock_baidu::{FailingHostServer, FaultAction, MockBaiduServer, TempDir};
use gamesaver_next_lib::{
    repositories::{BaiduConfig, BaiduConfigRepository},
    services::{BaiduNetdiskClient, BaiduToken, RemoteFile},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn deterministic_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| seed.wrapping_add((i.wrapping_mul(31) ^ (i >> 7)) as u8))
        .collect()
}

#[test]
fn multi_chunk_upload_and_download_round_trip_verifies_sha256_and_progress() {
    let server = MockBaiduServer::start();
    let dir = TempDir::new("baidu-roundtrip");
    let client = server.client(dir.join("app-data"));

    // > 4 MiB so BaiduNetdiskClient splits into 2 chunks (partseq 0 and 1).
    let payload = deterministic_bytes(4 * 1024 * 1024 + 128 * 1024, 0x2A);
    let expected_sha = sha256_hex(&payload);
    let source_path = dir.join("source-package.zip");
    fs::write(&source_path, &payload).expect("write source package");

    let remote_dir = "/apps/GameSaver/games/sample/body";
    let remote_path = format!("{remote_dir}/package-v1.zip");
    client.ensure_directory(remote_dir).expect("ensure_directory");

    let progress_messages = Mutex::new(Vec::<String>::new());
    let uploaded = client
        .upload_file(&source_path, &remote_path, Some(&expected_sha), |_, msg| {
            progress_messages.lock().unwrap().push(msg.to_string());
            true
        })
        .expect("upload_file");

    assert_eq!(uploaded.path, remote_path);
    assert_eq!(uploaded.size, payload.len() as u64);
    assert!(uploaded.fs_id > 0);
    assert!(uploaded.server_mtime.is_some());
    assert_eq!(
        server
            .request_count(|r| r.path == "/rest/2.0/pcs/superfile2"),
        2,
        "4 MiB + 128 KiB file should upload in exactly 2 superfile2 chunks"
    );
    let stored = server.get_file(&remote_path).expect("remote file stored");
    assert_eq!(stored.bytes, payload);

    let listed = client
        .list_if_exists(remote_dir)
        .expect("list_if_exists")
        .expect("directory should exist");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, remote_path);
    assert_eq!(listed[0].fs_id, uploaded.fs_id);

    let download_dir = dir.join("downloads");
    let download_path = download_dir.join("downloaded-package.zip");
    let downloaded_sha = client
        .download_file(&uploaded, &download_path, |_, _| true)
        .expect("download_file");
    assert_eq!(downloaded_sha, expected_sha);
    assert_eq!(fs::read(&download_path).expect("read downloaded"), payload);

    let leftovers: Vec<_> = fs::read_dir(&download_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains(".download-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "download should leave no .download-tmp files");
}

#[test]
fn upload_fails_over_to_backup_host_when_primary_host_errors() {
    let server = MockBaiduServer::start();
    let failing_primary = FailingHostServer::start(503);
    server.set_locate_servers(
        vec![failing_primary.base_url().to_string()],
        vec![server.base_url().to_string()],
    );

    let dir = TempDir::new("baidu-failover");
    let client = server.client(dir.join("app-data"));

    // 2 chunks (> 4 MiB) so failover promotes the backup node for subsequent chunks and messages.
    let payload = deterministic_bytes(4 * 1024 * 1024 + 64 * 1024, 0x55);
    let source_path = dir.join("failover.zip");
    fs::write(&source_path, &payload).expect("write source");

    let remote_path = "/apps/GameSaver/saves/failover-game/v1.zip";
    client
        .ensure_directory("/apps/GameSaver/saves/failover-game")
        .expect("ensure dir");

    let messages = Mutex::new(Vec::<String>::new());
    let uploaded = client
        .upload_file(&source_path, remote_path, None, |_, msg| {
            messages.lock().unwrap().push(msg.to_string());
            true
        })
        .expect("upload should succeed via backup host");

    assert_eq!(uploaded.size, payload.len() as u64);
    assert!(
        failing_primary.hit_count() >= 1,
        "primary failing host should have been attempted first"
    );
    assert_eq!(
        server.get_file(remote_path).expect("stored bytes").bytes,
        payload
    );
    let all_messages = messages.into_inner().unwrap();
    assert!(
        all_messages.iter().any(|m| m.contains("备用节点 2/2")),
        "progress messages should indicate failover to backup node 2/2, got: {all_messages:?}"
    );
}

#[test]
fn expired_token_triggers_oauth_refresh_and_persists_new_token() {
    let server = MockBaiduServer::start();
    server.require_tokens(
        &["fresh-access-token"],
        &[("valid-refresh-token", "fresh-access-token", 7200)],
    );
    server.set_quota(10_000, 2_500, 7_500, false);

    let dir = TempDir::new("baidu-oauth-refresh");
    let app_data = dir.join("app-data");
    fs::create_dir_all(&app_data).unwrap();

    BaiduConfigRepository::update(&app_data, |_| {
        Ok(BaiduConfig {
            app_key: "test-app-key".to_string(),
            secret_key: "test-secret-key".to_string(),
            auto_sync_save: true,
            auto_upload_body: false,
            check_cloud_save_on_launch: true,
            cloud_save_keep_limit: 10,
        })
    })
    .expect("save baidu config");

    let future_expires_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 60 * 60 * 1000;
    BaiduNetdiskClient::store_configured_token(
        &app_data,
        BaiduToken {
            access_token: "stale-access-token".to_string(),
            expires_at: Some(future_expires_ms),
            refresh_token: Some("valid-refresh-token".to_string()),
        },
    )
    .expect("store configured token");

    let client = BaiduNetdiskClient::load_configured_with_endpoints(&app_data, server.endpoints())
        .expect("load configured client");

    // First API call sends stale-access-token -> server returns errno 111 -> client refreshes via
    // /oauth/2.0/token, persists fresh token, and replays quota request successfully.
    let quota = client.quota().expect("quota after automatic refresh");
    assert_eq!(quota.total, 10_000);
    assert_eq!(quota.used, 2_500);
    assert_eq!(quota.free, 7_500);
    assert_eq!(
        server.request_count(|r| r.path == "/oauth/2.0/token"),
        1,
        "OAuth token endpoint should be called once"
    );

    // Loading a second client from disk should reuse the persisted refreshed token without calling OAuth again.
    let second_client =
        BaiduNetdiskClient::load_configured_with_endpoints(&app_data, server.endpoints())
            .expect("load second client from persisted token");
    let quota2 = second_client.quota().expect("second client quota");
    assert_eq!(quota2.free, 7_500);
    assert_eq!(
        server.request_count(|r| r.path == "/oauth/2.0/token"),
        1,
        "persisted refreshed token should avoid a second OAuth call"
    );
}

#[test]
fn list_paginates_across_multiple_pages_and_missing_dir_returns_none() {
    let server = MockBaiduServer::start();
    server.set_page_size(2);
    for idx in 1..=5 {
        server.seed_file(
            &format!("/apps/GameSaver/saves/paginated/v{idx}.zip"),
            format!("payload-{idx}").into_bytes(),
        );
    }

    let dir = TempDir::new("baidu-pagination");
    let client = server.client(dir.join("app-data"));

    let files = client
        .list_if_exists("/apps/GameSaver/saves/paginated")
        .expect("list paginated")
        .expect("directory exists");
    assert_eq!(files.len(), 5);
    assert_eq!(
        server.request_count(|r| r.path == "/rest/2.0/xpan/file"
            && r.query.get("method").map(String::as_str) == Some("list")),
        3,
        "5 items with page_size=2 should issue 3 list page requests"
    );

    let missing = client
        .list_if_exists("/apps/GameSaver/saves/non-existent-game")
        .expect("missing dir should not error");
    assert!(missing.is_none());
}

#[test]
fn truncated_download_fails_and_cleans_up_temporary_file() {
    let server = MockBaiduServer::start();
    let payload = deterministic_bytes(64 * 1024, 0x7F);
    let stored = server.seed_file("/apps/GameSaver/saves/trunc/v1.zip", payload.clone());
    server.inject_fault("/dlink/", 1, FaultAction::TruncateDownload(1024));

    let dir = TempDir::new("baidu-truncated-download");
    let client = server.client(dir.join("app-data"));
    let target_dir = dir.join("out");
    let target = target_dir.join("v1.zip");

    let remote = RemoteFile {
        path: "/apps/GameSaver/saves/trunc/v1.zip".to_string(),
        fs_id: stored.fs_id,
        size: payload.len() as u64,
        md5: Some(stored.md5.clone()),
        is_dir: false,
        server_mtime: Some(stored.server_mtime),
    };

    let err = client
        .download_file(&remote, &target, |_, _| true)
        .expect_err("truncated download must fail");
    assert!(
        err.contains("大小不匹配") || err.contains("读取百度本体包失败"),
        "unexpected error message: {err}"
    );
    assert!(!target.exists(), "failed download must not commit target file");
    let leftovers: Vec<_> = fs::read_dir(&target_dir)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(
        leftovers.is_empty(),
        "failed download must remove .download-tmp leftovers, found: {leftovers:?}"
    );

    // Retry after fault is consumed should succeed cleanly.
    let sha = client
        .download_file(&remote, &target, |_, _| true)
        .expect("retry download succeeds");
    assert_eq!(sha, sha256_hex(&payload));
    assert_eq!(fs::read(&target).unwrap(), payload);
}

#[test]
fn delete_file_removes_remote_entry_and_quota_returns_values() {
    let server = MockBaiduServer::start();
    server.set_quota(500_000, 120_000, 380_000, true);
    server.seed_file("/apps/GameSaver/saves/del-game/v1.zip", b"hello".to_vec());

    let dir = TempDir::new("baidu-delete-quota");
    let client = server.client(dir.join("app-data"));

    let quota = client.quota().expect("quota");
    assert_eq!(quota.total, 500_000);
    assert_eq!(quota.used, 120_000);
    assert_eq!(quota.free, 380_000);
    assert!(quota.expires_soon);

    assert!(server.file_exists("/apps/GameSaver/saves/del-game/v1.zip"));
    client
        .delete_file("/apps/GameSaver/saves/del-game/v1.zip")
        .expect("delete_file");
    assert!(!server.file_exists("/apps/GameSaver/saves/del-game/v1.zip"));
    let remaining = client
        .list_if_exists("/apps/GameSaver/saves/del-game")
        .expect("list after delete")
        .expect("dir still exists");
    assert!(remaining.is_empty());
}
