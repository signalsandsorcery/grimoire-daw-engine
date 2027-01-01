//! Integration tests for `grimoire-saas-server`: multi-tenant ACL, `Tapestry` atomic commits
//! and 409 conflicts, crash/restart persistence, CAS SHA-256 + 206 Range + peaks,
//! Studio tool execution + headless WAV/QOA export, and COOP/COEP headers.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use grimoire_saas_server::RunningServer;
use scriptorium_codec::{SampleFormat, decode as decode_wav, encode_wav, qoa};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("grimoire-saas-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, BTreeMap<String, String>, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).expect("connect to server");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    if !body.is_empty() {
        stream.write_all(body).unwrap();
    }

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("valid HTTP response");
    let head_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().unwrap();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();

    let mut hdrs = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let resp_body = raw[header_end + 4..].to_vec();
    (status, hdrs, resp_body)
}

fn json_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    user: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let bytes = body
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default();
    let (status, _, resp) = http_req(
        addr,
        method,
        path,
        &[
            ("x-dev-user-id", user),
            ("Content-Type", "application/json"),
        ],
        &bytes,
    );
    let parsed: Value = serde_json::from_slice(&resp).unwrap_or(Value::Null);
    (status, parsed)
}

#[test]
fn multi_user_tenant_isolation_returns_403_across_users() {
    let dir = TempDir::new("acl");
    let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let addr = srv.addr();

    let (st, created) = json_req(
        addr,
        "POST",
        "/api/v1/projects",
        "user_local_alice",
        Some(json!({ "title": "Alice Secret Song" })),
    );
    assert_eq!(st, 201);
    let project_id = created["meta"]["id"].as_str().unwrap().to_owned();
    let cur_gen = created["meta"]["current_generation"].as_u64().unwrap();

    // Bob cannot see Alice's project in list
    let (st, bob_list) = json_req(addr, "GET", "/api/v1/projects", "user_local_bob", None);
    assert_eq!(st, 200);
    assert_eq!(bob_list["projects"].as_array().unwrap().len(), 0);

    // Bob receives 403 on GET, commits, tools, export, and revision restore
    let (st, _) = json_req(
        addr,
        "GET",
        &format!("/api/v1/projects/{project_id}"),
        "user_local_bob",
        None,
    );
    assert_eq!(st, 403);

    let (st, _) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/commits"),
        "user_local_bob",
        Some(json!({ "expected_generation": cur_gen, "summary": "hijack" })),
    );
    assert_eq!(st, 403);

    let (st, _) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/tools/execute"),
        "user_local_bob",
        Some(json!({ "method": "generate_track", "params": { "name": "Intruder" } })),
    );
    assert_eq!(st, 403);

    let (st, _) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/export"),
        "user_local_bob",
        Some(json!({ "format": "wav" })),
    );
    assert_eq!(st, 403);

    let (st, _) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/revisions/{cur_gen}/restore"),
        "user_local_bob",
        None,
    );
    assert_eq!(st, 403);
}

