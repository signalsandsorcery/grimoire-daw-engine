//! Multi-threaded pure-Rust HTTP/1.1 router and static/API handler with mandatory COOP/COEP headers.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{IdentityVerifier, LocalDevAuthProvider, VerifiedIdentity};
use crate::storage::{ApiError, CommitRequest, SaasStorage};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Static asset paths resolved relative to the workspace root.
#[derive(Clone, Debug)]
pub struct AssetPaths {
    /// SaaS Studio web directory (`crates/grimoire-saas-server/web`).
    pub saas_web_dir: PathBuf,
    /// Worklet & OPFS worker web directory (`crates/grimoire-web/web`).
    pub core_web_dir: PathBuf,
    /// The Glyphwork functions the page uses (`crates/grimoire-web/web/glyphwork.js`).
    pub glyphwork_js: PathBuf,
    /// Compiled `grimoire_web.wasm`.
    pub grimoire_wasm: PathBuf,
    /// Compiled `familiar_gain_wasm.wasm`.
    pub plugin_wasm: PathBuf,
    /// Optional directory of web instrument builds (e.g. `surge_xt.mjs`, `surge_xt.wasm`,
    /// `surge_xt_worklet.mjs`), served flat at `/plugins/<file>`. Instruments are loaded by the browser at
    /// runtime and never linked into this crate. Set with `GRIMOIRE_WEB_INSTRUMENTS`.
    pub instruments_dir: Option<PathBuf>,
    /// Optional preset tree (e.g. `preset-manifest.json`, `patches_factory/...`), served at
    /// `/patches/<path>`. Set with `GRIMOIRE_WEB_PRESETS`.
    pub presets_dir: Option<PathBuf>,
    /// Aethergate's `render-ring.js` (served at `/lib/render-ring.js`), used by Worker-rendered web
    /// instruments. Defaults to the sibling `aethergate-audio-platform` checkout; set with `AETHERGATE_RING_JS`.
    pub ring_js: PathBuf,
}

impl AssetPaths {
    /// Resolves default asset paths relative to `CARGO_MANIFEST_DIR`; the optional instrument and preset
    /// directories come from `GRIMOIRE_WEB_INSTRUMENTS` and `GRIMOIRE_WEB_PRESETS`.
    pub fn discover() -> Self {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .unwrap_or(&manifest_dir)
            .to_path_buf();
        let release_dir = workspace_root
            .join("target")
            .join("wasm32-unknown-unknown")
            .join("release");
        let core_web_dir = workspace_root
            .join("crates")
            .join("grimoire-web")
            .join("web");
        let beside = workspace_root.parent().unwrap_or(&workspace_root);

        Self {
            saas_web_dir: manifest_dir.join("web"),
            glyphwork_js: core_web_dir.join("glyphwork.js"),
            core_web_dir,
            grimoire_wasm: release_dir.join("grimoire_web.wasm"),
            plugin_wasm: release_dir.join("familiar_gain_wasm.wasm"),
            instruments_dir: std::env::var_os("GRIMOIRE_WEB_INSTRUMENTS").map(PathBuf::from),
            presets_dir: std::env::var_os("GRIMOIRE_WEB_PRESETS").map(PathBuf::from),
            ring_js: std::env::var_os("AETHERGATE_RING_JS")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    beside.join("aethergate-audio-platform/crates/aethergate-web/js/render-ring.js")
                }),
        }
    }
}

/// Shared server state passed to worker threads.
pub struct ServerState {
    /// Multi-tenant `Tapestry` + CAS storage.
    pub storage: Arc<SaasStorage>,
    /// Auth verifier (`LocalDevAuthProvider` in local mode).
    pub auth: Arc<dyn IdentityVerifier>,
    /// Asset locations on disk.
    pub assets: AssetPaths,
    /// Only requests that name this computer are answered (`localhost` and loopback addresses).
    pub local_only: bool,
}

struct HttpRequest {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

struct HttpResponse {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
    head_only_len: Option<u64>,
}

impl HttpResponse {
    fn json(status: u16, reason: &'static str, val: Value) -> Self {
        let body = serde_json::to_vec(&val).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            reason,
            content_type: "application/json; charset=utf-8",
            extra_headers: Vec::new(),
            body,
            head_only_len: None,
        }
    }

    fn err(e: ApiError) -> Self {
        let (status, reason) = e.status();
        Self::json(status, reason, e.to_json())
    }

    fn bytes(status: u16, reason: &'static str, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            reason,
            content_type,
            extra_headers: Vec::new(),
            body,
            head_only_len: None,
        }
    }
}

