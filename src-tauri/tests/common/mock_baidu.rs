#![allow(dead_code)]

use gamesaver_next_lib::services::{BaiduEndpoints, BaiduNetdiskClient, BaiduToken};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub enum FaultAction {
    HttpStatus(u16, String),
    JsonBody(Value),
    TruncateDownload(usize),
    DropConnection,
}

#[derive(Debug, Clone)]
struct FaultRule {
    match_substr: String,
    remaining: usize,
    action: FaultAction,
}

#[derive(Debug, Clone)]
pub struct StoredFile {
    pub fs_id: u64,
    pub bytes: Vec<u8>,
    pub md5: String,
    pub server_mtime: u64,
}

#[derive(Debug, Clone)]
struct PendingUpload {
    path: String,
    size: u64,
    block_list: Vec<String>,
    parts: BTreeMap<usize, Vec<u8>>,
}

struct MockBaiduState {
    base_url: String,
    dirs: BTreeSet<String>,
    files: BTreeMap<String, StoredFile>,
    uploads: HashMap<String, PendingUpload>,
    next_fs_id: u64,
    next_mtime: u64,
    next_upload_seq: u64,
    quota: (u64, u64, u64, bool),
    page_size_override: Option<usize>,
    locate_servers: Option<(Vec<String>, Vec<String>)>,
    valid_tokens: Option<HashSet<String>>,
    refresh_tokens: HashMap<String, (String, u64)>,
    faults: Vec<FaultRule>,
    requests: Vec<RecordedRequest>,
}

impl MockBaiduState {
    fn new(base_url: String) -> Self {
        let mut dirs = BTreeSet::new();
        dirs.insert("/".to_string());
        Self {
            base_url,
            dirs,
            files: BTreeMap::new(),
            uploads: HashMap::new(),
            next_fs_id: 1000,
            next_mtime: 1_700_000_000,
            next_upload_seq: 1,
            quota: (100 * 1024 * 1024 * 1024, 1024 * 1024, 99 * 1024 * 1024 * 1024, false),
            page_size_override: None,
            locate_servers: None,
            valid_tokens: None,
            refresh_tokens: HashMap::new(),
            faults: Vec::new(),
            requests: Vec::new(),
        }
    }

    fn ensure_parent_dirs(&mut self, remote_path: &str) {
        let normalized = normalize_remote_path(remote_path);
        let mut current = String::new();
        let parts: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() <= 1 {
            return;
        }
        for segment in &parts[..parts.len() - 1] {
            current.push('/');
            current.push_str(segment);
            self.dirs.insert(current.clone());
        }
    }

    fn put_file(&mut self, remote_path: &str, bytes: Vec<u8>) -> StoredFile {
        let normalized = normalize_remote_path(remote_path);
        self.ensure_parent_dirs(&normalized);
        self.next_fs_id += 1;
        self.next_mtime += 1;
        let stored = StoredFile {
            fs_id: self.next_fs_id,
            md5: format!("{:032x}", simple_digest(&bytes)),
            bytes,
            server_mtime: self.next_mtime,
        };
        self.files.insert(normalized, stored.clone());
        stored
    }

    fn take_fault(&mut self, target: &str) -> Option<FaultAction> {
        for rule in &mut self.faults {
            if rule.remaining > 0 && target.contains(&rule.match_substr) {
                rule.remaining -= 1;
                return Some(rule.action.clone());
            }
        }
        None
    }

    fn check_token(&self, token: Option<&str>) -> bool {
        let Some(valid) = self.valid_tokens.as_ref() else {
            return true;
        };
        token.is_some_and(|value| valid.contains(value))
    }
}