#[test]
fn tapestry_atomic_commits_409_conflict_and_revision_restore() {
    let dir = TempDir::new("commits");
    let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let addr = srv.addr();

    let (st, created) = json_req(
        addr,
        "POST",
        "/api/v1/projects",
        "user_local_dev",
        Some(json!({ "title": "Gen Test" })),
    );
    assert_eq!(st, 201);
    let pid = created["meta"]["id"].as_str().unwrap().to_owned();
    let gen_a = created["meta"]["current_generation"].as_u64().unwrap();

    // Commit gen_a -> gen_b with BPM = 135
    let mut proj_b = created["project"].clone();
    proj_b["bpm"] = json!(135.0);
    let (st, res_b) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/commits"),
        "user_local_dev",
        Some(json!({
            "expected_generation": gen_a,
            "project": proj_b,
            "summary": "Set BPM 135"
        })),
    );
    assert_eq!(st, 200);
    let gen_b = res_b["generation"].as_u64().unwrap();
    assert!(gen_b > gen_a);

    // Commit gen_b -> gen_c with BPM = 148
    let mut proj_c = res_b["detail"]["project"].clone();
    proj_c["bpm"] = json!(148.0);
    let (st, res_c) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/commits"),
        "user_local_dev",
        Some(json!({
            "expected_generation": gen_b,
            "project": proj_c,
            "summary": "Set BPM 148"
        })),
    );
    assert_eq!(st, 200);
    let gen_c = res_c["generation"].as_u64().unwrap();
    assert!(gen_c > gen_b);

    // Stale expected_generation = gen_a returns 409 Conflict with actual_generation = gen_c
    let (st, conflict) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/commits"),
        "user_local_dev",
        Some(json!({
            "expected_generation": gen_a,
            "summary": "Stale write"
        })),
    );
    assert_eq!(st, 409);
    assert_eq!(conflict["actual_generation"].as_u64().unwrap(), gen_c);

    // Restore gen_b -> creates monotonic gen_d with BPM = 135
    let (st, restored) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/revisions/{gen_b}/restore"),
        "user_local_dev",
        None,
    );
    assert_eq!(st, 200);
    let gen_d = restored["generation"].as_u64().unwrap();
    assert!(gen_d > gen_c);
    assert_eq!(
        restored["detail"]["project"]["bpm"].as_f64().unwrap(),
        135.0
    );
}