/// Handles one incoming TCP connection (single HTTP/1.1 request/response).
pub fn handle_connection(mut stream: TcpStream, state: &ServerState) {
    let Ok(req) = read_request(&mut stream) else {
        return;
    };
    let resp = dispatch(state, &req);
    write_response(&mut stream, resp);
}

fn read_request(stream: &mut TcpStream) -> Result<HttpRequest, String> {
    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("eof before headers".into());
        }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&raw) {
            header_end = pos;
            break;
        }
        if raw.len() > MAX_HEADER_BYTES {
            return Err("headers too large".into());
        }
    }

    let header_text = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_text.split("\r\n");
    let req_line = lines
        .next()
        .ok_or_else(|| "missing request line".to_owned())?;
    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing method".to_owned())?
        .to_ascii_uppercase();
    let raw_target = parts.next().ok_or_else(|| "missing target".to_owned())?;

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_len > MAX_BODY_BYTES {
        return Err("body too large".into());
    }

    let body_start = header_end + 4;
    let mut body = Vec::with_capacity(content_len);
    if raw.len() > body_start {
        let take = (raw.len() - body_start).min(content_len);
        body.extend_from_slice(&raw[body_start..body_start + take]);
    }
    if body.len() < content_len {
        let rem = content_len - body.len();
        let old_len = body.len();
        body.resize(old_len + rem, 0);
        stream
            .read_exact(&mut body[old_len..])
            .map_err(|e| e.to_string())?;
    }

    let (path, query) = parse_target(raw_target);
    Ok(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_target(target: &str) -> (String, BTreeMap<String, String>) {
    let mut query = BTreeMap::new();
    let (path, qs) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            query.insert(k.to_owned(), v.to_owned());
        } else {
            query.insert(pair.to_owned(), String::new());
        }
    }
    (path.to_owned(), query)
}