pub struct MockBaiduServer {
    base_url: String,
    addr: std::net::SocketAddr,
    state: Arc<Mutex<MockBaiduState>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockBaiduServer {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local mock baidu listener");
        let addr = listener.local_addr().expect("mock listener local_addr");
        let base_url = format!("http://{addr}");
        let state = Arc::new(Mutex::new(MockBaiduState::new(base_url.clone())));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for stream in listener.incoming() {
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else {
                    continue;
                };
                let conn_state = Arc::clone(&thread_state);
                thread::spawn(move || {
                    let _ = handle_connection(stream, conn_state);
                });
            }
        });

        Self {
            base_url,
            addr,
            state,
            stop,
            handle: Some(handle),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn endpoints(&self) -> BaiduEndpoints {
        BaiduEndpoints::from_single_base(&self.base_url)
    }

    pub fn client(&self, app_data_dir: PathBuf) -> BaiduNetdiskClient {
        BaiduNetdiskClient::with_endpoints(
            BaiduToken {
                access_token: "mock-access-token".to_string(),
                expires_at: None,
                refresh_token: None,
            },
            app_data_dir,
            self.endpoints(),
        )
        .expect("construct mock BaiduNetdiskClient")
    }

    pub fn seed_file(&self, remote_path: &str, bytes: impl Into<Vec<u8>>) -> StoredFile {
        let mut guard = self.state.lock().unwrap();
        guard.put_file(remote_path, bytes.into())
    }

    pub fn overwrite_file_bytes(&self, remote_path: &str, bytes: impl Into<Vec<u8>>) {
        let normalized = normalize_remote_path(remote_path);
        let mut guard = self.state.lock().unwrap();
        guard.next_mtime += 1;
        let next_mtime = guard.next_mtime;
        if let Some(file) = guard.files.get_mut(&normalized) {
            let bytes = bytes.into();
            file.md5 = format!("{:032x}", simple_digest(&bytes));
            file.bytes = bytes;
            file.server_mtime = next_mtime;
        }
    }

    pub fn get_file(&self, remote_path: &str) -> Option<StoredFile> {
        let normalized = normalize_remote_path(remote_path);
        self.state.lock().unwrap().files.get(&normalized).cloned()
    }

    pub fn file_exists(&self, remote_path: &str) -> bool {
        let normalized = normalize_remote_path(remote_path);
        self.state.lock().unwrap().files.contains_key(&normalized)
    }

    pub fn list_all_file_paths(&self) -> Vec<String> {
        self.state.lock().unwrap().files.keys().cloned().collect()
    }

    pub fn set_quota(&self, total: u64, used: u64, free: u64, expire: bool) {
        self.state.lock().unwrap().quota = (total, used, free, expire);
    }

    pub fn set_page_size(&self, size: usize) {
        self.state.lock().unwrap().page_size_override = Some(size.max(1));
    }

    pub fn set_locate_servers(&self, servers: Vec<String>, bak_servers: Vec<String>) {
        self.state.lock().unwrap().locate_servers = Some((servers, bak_servers));
    }

    pub fn require_tokens(&self, valid: &[&str], refresh_map: &[(&str, &str, u64)]) {
        let mut guard = self.state.lock().unwrap();
        guard.valid_tokens = Some(valid.iter().map(|s| (*s).to_string()).collect());
        guard.refresh_tokens = refresh_map
            .iter()
            .map(|(refresh, new_access, expires_in)| {
                ((*refresh).to_string(), ((*new_access).to_string(), *expires_in))
            })
            .collect();
    }

    pub fn inject_fault(&self, match_substr: &str, times: usize, action: FaultAction) {
        self.state.lock().unwrap().faults.push(FaultRule {
            match_substr: match_substr.to_string(),
            remaining: times,
            action,
        });
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn clear_requests(&self) {
        self.state.lock().unwrap().requests.clear();
    }

    pub fn request_count<F>(&self, predicate: F) -> usize
    where
        F: Fn(&RecordedRequest) -> bool,
    {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|req| predicate(req))
            .count()
    }
}