#[test]
fn server_crash_and_restart_persists_users_projects_and_blobs() {
    let dir = TempDir::new("restart");
    let pid: String;
    let saved_gen: u64;
    let tone: Vec<f32> = (0..1_024)
        .map(|i| 0.4 * (i as f32 * 220.0 / 48_000.0 * std::f32::consts::TAU).sin())
        .collect();
    let wav_bytes = encode_wav(&[&tone, &tone], 48_000, SampleFormat::F32).unwrap();
    let blob_sha = sha256_hex(&wav_bytes);

    {
        let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
        let addr = srv.addr();

        let (st, created) = json_req(
            addr,
            "POST",
            "/api/v1/projects",
            "user_local_dev",
            Some(json!({ "title": "Persisted Project" })),
        );
        assert_eq!(st, 201);
        pid = created["meta"]["id"].as_str().unwrap().to_owned();

        let (st, _, _) = http_req(
            addr,
            "PUT",
            &format!("/api/v1/blobs/{blob_sha}?ext=wav&kind=stem"),
            &[("x-dev-user-id", "user_local_dev")],
            &wav_bytes,
        );
        assert_eq!(st, 200);

        let (st, tool_res) = json_req(
            addr,
            "POST",
            &format!("/api/v1/projects/{pid}/tools/execute"),
            "user_local_dev",
            Some(
                json!({ "method": "generate_track", "params": { "name": "Bass", "toneHz": 110.0 } }),
            ),
        );
        assert_eq!(st, 200);
        saved_gen = tool_res["generation"].as_u64().unwrap();
    }

    // Restart completely fresh server instance on the exact same data_dir
    let srv2 = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let addr2 = srv2.addr();

    let (st, list) = json_req(addr2, "GET", "/api/v1/projects", "user_local_dev", None);
    assert_eq!(st, 200);
    assert_eq!(list["projects"].as_array().unwrap().len(), 1);
    assert_eq!(list["projects"][0]["title"], "Persisted Project");
    assert_eq!(
        list["projects"][0]["current_generation"].as_u64().unwrap(),
        saved_gen
    );

    let (st, detail) = json_req(
        addr2,
        "GET",
        &format!("/api/v1/projects/{pid}"),
        "user_local_dev",
        None,
    );
    assert_eq!(st, 200);
    assert_eq!(detail["mixer_graph"]["tracks"].as_array().unwrap().len(), 2);

    let (st, _, fetched_blob) = http_req(
        addr2,
        "GET",
        &format!("/api/v1/blobs/{blob_sha}"),
        &[("x-dev-user-id", "user_local_dev")],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(fetched_blob, wav_bytes);
}

#[test]
fn cas_blob_sha256_verification_dedup_range_206_and_peaks() {
    let dir = TempDir::new("blobs");
    let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let addr = srv.addr();

    let tone: Vec<f32> = (0..2_048)
        .map(|i| 0.5 * (i as f32 * 440.0 / 48_000.0 * std::f32::consts::TAU).sin())
        .collect();
    let qoa_bytes = qoa::encode_qoa(&[&tone, &tone], 48_000).unwrap();
    let good_sha = sha256_hex(&qoa_bytes);
    let bad_sha = "0".repeat(64);

    // Mismatched SHA-256 rejected with 400
    let (st, _, _) = http_req(
        addr,
        "PUT",
        &format!("/api/v1/blobs/{bad_sha}?ext=qoa"),
        &[("x-dev-user-id", "user_local_dev")],
        &qoa_bytes,
    );
    assert_eq!(st, 400);

    // Valid upload succeeds
    let (st, _, _) = http_req(
        addr,
        "PUT",
        &format!("/api/v1/blobs/{good_sha}?ext=qoa&kind=stem"),
        &[("x-dev-user-id", "user_local_dev")],
        &qoa_bytes,
    );
    assert_eq!(st, 200);

    // HEAD confirms existence & byte length
    let (st, hdrs, _) = http_req(
        addr,
        "HEAD",
        &format!("/api/v1/blobs/{good_sha}"),
        &[("x-dev-user-id", "user_local_dev")],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(
        hdrs.get("content-length")
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        qoa_bytes.len()
    );

    // Byte Range request returns 206 Partial Content with exact bytes
    let (st, _, partial) = http_req(
        addr,
        "GET",
        &format!("/api/v1/blobs/{good_sha}"),
        &[("x-dev-user-id", "user_local_dev"), ("Range", "bytes=0-15")],
        &[],
    );
    assert_eq!(st, 206);
    assert_eq!(partial, qoa_bytes[..16]);

    // Precomputed waveform peaks exist
    let (st, peaks_json) = json_req(
        addr,
        "GET",
        &format!("/api/v1/blobs/{good_sha}/peaks"),
        "user_local_dev",
        None,
    );
    assert_eq!(st, 200);
    assert_eq!(peaks_json["peaks"].as_array().unwrap().len(), 128);
}

#[test]
fn studio_tools_execute_and_headless_wav_qoa_export() {
    let dir = TempDir::new("tools");
    let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let addr = srv.addr();

    let (st, created) = json_req(
        addr,
        "POST",
        "/api/v1/projects",
        "user_local_dev",
        Some(json!({ "title": "Workflow Song" })),
    );
    assert_eq!(st, 201);
    let pid = created["meta"]["id"].as_str().unwrap().to_owned();

    // Generate track 2, create scene, launch scene, choose plugin (with fallback), freeze & unfreeze
    let (st, t2) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/tools/execute"),
        "user_local_dev",
        Some(json!({ "method": "generate_track", "params": { "name": "Pad", "toneHz": 330.0 } })),
    );
    assert_eq!(st, 200);
    assert_eq!(t2["result"]["trackId"].as_u64().unwrap(), 2);

    let (st, sc) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/tools/execute"),
        "user_local_dev",
        Some(json!({ "method": "create_scene", "params": { "name": "Drop", "tracks": [1, 2] } })),
    );
    assert_eq!(st, 200);
    let scene_id = sc["result"]["sceneId"].as_u64().unwrap();

    let (st, _) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/tools/execute"),
        "user_local_dev",
        Some(json!({ "method": "launch_scene", "params": { "sceneId": scene_id } })),
    );
    assert_eq!(st, 200);

    let (st, chosen) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/tools/execute"),
        "user_local_dev",
        Some(
            json!({ "method": "choose_plugin", "params": { "trackId": 1, "pluginId": "vst3:surge-xt" } }),
        ),
    );
    assert_eq!(st, 200);
    assert_eq!(chosen["result"]["pluginId"], "surge-xt-wasm");

    // surge-xt-wasm is a web instrument: its presets are kept, and the browser renders its freeze.
    let (st, preset) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/tools/execute"),
        "user_local_dev",
        Some(
            json!({ "method": "choose_preset", "params": { "trackId": 1, "presetId": "factory/pads/bell-pad" } }),
        ),
    );
    assert_eq!(st, 200);
    assert_eq!(preset["result"]["presetId"], "factory/pads/bell-pad");
    let (st, _) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/tools/execute"),
        "user_local_dev",
        Some(json!({ "method": "choose_preset", "params": { "trackId": 2, "presetId": "x" } })),
    );
    assert_eq!(st, 400, "track 2 plays familiar:gain, which has no presets");

    let (st, refused) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/tools/execute"),
        "user_local_dev",
        Some(json!({ "method": "freeze_track", "params": { "trackId": 1 } })),
    );
    assert_eq!(st, 400, "{refused}");

    let stem: Vec<f32> = (0..4_800)
        .map(|i| 0.4 * (i as f32 * 220.0 / 48_000.0 * std::f32::consts::TAU).sin())
        .collect();
    let stem_qoa = qoa::encode_qoa(&[&stem, &stem], 48_000).unwrap();
    let stem_sha = sha256_hex(&stem_qoa);
    let (st, _, _) = http_req(
        addr,
        "PUT",
        &format!("/api/v1/blobs/{stem_sha}?ext=qoa&kind=track_freeze"),
        &[("x-dev-user-id", "user_local_dev")],
        &stem_qoa,
    );
    assert_eq!(st, 200);
    let (st, frz) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/tools/execute"),
        "user_local_dev",
        Some(
            json!({ "method": "freeze_track", "params": { "trackId": 1, "blobSha256": stem_sha } }),
        ),
    );
    assert_eq!(st, 200);
    assert_eq!(frz["result"]["frozen"], true);
    assert_eq!(frz["result"]["blobSha256"], stem_sha);

    let (st, project) = json_req(
        addr,
        "GET",
        &format!("/api/v1/projects/{pid}"),
        "user_local_dev",
        None,
    );
    assert_eq!(st, 200);
    let tracks = project["mixerGraph"]["tracks"]
        .as_array()
        .or_else(|| project["mixer_graph"]["tracks"].as_array())
        .unwrap_or_else(|| panic!("tracks in {project}"));
    assert_eq!(tracks[0]["preset_id"], "factory/pads/bell-pad", "{project}");

    let (st, unfrz) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/tools/execute"),
        "user_local_dev",
        Some(json!({ "method": "unfreeze_track", "params": { "trackId": 1 } })),
    );
    assert_eq!(st, 200);
    assert_eq!(unfrz["result"]["frozen"], false);
    assert_eq!(unfrz["result"]["pluginId"], "surge-xt-wasm");

    // Export WAV and verify valid RIFF + decoded audio
    let (st, wav_exp) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/export"),
        "user_local_dev",
        Some(json!({ "format": "wav" })),
    );
    assert_eq!(st, 200);
    let wav_url = wav_exp["url"].as_str().unwrap();
    let (st, _, wav_bytes) = http_req(
        addr,
        "GET",
        wav_url,
        &[("x-dev-user-id", "user_local_dev")],
        &[],
    );
    assert_eq!(st, 200);
    assert!(wav_bytes.starts_with(b"RIFF"));
    let decoded_wav = decode_wav(&wav_bytes, 2).unwrap();
    assert!(decoded_wav.channel(0).iter().any(|&s| s.abs() > 0.05));

    // Export QOA and verify valid qoaf + decoded audio
    let (st, qoa_exp) = json_req(
        addr,
        "POST",
        &format!("/api/v1/projects/{pid}/export"),
        "user_local_dev",
        Some(json!({ "format": "qoa" })),
    );
    assert_eq!(st, 200);
    let qoa_url = qoa_exp["url"].as_str().unwrap();
    let (st, _, qoa_bytes) = http_req(
        addr,
        "GET",
        qoa_url,
        &[("x-dev-user-id", "user_local_dev")],
        &[],
    );
    assert_eq!(st, 200);
    assert!(qoa_bytes.starts_with(b"qoaf"));
    let decoded_qoa = qoa::decode_qoa(&qoa_bytes).unwrap();
    assert!(decoded_qoa.channels[0].iter().any(|&s| s.abs() > 0.05));
}