/// Whether the `Host` header is `localhost` or a loopback address, with any port (a tunnel has its own). A web site can
/// let its own name lead to 127.0.0.1, and the browser then takes this server for that site: it lets the site's page
/// read every answer. The name it was asked for is still the site's.
fn names_this_computer(host: Option<&str>) -> bool {
    let Some(host) = host else { return false };
    let name = match host.strip_prefix('[') {
        Some(v6) => match v6.split_once(']') {
            Some((ip, rest)) if rest.is_empty() || rest.starts_with(':') => ip,
            _ => return false,
        },
        None => host.split_once(':').map_or(host, |(name, _)| name),
    };
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Whether the request comes from a page of another site: browsers say in `Origin` which page sends a request that changes
/// something. A program that is no browser sends none.
fn from_another_site(req: &HttpRequest) -> bool {
    let Some(origin) = req.headers.get("origin") else {
        return false;
    };
    let site = (origin.strip_prefix("http://")).or_else(|| origin.strip_prefix("https://"));
    match (site, req.headers.get("host")) {
        (Some(site), Some(host)) => !site.eq_ignore_ascii_case(host),
        _ => true,
    }
}

fn dispatch(state: &ServerState, req: &HttpRequest) -> HttpResponse {
    if state.local_only && !names_this_computer(req.headers.get("host").map(String::as_str)) {
        return HttpResponse::json(403, "Forbidden", json!({ "error": "foreign_host" }));
    }
    if req.method != "GET" && req.method != "HEAD" && from_another_site(req) {
        return HttpResponse::json(403, "Forbidden", json!({ "error": "foreign_origin" }));
    }
    if req.path.starts_with("/api/") {
        return dispatch_api(state, req);
    }
    if req.method != "GET" && req.method != "HEAD" {
        return HttpResponse::json(
            405,
            "Method Not Allowed",
            json!({ "error": "method_not_allowed" }),
        );
    }
    dispatch_static(&state.assets, &req.path)
}

fn dispatch_api(state: &ServerState, req: &HttpRequest) -> HttpResponse {
    if req.method == "POST" && req.path == "/api/v1/auth/dev-persona" && state.auth.is_development()
    {
        #[derive(Deserialize)]
        struct PersonaReq {
            user_id: String,
        }
        let Ok(parsed) = serde_json::from_slice::<PersonaReq>(&req.body) else {
            return HttpResponse::err(ApiError::BadRequest("invalid JSON".into()));
        };
        let Some(ident) = LocalDevAuthProvider::persona_identity(&parsed.user_id) else {
            return HttpResponse::err(ApiError::BadRequest("invalid user_local_* persona".into()));
        };
        let user = match state.storage.upsert_user(&ident) {
            Ok(u) => u,
            Err(e) => return HttpResponse::err(e),
        };
        let mut resp = HttpResponse::json(200, "OK", json!({ "user": user }));
        resp.extra_headers.push((
            "Set-Cookie".to_owned(),
            format!(
                "sas_dev_user={}; Path=/; HttpOnly; SameSite=Lax",
                ident.user_id
            ),
        ));
        return resp;
    }

    let Some(identity) = state.auth.verify_request(&req.headers) else {
        return HttpResponse::json(401, "Unauthorized", json!({ "error": "unauthorized" }));
    };

    if req.method == "GET" && req.path == "/api/v1/auth/me" {
        return match state.storage.upsert_user(&identity) {
            Ok(u) => HttpResponse::json(200, "OK", json!({ "user": u })),
            Err(e) => HttpResponse::err(e),
        };
    }

    if req.method == "GET" && req.path == "/api/v1/plugins" {
        return HttpResponse::json(200, "OK", state.storage.list_plugins());
    }

    if req.path == "/api/v1/projects" {
        return match req.method.as_str() {
            "GET" => match state.storage.list_projects(&identity.user_id) {
                Ok(list) => HttpResponse::json(200, "OK", json!({ "projects": list })),
                Err(e) => HttpResponse::err(e),
            },
            "POST" => {
                #[derive(Deserialize)]
                struct CreateReq {
                    title: Option<String>,
                }
                let title = serde_json::from_slice::<CreateReq>(&req.body)
                    .ok()
                    .and_then(|r| r.title)
                    .unwrap_or_else(|| "Untitled Lab Project".to_owned());
                match state.storage.create_project(&identity, &title) {
                    Ok(detail) => HttpResponse::json(201, "Created", json!(detail)),
                    Err(e) => HttpResponse::err(e),
                }
            }
            _ => HttpResponse::json(
                405,
                "Method Not Allowed",
                json!({ "error": "method_not_allowed" }),
            ),
        };
    }

    if let Some(rest) = req.path.strip_prefix("/api/v1/projects/") {
        return dispatch_project_route(state, &identity, req, rest);
    }

    if let Some(rest) = req.path.strip_prefix("/api/v1/blobs/") {
        return dispatch_blob_route(state, &identity, req, rest);
    }

    HttpResponse::err(ApiError::NotFound(format!("route {} not found", req.path)))
}

fn dispatch_project_route(
    state: &ServerState,
    identity: &VerifiedIdentity,
    req: &HttpRequest,
    rest: &str,
) -> HttpResponse {
    let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    match (req.method.as_str(), segs.as_slice()) {
        ("GET", [id]) => match state.storage.get_project(identity, id) {
            Ok(d) => HttpResponse::json(200, "OK", json!(d)),
            Err(e) => HttpResponse::err(e),
        },
        ("PATCH", [id]) => {
            #[derive(Deserialize)]
            struct PatchReq {
                title: Option<String>,
                archived: Option<bool>,
            }
            let Ok(body) = serde_json::from_slice::<PatchReq>(&req.body) else {
                return HttpResponse::err(ApiError::BadRequest("invalid JSON".into()));
            };
            match state
                .storage
                .update_project_meta(identity, id, body.title, body.archived)
            {
                Ok(m) => HttpResponse::json(200, "OK", json!(m)),
                Err(e) => HttpResponse::err(e),
            }
        }
        ("DELETE", [id]) => {
            match state
                .storage
                .update_project_meta(identity, id, None, Some(true))
            {
                Ok(m) => HttpResponse::json(200, "OK", json!(m)),
                Err(e) => HttpResponse::err(e),
            }
        }
        ("POST", [id, "commits"]) => {
            let Ok(commit_req) = serde_json::from_slice::<CommitRequest>(&req.body) else {
                return HttpResponse::err(ApiError::BadRequest("invalid commit JSON".into()));
            };
            match state.storage.commit_project(identity, id, commit_req) {
                Ok(res) => HttpResponse::json(200, "OK", json!(res)),
                Err(e) => HttpResponse::err(e),
            }
        }
        ("GET", [id, "revisions"]) => match state.storage.list_revisions(identity, id) {
            Ok(revs) => HttpResponse::json(200, "OK", json!({ "revisions": revs })),
            Err(e) => HttpResponse::err(e),
        },
        ("POST", [id, "revisions", gen_str, "restore"]) => {
            let Ok(target_gen) = gen_str.parse::<u64>() else {
                return HttpResponse::err(ApiError::BadRequest("invalid generation".into()));
            };
            match state.storage.restore_revision(identity, id, target_gen) {
                Ok(res) => HttpResponse::json(200, "OK", json!(res)),
                Err(e) => HttpResponse::err(e),
            }
        }
        ("POST", [id, "tools", "execute"]) => {
            #[derive(Deserialize)]
            struct ToolReq {
                method: String,
                #[serde(default)]
                params: Value,
            }
            let Ok(tool_req) = serde_json::from_slice::<ToolReq>(&req.body) else {
                return HttpResponse::err(ApiError::BadRequest("invalid tool JSON".into()));
            };
            match state
                .storage
                .execute_tool(identity, id, &tool_req.method, &tool_req.params)
            {
                Ok((result, commit)) => HttpResponse::json(
                    200,
                    "OK",
                    json!({
                        "result": result,
                        "generation": commit.generation,
                        "manifest_checksum": commit.manifest_checksum,
                        "detail": commit.detail,
                    }),
                ),
                Err(e) => HttpResponse::err(e),
            }
        }
        ("POST", [id, "export"]) => {
            #[derive(Deserialize)]
            struct ExpReq {
                #[serde(default = "default_wav")]
                format: String,
            }
            fn default_wav() -> String {
                "wav".to_owned()
            }
            let fmt = serde_json::from_slice::<ExpReq>(&req.body)
                .map(|r| r.format)
                .unwrap_or_else(|_| "wav".to_owned());
            match state.storage.export_project(identity, id, &fmt) {
                Ok(exp) => HttpResponse::json(200, "OK", json!(exp)),
                Err(e) => HttpResponse::err(e),
            }
        }
        _ => HttpResponse::err(ApiError::NotFound(format!(
            "project route {} not found",
            req.path
        ))),
    }
}

fn dispatch_blob_route(
    state: &ServerState,
    identity: &VerifiedIdentity,
    req: &HttpRequest,
    rest: &str,
) -> HttpResponse {
    let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    match (req.method.as_str(), segs.as_slice()) {
        ("HEAD", [sha]) => match state.storage.head_blob(sha) {
            Ok(Some(meta)) => HttpResponse {
                status: 200,
                reason: "OK",
                content_type: blob_mime(&meta.ext),
                extra_headers: vec![("Accept-Ranges".into(), "bytes".into())],
                body: Vec::new(),
                head_only_len: Some(meta.byte_size),
            },
            Ok(None) => HttpResponse::err(ApiError::NotFound("blob not found".into())),
            Err(e) => HttpResponse::err(e),
        },
        ("PUT", [sha]) => {
            let ext = req.query.get("ext").map(String::as_str).unwrap_or("wav");
            let kind = req.query.get("kind").map(String::as_str).unwrap_or("stem");
            match state.storage.put_blob(identity, sha, ext, kind, &req.body) {
                Ok(meta) => HttpResponse::json(200, "OK", json!(meta)),
                Err(e) => HttpResponse::err(e),
            }
        }
        ("GET", [sha]) => {
            let range = req.headers.get("range").and_then(|r| parse_byte_range(r));
            match state.storage.get_blob(sha, range) {
                Ok(blob) => {
                    let mime = blob_mime(&blob.meta.ext);
                    if let Some((start, end, total)) = blob.range {
                        let mut resp =
                            HttpResponse::bytes(206, "Partial Content", mime, blob.bytes);
                        resp.extra_headers
                            .push(("Accept-Ranges".into(), "bytes".into()));
                        resp.extra_headers.push((
                            "Content-Range".into(),
                            format!("bytes {start}-{end}/{total}"),
                        ));
                        resp
                    } else {
                        let mut resp = HttpResponse::bytes(200, "OK", mime, blob.bytes);
                        resp.extra_headers
                            .push(("Accept-Ranges".into(), "bytes".into()));
                        resp
                    }
                }
                Err(e) => HttpResponse::err(e),
            }
        }
        ("GET", [sha, "peaks"]) => match state.storage.get_blob_peaks(sha) {
            Ok(peaks) => HttpResponse::json(200, "OK", json!({ "peaks": peaks })),
            Err(e) => HttpResponse::err(e),
        },
        _ => HttpResponse::err(ApiError::NotFound("blob route not found".into())),
    }
}

fn parse_byte_range(header: &str) -> Option<(u64, Option<u64>)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = if end_s.trim().is_empty() {
        None
    } else {
        Some(end_s.trim().parse::<u64>().ok()?)
    };
    Some((start, end))
}