impl Drop for MockBaiduServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// 始终返回指定 HTTP 错误码（默认 503）的轻量故障节点，用于端到端验证主备上传节点 failover。
pub struct FailingHostServer {
    base_url: String,
    addr: std::net::SocketAddr,
    hits: Arc<std::sync::atomic::AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FailingHostServer {
    pub fn start(status_code: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind failing host listener");
        let addr = listener.local_addr().expect("failing host local_addr");
        let base_url = format!("http://{addr}");
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_hits = Arc::clone(&hits);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for stream in listener.incoming() {
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else {
                    continue;
                };
                let hits_clone = Arc::clone(&thread_hits);
                thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    if read_http_request(&mut stream).ok().flatten().is_some() {
                        hits_clone.fetch_add(1, Ordering::SeqCst);
                        let _ = write_response(
                            &mut stream,
                            status_code,
                            "text/plain",
                            b"simulated primary upload host failure",
                        );
                    }
                });
            }
        });

        Self {
            base_url,
            addr,
            hits,
            stop,
            handle: Some(handle),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn hit_count(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for FailingHostServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> Self {
        let unique = format!(
            "gamesaver-itest-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).expect("create integration temp dir");
        Self { path }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn join(&self, relative: &str) -> PathBuf {
        self.path.join(relative)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        for attempt in 0..15 {
            match std::fs::remove_dir_all(&self.path) {
                Ok(()) => return,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) if attempt + 1 < 15 => {
                    thread::sleep(Duration::from_millis(30));
                }
                Err(_) => return,
            }
        }
    }
}

struct HttpRequest {
    method: String,
    raw_target: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn handle_connection(mut stream: TcpStream, state: Arc<Mutex<MockBaiduState>>) -> Result<(), String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let Some(req) = read_http_request(&mut stream)? else {
        return Ok(());
    };

    let fault = {
        let mut guard = state.lock().unwrap();
        guard.requests.push(RecordedRequest {
            method: req.method.clone(),
            path: req.path.clone(),
            query: req.query.clone(),
        });
        guard.take_fault(&req.raw_target)
    };

    if let Some(action) = fault {
        match action {
            FaultAction::DropConnection => return Ok(()),
            FaultAction::HttpStatus(code, text) => {
                return write_response(&mut stream, code, "text/plain", text.as_bytes());
            }
            FaultAction::JsonBody(value) => {
                let bytes = serde_json::to_vec(&value).unwrap();
                return write_response(&mut stream, 200, "application/json", &bytes);
            }
            FaultAction::TruncateDownload(limit) => {
                if req.path.starts_with("/dlink/") {
                    let fs_id: u64 = req
                        .path
                        .trim_start_matches("/dlink/")
                        .parse()
                        .unwrap_or(0);
                    let payload = {
                        let guard = state.lock().unwrap();
                        guard
                            .files
                            .values()
                            .find(|f| f.fs_id == fs_id)
                            .map(|f| f.bytes.clone())
                    };
                    if let Some(bytes) = payload {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let cut = limit.min(bytes.len());
                        let _ = stream.write_all(&bytes[..cut]);
                        let _ = stream.flush();
                        return Ok(());
                    }
                }
            }
        }
    }

    if req.path == "/oauth/2.0/token" {
        return handle_oauth_refresh(&mut stream, &req, &state);
    }

    // Check access_token for all non-OAuth endpoints.
    let token_valid = {
        let guard = state.lock().unwrap();
        guard.check_token(req.query.get("access_token").map(String::as_str))
    };
    if !token_valid {
        if req.path.starts_with("/dlink/") {
            return write_response(&mut stream, 401, "text/plain", b"Unauthorized");
        }
        return write_json(
            &mut stream,
            200,
            &json!({ "errno": 111, "errmsg": "Access token expired" }),
        );
    }

    match req.path.as_str() {
        "/api/quota" => handle_quota(&mut stream, &state),
        "/rest/2.0/xpan/file" => handle_xpan_file(&mut stream, &req, &state),
        "/rest/2.0/pcs/file" => handle_pcs_file(&mut stream, &req, &state),
        "/rest/2.0/pcs/superfile2" => handle_superfile2(&mut stream, &req, &state),
        "/rest/2.0/xpan/multimedia" => handle_multimedia(&mut stream, &req, &state),
        path if path.starts_with("/dlink/") => handle_dlink(&mut stream, &req, &state),
        _ => write_response(&mut stream, 404, "text/plain", b"Not Found"),
    }
}

fn handle_oauth_refresh(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &Arc<Mutex<MockBaiduState>>,
) -> Result<(), String> {
    let refresh_token = req
        .query
        .get("refresh_token")
        .cloned()
        .unwrap_or_default();
    let mut guard = state.lock().unwrap();
    if let Some((new_access, expires_in)) = guard.refresh_tokens.get(&refresh_token).cloned() {
        if let Some(valid) = guard.valid_tokens.as_mut() {
            valid.insert(new_access.clone());
        }
        return write_json(
            stream,
            200,
            &json!({
                "access_token": new_access,
                "refresh_token": refresh_token,
                "expires_in": expires_in
            }),
        );
    }
    write_json(
        stream,
        400,
        &json!({
            "error": "invalid_grant",
            "error_description": "Invalid refresh token"
        }),
    )
}

fn handle_quota(
    stream: &mut TcpStream,
    state: &Arc<Mutex<MockBaiduState>>,
) -> Result<(), String> {
    let (total, used, free, expire) = state.lock().unwrap().quota;
    write_json(
        stream,
        200,
        &json!({
            "errno": 0,
            "total": total,
            "used": used,
            "free": free,
            "expire": expire
        }),
    )
}

fn handle_xpan_file(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &Arc<Mutex<MockBaiduState>>,
) -> Result<(), String> {
    let method = req.query.get("method").map(String::as_str).unwrap_or("");
    match method {
        "list" => {
            let dir = normalize_remote_path(
                req.query.get("dir").map(String::as_str).unwrap_or("/"),
            );
            let start: usize = req
                .query
                .get("start")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let req_limit: usize = req
                .query
                .get("limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(1000);

            let guard = state.lock().unwrap();
            if !guard.dirs.contains(&dir) {
                return write_json(stream, 200, &json!({ "errno": -9, "errmsg": "file does not exist" }));
            }

            let mut entries: Vec<Value> = Vec::new();
            for candidate_dir in &guard.dirs {
                if candidate_dir != "/" && parent_dir(candidate_dir) == dir {
                    entries.push(json!({
                        "path": candidate_dir,
                        "fs_id": 1,
                        "size": 0,
                        "isdir": 1,
                        "server_mtime": 1_700_000_000u64
                    }));
                }
            }
            for (path, file) in &guard.files {
                if parent_dir(path) == dir {
                    entries.push(json!({
                        "path": path,
                        "fs_id": file.fs_id,
                        "size": file.bytes.len(),
                        "md5": file.md5,
                        "isdir": 0,
                        "server_mtime": file.server_mtime
                    }));
                }
            }
            entries.sort_by(|a, b| {
                a["path"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["path"].as_str().unwrap_or(""))
            });

            let effective_limit = guard
                .page_size_override
                .map(|ov| ov.min(req_limit))
                .unwrap_or(req_limit);
            let slice_end = (start + effective_limit).min(entries.len());
            let has_more = if slice_end < entries.len() { 1 } else { 0 };
            let page = if start < entries.len() {
                entries[start..slice_end].to_vec()
            } else {
                Vec::new()
            };

            write_json(
                stream,
                200,
                &json!({
                    "errno": 0,
                    "list": page,
                    "has_more": has_more
                }),
            )
        }
        "precreate" => {
            let form = parse_form_urlencoded(&req.body);
            let path = normalize_remote_path(form.get("path").map(String::as_str).unwrap_or(""));
            let size: u64 = form
                .get("size")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let block_list: Vec<String> = form
                .get("block_list")
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();

            let mut guard = state.lock().unwrap();
            let upload_id = format!("mock-upload-{}", guard.next_upload_seq);
            guard.next_upload_seq += 1;
            guard.uploads.insert(
                upload_id.clone(),
                PendingUpload {
                    path,
                    size,
                    block_list,
                    parts: BTreeMap::new(),
                },
            );
            write_json(
                stream,
                200,
                &json!({
                    "errno": 0,
                    "uploadid": upload_id,
                    "return_type": 1
                }),
            )
        }
        "create" => {
            let form = parse_form_urlencoded(&req.body);
            let path = normalize_remote_path(form.get("path").map(String::as_str).unwrap_or(""));
            let isdir = form.get("isdir").map(String::as_str).unwrap_or("0");
            let mut guard = state.lock().unwrap();
            if isdir == "1" {
                if guard.dirs.contains(&path) {
                    return write_json(stream, 200, &json!({ "errno": -8 }));
                }
                guard.ensure_parent_dirs(&path);
                guard.dirs.insert(path.clone());
                return write_json(
                    stream,
                    200,
                    &json!({
                        "errno": 0,
                        "path": path,
                        "isdir": 1
                    }),
                );
            }

            let upload_id = form.get("uploadid").cloned().unwrap_or_default();
            let Some(pending) = guard.uploads.remove(&upload_id) else {
                return write_json(
                    stream,
                    200,
                    &json!({ "errno": 31066, "errmsg": "uploadid not found" }),
                );
            };
            let mut assembled = Vec::with_capacity(pending.size as usize);
            for seq in 0..pending.block_list.len() {
                let Some(chunk) = pending.parts.get(&seq) else {
                    return write_json(
                        stream,
                        200,
                        &json!({ "errno": 31066, "errmsg": format!("missing part {seq}") }),
                    );
                };
                assembled.extend_from_slice(chunk);
            }
            let target_path = if path.is_empty() { pending.path } else { path };
            let stored = guard.put_file(&target_path, assembled);
            write_json(
                stream,
                200,
                &json!({
                    "errno": 0,
                    "fs_id": stored.fs_id,
                    "md5": stored.md5,
                    "size": stored.bytes.len(),
                    "server_mtime": stored.server_mtime,
                    "path": target_path
                }),
            )
        }
        "filemanager" => {
            let opera = req.query.get("opera").map(String::as_str).unwrap_or("");
            if opera != "delete" {
                return write_json(stream, 200, &json!({ "errno": 2, "errmsg": "unsupported opera" }));
            }
            let form = parse_form_urlencoded(&req.body);
            let filelist: Vec<String> = form
                .get("filelist")
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            let mut guard = state.lock().unwrap();
            for item in filelist {
                let target = normalize_remote_path(&item);
                guard.files.remove(&target);
                let prefix = format!("{target}/");
                guard.files.retain(|k, _| !k.starts_with(&prefix));
                guard.dirs.remove(&target);
                guard.dirs.retain(|k| !k.starts_with(&prefix));
            }
            write_json(stream, 200, &json!({ "errno": 0 }))
        }
        _ => write_json(stream, 200, &json!({ "errno": 2, "errmsg": "unknown method" })),
    }
}

fn handle_pcs_file(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &Arc<Mutex<MockBaiduState>>,
) -> Result<(), String> {
    let method = req.query.get("method").map(String::as_str).unwrap_or("");
    if method != "locateupload" {
        return write_json(stream, 200, &json!({ "errno": 2 }));
    }
    let guard = state.lock().unwrap();
    let (servers, bak_servers) = match &guard.locate_servers {
        Some((s, b)) => (s.clone(), b.clone()),
        None => (vec![guard.base_url.clone()], Vec::new()),
    };
    let servers_json: Vec<Value> = servers.iter().map(|s| json!({ "server": s })).collect();
    let bak_json: Vec<Value> = bak_servers.iter().map(|s| json!({ "server": s })).collect();
    write_json(
        stream,
        200,
        &json!({
            "errno": 0,
            "servers": servers_json,
            "bak_servers": bak_json
        }),
    )
}

fn handle_superfile2(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &Arc<Mutex<MockBaiduState>>,
) -> Result<(), String> {
    let upload_id = req.query.get("uploadid").cloned().unwrap_or_default();
    let partseq: usize = req
        .query
        .get("partseq")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let content_type = req
        .headers
        .get("content-type")
        .map(String::as_str)
        .unwrap_or("");
    let Some(part_bytes) = extract_multipart_file(&req.body, content_type) else {
        return write_response(stream, 400, "text/plain", b"invalid multipart payload");
    };
    let md5 = format!("{:032x}", simple_digest(&part_bytes));
    let mut guard = state.lock().unwrap();
    if let Some(pending) = guard.uploads.get_mut(&upload_id) {
        pending.parts.insert(partseq, part_bytes);
        write_json(stream, 200, &json!({ "errno": 0, "md5": md5 }))
    } else {
        // When another MockBaiduServer acts as backup upload host, allow stateless upload accept
        // if upload_id isn't tracked locally? Better: keep shared state or return error if missing.
        write_json(
            stream,
            200,
            &json!({ "errno": 31066, "errmsg": "unknown uploadid" }),
        )
    }
}

fn handle_multimedia(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &Arc<Mutex<MockBaiduState>>,
) -> Result<(), String> {
    let fsids: Vec<u64> = req
        .query
        .get("fsids")
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let guard = state.lock().unwrap();
    let mut list = Vec::new();
    for fs_id in fsids {
        if guard.files.values().any(|f| f.fs_id == fs_id) {
            list.push(json!({
                "fs_id": fs_id,
                "dlink": format!("{}/dlink/{fs_id}", guard.base_url)
            }));
        }
    }
    write_json(stream, 200, &json!({ "errno": 0, "list": list }))
}

fn handle_dlink(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &Arc<Mutex<MockBaiduState>>,
) -> Result<(), String> {
    let fs_id: u64 = req
        .path
        .trim_start_matches("/dlink/")
        .parse()
        .unwrap_or(0);
    let payload = {
        let guard = state.lock().unwrap();
        guard
            .files
            .values()
            .find(|f| f.fs_id == fs_id)
            .map(|f| f.bytes.clone())
    };
    let Some(bytes) = payload else {
        return write_response(stream, 404, "text/plain", b"File Not Found");
    };

    if let Some(range) = req.headers.get("range") {
        if let Some(spec) = range.strip_prefix("bytes=") {
            if let Some((start_str, end_str)) = spec.split_once('-') {
                let start: usize = start_str.parse().unwrap_or(0);
                let end: usize = if end_str.is_empty() {
                    bytes.len().saturating_sub(1)
                } else {
                    end_str.parse().unwrap_or(bytes.len().saturating_sub(1))
                };
                if start < bytes.len() && start <= end {
                    let end = end.min(bytes.len() - 1);
                    let slice = &bytes[start..=end];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len(),
                        slice.len()
                    );
                    stream
                        .write_all(header.as_bytes())
                        .and_then(|_| stream.write_all(slice))
                        .and_then(|_| stream.flush())
                        .map_err(|e| e.to_string())?;
                    return Ok(());
                }
            }
        }
    }

    write_response(stream, 200, "application/octet-stream", &bytes)
}

fn read_http_request(stream: &mut TcpStream) -> Result<Option<HttpRequest>, String> {
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut request_line = String::new();
    let n = reader
        .read_line(&mut request_line)
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(None);
    }
    let parts: Vec<&str> = request_line.trim_end().split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(None);
    }
    let method = parts[0].to_string();
    let raw_target = parts[1].to_string();
    let (path, query_str) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), q),
        None => (raw_target.clone(), ""),
    };
    let query = parse_query_string(query_str);

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, val)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
        }
    }

    if headers
        .get("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
    {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.flush();
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let body = if is_chunked {
        read_chunked_body(&mut reader)?
    } else if let Some(len) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
        buf
    } else {
        Vec::new()
    };

    Ok(Some(HttpRequest {
        method,
        raw_target,
        path,
        query,
        headers,
        body,
    }))
}