#[test]
fn coop_coep_headers_present_on_app_and_api_routes() {
    let dir = TempDir::new("headers");
    let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let addr = srv.addr();

    for path in ["/", "/api/v1/auth/me", "/studio-bridge.js"] {
        let (st, hdrs, _) = http_req(
            addr,
            "GET",
            path,
            &[("x-dev-user-id", "user_local_dev")],
            &[],
        );
        assert_eq!(st, 200, "path {path} returned {st}");
        assert_eq!(
            hdrs.get("cross-origin-opener-policy").map(String::as_str),
            Some("same-origin")
        );
        assert_eq!(
            hdrs.get("cross-origin-embedder-policy").map(String::as_str),
            Some("require-corp")
        );
    }
}

#[test]
fn serves_runtime_instruments_and_presets_with_traversal_guard() {
    use grimoire_saas_server::auth::LocalDevAuthProvider;
    use grimoire_saas_server::http::AssetPaths;
    use std::sync::Arc;

    let dir = TempDir::new("assets");
    let instruments = dir.path.join("plugins");
    let presets = dir.path.join("patches");
    fs::create_dir_all(&instruments).unwrap();
    fs::create_dir_all(presets.join("patches_factory").join("Keys")).unwrap();
    fs::write(instruments.join("surge_xt.wasm"), b"\0asm\x01\0\0\0").unwrap();
    fs::write(instruments.join("surge_xt.mjs"), b"export default 1;").unwrap();
    fs::write(presets.join("preset-manifest.json"), b"{\"presets\":[]}").unwrap();
    fs::write(
        presets
            .join("patches_factory")
            .join("Keys")
            .join("Soft EP.fxp"),
        b"CcnK",
    )
    .unwrap();
    fs::write(dir.path.join("secret.txt"), b"nope").unwrap();

    let mut assets = AssetPaths::discover();
    assets.instruments_dir = Some(instruments);
    assets.presets_dir = Some(presets);
    let srv = RunningServer::start_with_assets(
        "127.0.0.1:0",
        &dir.path.join("data"),
        Arc::new(LocalDevAuthProvider::default()),
        assets,
    )
    .unwrap();
    let addr = srv.addr();

    for (path, mime, body) in [
        (
            "/plugins/surge_xt.wasm",
            "application/wasm",
            &b"\0asm\x01\0\0\0"[..],
        ),
        (
            "/plugins/surge_xt.mjs",
            "application/javascript; charset=utf-8",
            &b"export default 1;"[..],
        ),
        (
            "/patches/preset-manifest.json",
            "application/json",
            &b"{\"presets\":[]}"[..],
        ),
        (
            "/patches/patches_factory/Keys/Soft%20EP.fxp",
            "application/octet-stream",
            &b"CcnK"[..],
        ),
    ] {
        let (st, hdrs, resp) = http_req(addr, "GET", path, &[], &[]);
        assert_eq!(st, 200, "path {path}");
        assert_eq!(hdrs.get("content-type").map(String::as_str), Some(mime));
        assert_eq!(
            hdrs.get("cross-origin-embedder-policy").map(String::as_str),
            Some("require-corp")
        );
        assert_eq!(resp, body, "path {path}");
    }

    for path in [
        "/patches/../secret.txt",
        "/patches/%2e%2e/secret.txt",
        "/patches/patches_factory//Keys/Soft%20EP.fxp",
        "/plugins/../secret.txt",
        "/plugins/%2e%2e%2fsecret.txt",
        "/plugins/sub/surge_xt.wasm",
        "/plugins/missing.wasm",
        "/patches/bad%zz",
    ] {
        let (st, _, resp) = http_req(addr, "GET", path, &[], &[]);
        assert_eq!(st, 404, "path {path} must be rejected");
        assert_ne!(resp, b"nope");
    }
}