fn blob_mime(ext: &str) -> &'static str {
    match ext {
        "wav" => "audio/wav",
        "qoa" => "application/octet-stream",
        _ => "application/octet-stream",
    }
}

fn not_found() -> HttpResponse {
    HttpResponse::bytes(
        404,
        "Not Found",
        "text/plain; charset=utf-8",
        b"Not Found".to_vec(),
    )
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

/// Decodes `%XX` escapes in a URL path; `None` if one is malformed or the result is not UTF-8.
fn percent_decode(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `root` joined with a relative URL path, if every segment is a plain name (no `..`, `.`, empty segment,
/// backslash or NUL), so a request cannot leave `root`.
fn join_safe(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel = percent_decode(rel)?;
    let plain =
        |seg: &str| !seg.is_empty() && seg != "." && seg != ".." && !seg.contains(['\\', '\0']);
    rel.split('/').all(plain).then(|| root.join(rel))
}

/// Files from the optional instrument directory (flat, `/plugins/<file>`) and preset tree
/// (`/patches/<path>`).
fn extra_asset(assets: &AssetPaths, path: &str) -> Option<PathBuf> {
    if let Some(name) = path.strip_prefix("/plugins/") {
        let name = percent_decode(name)?;
        if name.contains('/') {
            return None;
        }
        return join_safe(assets.instruments_dir.as_deref()?, &name);
    }
    if let Some(rel) = path.strip_prefix("/patches/") {
        return join_safe(assets.presets_dir.as_deref()?, rel);
    }
    None
}

fn dispatch_static(assets: &AssetPaths, path: &str) -> HttpResponse {
    let (file_path, mime): (&PathBuf, &'static str) = match path {
        "/" | "/index.html" => (
            &assets.saas_web_dir.join("index.html"),
            "text/html; charset=utf-8",
        ),
        "/styles.css" => (
            &assets.saas_web_dir.join("styles.css"),
            "text/css; charset=utf-8",
        ),
        "/studio-bridge.js" => (
            &assets.saas_web_dir.join("studio-bridge.js"),
            "application/javascript; charset=utf-8",
        ),
        "/studio-app.js" => (
            &assets.saas_web_dir.join("studio-app.js"),
            "application/javascript; charset=utf-8",
        ),
        "/worklet.js" => (
            &assets.core_web_dir.join("worklet.js"),
            "application/javascript; charset=utf-8",
        ),
        "/opfs-worker.js" => (
            &assets.core_web_dir.join("opfs-worker.js"),
            "application/javascript; charset=utf-8",
        ),
        // `worklet.js` imports `instrument-slot.js`; the others run Worker-rendered web instruments.
        "/instrument-slot.js"
        | "/instrument-worker.js"
        | "/instrument-host.js"
        | "/instrument-presets.js" => (
            &assets.core_web_dir.join(&path[1..]),
            "application/javascript; charset=utf-8",
        ),
        "/lib/render-ring.js" => (&assets.ring_js, "application/javascript; charset=utf-8"),
        "/glyphwork.js" => (
            &assets.glyphwork_js,
            "application/javascript; charset=utf-8",
        ),
        "/grimoire_web.wasm" => (&assets.grimoire_wasm, "application/wasm"),
        "/plugins/familiar_gain.wasm" => (&assets.plugin_wasm, "application/wasm"),
        _ => {
            if let Some(file_path) = extra_asset(assets, path) {
                return match fs::read(&file_path) {
                    Ok(bytes) => HttpResponse::bytes(200, "OK", content_type(path), bytes),
                    Err(_) => not_found(),
                };
            }
            return not_found();
        }
    };

    match fs::read(file_path) {
        Ok(bytes) => HttpResponse::bytes(200, "OK", mime, bytes),
        Err(_) => HttpResponse::bytes(
            404,
            "Not Found",
            "text/plain; charset=utf-8",
            format!("Asset missing: {}", file_path.display()).into_bytes(),
        ),
    }
}

fn write_response(stream: &mut TcpStream, resp: HttpResponse) {
    let content_len = resp.head_only_len.unwrap_or(resp.body.len() as u64);
    let mut header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: require-corp\r\nCache-Control: no-store\r\nConnection: close\r\n",
        resp.status, resp.reason, resp.content_type, content_len
    );
    for (k, v) in resp.extra_headers {
        header.push_str(&format!("{k}: {v}\r\n"));
    }
    header.push_str("\r\n");

    let _ = stream.write_all(header.as_bytes());
    if resp.head_only_len.is_none() && !resp.body.is_empty() {
        let _ = stream.write_all(&resp.body);
    }
}