fn read_chunked_body(reader: &mut BufReader<TcpStream>) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        reader.read_line(&mut size_line).map_err(|e| e.to_string())?;
        let hex_part = size_line.trim().split(';').next().unwrap_or("0");
        let chunk_size = usize::from_str_radix(hex_part, 16).map_err(|e| e.to_string())?;
        if chunk_size == 0 {
            let mut trailer = String::new();
            let _ = reader.read_line(&mut trailer);
            break;
        }
        let mut chunk = vec![0u8; chunk_size];
        reader.read_exact(&mut chunk).map_err(|e| e.to_string())?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

fn write_json(stream: &mut TcpStream, status: u16, value: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    write_response(stream, status, "application/json", &bytes)
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> Result<(), String> {
    let reason = match status {
        200 => "OK",
        206 => "Partial Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .and_then(|_| stream.write_all(body))
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

fn parse_query_string(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in raw.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn parse_form_urlencoded(body: &[u8]) -> HashMap<String, String> {
    let raw = String::from_utf8_lossy(body);
    parse_query_string(&raw)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn extract_multipart_file(body: &[u8], content_type: &str) -> Option<Vec<u8>> {
    let boundary = content_type
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix("boundary="))?
        .trim_matches('"');
    let delimiter = format!("--{boundary}").into_bytes();
    let start = find_bytes(body, &delimiter)? + delimiter.len();
    let after_delim = &body[start..];
    let header_end = find_bytes(after_delim, b"\r\n\r\n")?;
    let data_start = header_end + 4;
    let rest = &after_delim[data_start..];
    let end_marker = format!("\r\n--{boundary}").into_bytes();
    let data_end = find_bytes(rest, &end_marker)?;
    Some(rest[..data_end].to_vec())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn normalize_remote_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    with_slash.trim_end_matches('/').to_string()
}

fn parent_dir(path: &str) -> String {
    let normalized = normalize_remote_path(path);
    match normalized.rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
    }
}

fn simple_digest(bytes: &[u8]) -> u128 {
    // Deterministic FNV-1a 128-bit digest for mock metadata `md5` field.
    let mut hash: u128 = 0x6c62272e07bb014262b821756295c58d;
    for &b in bytes {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(0x0000000001000000000000000000013b);
    }
    hash
}