#[test]
fn instrument_and_preset_routes_404_when_unconfigured() {
    use grimoire_saas_server::auth::LocalDevAuthProvider;
    use grimoire_saas_server::http::AssetPaths;
    use std::sync::Arc;

    let dir = TempDir::new("noassets");
    let mut assets = AssetPaths::discover();
    assets.instruments_dir = None;
    assets.presets_dir = None;
    let srv = RunningServer::start_with_assets(
        "127.0.0.1:0",
        &dir.path,
        Arc::new(LocalDevAuthProvider::default()),
        assets,
    )
    .unwrap();
    for path in ["/plugins/surge_xt.wasm", "/patches/preset-manifest.json"] {
        let (st, _, _) = http_req(srv.addr(), "GET", path, &[], &[]);
        assert_eq!(st, 404, "path {path}");
    }
}

#[test]
fn worklet_module_imports_and_instrument_modules_are_served() {
    use grimoire_saas_server::auth::LocalDevAuthProvider;
    use grimoire_saas_server::http::AssetPaths;
    use std::sync::Arc;

    let dir = TempDir::new("modules");
    let ring = dir.path.join("render-ring.js");
    fs::write(&ring, b"export class AudioRing {}").unwrap();
    let mut assets = AssetPaths::discover();
    assets.ring_js = ring;
    let srv = RunningServer::start_with_assets(
        "127.0.0.1:0",
        &dir.path.join("data"),
        Arc::new(LocalDevAuthProvider::default()),
        assets,
    )
    .unwrap();
    let addr = srv.addr();

    // Every relative module the worklet imports must be served, or `audioWorklet.addModule` fails.
    let (st, _, worklet) = http_req(addr, "GET", "/worklet.js", &[], &[]);
    assert_eq!(st, 200);
    let worklet = String::from_utf8(worklet).unwrap();
    let imports: Vec<&str> = worklet
        .split("from \"./")
        .skip(1)
        .filter_map(|s| s.split('"').next())
        .collect();
    assert!(
        imports.contains(&"instrument-slot.js"),
        "imports: {imports:?}"
    );

    let mut paths: Vec<String> = imports.iter().map(|m| format!("/{m}")).collect();
    paths.extend(
        [
            "/instrument-worker.js",
            "/instrument-host.js",
            "/instrument-presets.js",
            "/lib/render-ring.js",
        ]
        .map(String::from),
    );
    for path in &paths {
        let (st, hdrs, body) = http_req(addr, "GET", path, &[], &[]);
        assert_eq!(st, 200, "path {path}");
        assert!(!body.is_empty(), "path {path}");
        assert_eq!(
            hdrs.get("content-type").map(String::as_str),
            Some("application/javascript; charset=utf-8"),
            "path {path}"
        );
    }
}

#[test]
fn studio_web_ui_serves_multi_instrument_controls_and_open_source_disclosures() {
    let dir = TempDir::new("ui_notices");
    let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let addr = srv.addr();

    let (st, _, html_bytes) = http_req(addr, "GET", "/", &[], &[]);
    assert_eq!(st, 200);
    let html = String::from_utf8(html_bytes).unwrap();
    for expected in [
        "id=\"instrumentSelect\"",
        "id=\"surgeCategory\"",
        "id=\"surgeSearch\"",
        "id=\"instrumentLegalDetails\"",
        "id=\"footerLegalDetails\"",
        "Open-Source Notices / Source",
        "Unofficial headless WebAssembly build — not affiliated with upstream trademark owners",
    ] {
        assert!(html.contains(expected), "index.html missing {expected}");
    }

    let (st, _, app_bytes) = http_req(addr, "GET", "/studio-app.js", &[], &[]);
    assert_eq!(st, 200);
    let app_js = String::from_utf8(app_bytes).unwrap();
    for expected in [
        "webInstrumentsFromCatalog",
        "parseSourceInfo",
        "onSourceInfo",
    ] {
        assert!(
            app_js.contains(expected),
            "studio-app.js missing {expected}"
        );
    }
}

/// The development sign-in believes whoever asks, so it listens on this computer only: an address that others can reach is
/// refused before anything is opened, and taken only by the call that says so.
#[test]
fn the_development_sign_in_is_refused_on_an_address_that_others_can_reach() {
    use grimoire_saas_server::auth::LocalDevAuthProvider;
    let dir = TempDir::new("remote");
    let data = dir.path.join("data");
    for bind in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0", "[::ffff:192.0.2.1]:0"] {
        let e = RunningServer::start_local(bind, &data).err().expect(bind);
        assert!(e.contains("--allow-insecure-remote-dev"), "{bind}: {e}");
        assert!(!data.exists(), "{bind}: nothing is made");
    }
    for bind in ["127.0.0.1:0", "localhost:0"] {
        let srv = RunningServer::start_local(bind, &data).expect(bind);
        assert!(srv.addr().ip().is_loopback());
    }
    let srv =
        RunningServer::start_insecure_remote("0.0.0.0:0", &data, LocalDevAuthProvider::default())
            .unwrap();
    let here = SocketAddr::from(([127, 0, 0, 1], srv.addr().port()));
    assert_eq!(http_req(here, "GET", "/api/v1/auth/me", &[], &[]).0, 200);
}

/// A real sign-in may listen anywhere, and has no route that hands out a persona.
#[test]
fn a_real_sign_in_has_no_persona_route() {
    use grimoire_saas_server::auth::{IdentityVerifier, VerifiedIdentity};
    struct Nobody;
    impl IdentityVerifier for Nobody {
        fn verify_request(&self, _: &BTreeMap<String, String>) -> Option<VerifiedIdentity> {
            None
        }
    }
    let dir = TempDir::new("real-sign-in");
    let srv = RunningServer::start("0.0.0.0:0", &dir.path, std::sync::Arc::new(Nobody)).unwrap();
    let here = SocketAddr::from(([127, 0, 0, 1], srv.addr().port()));
    let body = br#"{"user_id":"user_local_dev"}"#;
    let (st, headers, _) = http_req(here, "POST", "/api/v1/auth/dev-persona", &[], body);
    assert_eq!(st, 401);
    assert!(!headers.contains_key("set-cookie"));
}

/// Projects that another default persona owns stay in reach: the server can be started as that one.
#[test]
fn the_default_persona_can_be_named_and_a_bad_name_is_refused() {
    use grimoire_saas_server::auth::{IdentityVerifier, LocalDevAuthProvider};
    let who = |id: Option<&str>| {
        LocalDevAuthProvider::with_default(id)
            .map(|p| p.verify_request(&BTreeMap::new()).unwrap().user_id)
    };
    assert_eq!(who(None).unwrap(), "user_local_dev");
    assert_eq!(who(Some("user_local_before")).unwrap(), "user_local_before");
    for bad in ["", "before", "user_local_a b"] {
        assert!(who(Some(bad)).unwrap_err().contains("GRIMOIRE_DEV_USER_ID"));
    }
}

/// The program itself: an address that others can reach ends it with the reason, and so does an option it does not know.
#[test]
fn the_program_says_why_it_does_not_start() {
    let dir = TempDir::new("program");
    let run = |args: &[&str]| {
        let mut program = std::process::Command::new(env!("CARGO_BIN_EXE_grimoire-saas-server"))
            .args(args)
            .current_dir(&dir.path)
            .env_remove("GRIMOIRE_DATA_DIR")
            .env_remove("GRIMOIRE_DEV_USER_ID")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // One that starts after all would run for ever.
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while program.try_wait().unwrap().is_none() {
            if std::time::Instant::now() > end {
                program.kill().unwrap();
                program.wait().unwrap();
                panic!("it started: {args:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let out = program.wait_with_output().unwrap();
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    let (code, said) = run(&["--bind", "0.0.0.0:0"]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("asks for no password"), "{said}");
    let (code, said) = run(&["--data-dri", "x"]);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("unknown option --data-dri"), "{said}");
    assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 0);
}

/// Every module that the page's own module imports is in this repository, and exports what is imported by name.
#[test]
fn the_page_imports_only_what_this_repository_serves() {
    let dir = TempDir::new("page-imports");
    let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let get = |path: &str| {
        let (st, _, body) = http_req(srv.addr(), "GET", path, &[], &[]);
        assert_eq!(st, 200, "{path}");
        String::from_utf8(body).unwrap()
    };
    let app = get("/studio-app.js");
    let mut seen = 0;
    for import in app.split("import {").skip(1) {
        let (names, rest) = import.split_once("} from \"").unwrap();
        let module = get(rest.split('"').next().unwrap());
        for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            let exported = ["function", "const", "class"]
                .iter()
                .any(|kind| module.contains(&format!("export {kind} {name}")));
            assert!(exported, "{name}");
            seen += 1;
        }
    }
    assert!(seen >= 10, "{seen} names");
}

/// One request with the headers as they are given, without a `Host` of its own.
fn raw_req(addr: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(addr).unwrap();
    let text = format!(
        "{method} {path} HTTP/1.1\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(text.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

fn status(answer: &str) -> &str {
    &answer[9..12]
}

/// A web site whose name leads to this computer is not answered: its page could read every project.
#[test]
fn a_request_for_another_name_than_this_computers_is_refused() {
    use grimoire_saas_server::auth::LocalDevAuthProvider;
    let dir = TempDir::new("foreign-host");
    let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let get = |host: &str| raw_req(srv.addr(), "GET", "/api/v1/projects", host, "");
    for host in [
        "Host: attacker.example\r\n",
        "Host: attacker.example:8787\r\n",
        "Host: 127.0.0.1.attacker.example\r\n",
        "Host: localhost.attacker.example:8787\r\n",
        "Host: 192.0.2.1:8787\r\n",
        "Host: [::1]attacker.example\r\n",
        "Host: \r\n",
        "",
    ] {
        let answer = get(host);
        assert_eq!(status(&answer), "403", "{host:?}");
        assert!(answer.contains("foreign_host"), "{host:?}");
    }
    for host in [
        "Host: localhost:8787\r\n",
        "Host: LOCALHOST\r\n",
        "Host: 127.0.0.1:9\r\n",
        "Host: [::1]:8787\r\n",
    ] {
        assert_eq!(status(&get(host)), "200", "{host:?}");
    }
    drop(srv);
    // A server that was told to listen for others is asked for by any name.
    let srv = RunningServer::start_insecure_remote(
        "0.0.0.0:0",
        &dir.path,
        LocalDevAuthProvider::default(),
    )
    .unwrap();
    let here = SocketAddr::from(([127, 0, 0, 1], srv.addr().port()));
    let answer = raw_req(
        here,
        "GET",
        "/api/v1/projects",
        "Host: studio.example\r\n",
        "",
    );
    assert_eq!(status(&answer), "200");
}

/// A page of another site can send a request without being allowed to read the answer. One that changes something is
/// refused, and has changed nothing.
#[test]
fn a_page_of_another_site_changes_nothing() {
    let dir = TempDir::new("foreign-origin");
    let srv = RunningServer::start_local("127.0.0.1:0", &dir.path).unwrap();
    let addr = srv.addr();
    let post = |path: &str, origin: &str| {
        // As a form or a simple fetch sends it: no preflight comes first.
        let headers = format!("Host: {addr}\r\nContent-Type: text/plain\r\n{origin}");
        raw_req(
            addr,
            "POST",
            path,
            &headers,
            r#"{"title":"x","user_id":"user_local_x"}"#,
        )
    };
    for origin in [
        "Origin: https://attacker.example\r\n".to_owned(),
        "Origin: http://localhost:1\r\n".to_owned(), // another program's page on this computer
        format!("Origin: http://{addr}.attacker.example\r\n"),
        "Origin: null\r\n".to_owned(),
    ] {
        for path in ["/api/v1/projects", "/api/v1/auth/dev-persona"] {
            let answer = post(path, &origin);
            assert_eq!(status(&answer), "403", "{path} {origin:?}");
            assert!(answer.contains("foreign_origin"), "{path} {origin:?}");
            assert!(!answer.to_lowercase().contains("set-cookie"));
        }
    }
    let projects = || {
        let (_, _, body) = http_req(addr, "GET", "/api/v1/projects", &[], &[]);
        let list: Value = serde_json::from_slice(&body).unwrap();
        list["projects"].as_array().unwrap().len()
    };
    assert_eq!(projects(), 0);
    // Its own page, and a program that is no browser.
    let own = post("/api/v1/projects", &format!("Origin: http://{addr}\r\n"));
    assert_eq!(status(&own), "201");
    assert_eq!(status(&post("/api/v1/projects", "")), "201");
    assert_eq!(projects(), 2);
}
