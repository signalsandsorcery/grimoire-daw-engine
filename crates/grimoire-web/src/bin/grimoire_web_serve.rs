//! Zero-dependency local HTTP server with COOP/COEP headers for running `grimoire-web` in a browser.

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};

fn content_type(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".wasm") {
        "application/wasm"
    } else {
        "application/octet-stream"
    }
}

fn handle_client(
    mut stream: TcpStream,
    web_dir: &Path,
    wasm_path: &Path,
    plugin_wasm_path: &Path,
    glyphwork_path: &Path,
) {
    let mut buf = [0u8; 2048];
    let Ok(n) = stream.read(&mut buf) else {
        return;
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let target = req
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");
    let clean = target.split('?').next().unwrap_or("/");

    let (status, mime, body) = match clean {
        "/" | "/index.html" => match fs::read(web_dir.join("index.html")) {
            Ok(b) => ("200 OK", content_type(".html"), b),
            Err(_) => (
                "404 Not Found",
                "text/plain",
                b"index.html not found".to_vec(),
            ),
        },
        "/app.js" => match fs::read(web_dir.join("app.js")) {
            Ok(b) => ("200 OK", content_type(".js"), b),
            Err(_) => ("404 Not Found", "text/plain", b"app.js not found".to_vec()),
        },
        "/worklet.js" => match fs::read(web_dir.join("worklet.js")) {
            Ok(b) => ("200 OK", content_type(".js"), b),
            Err(_) => (
                "404 Not Found",
                "text/plain",
                b"worklet.js not found".to_vec(),
            ),
        },
        "/opfs-worker.js" => match fs::read(web_dir.join("opfs-worker.js")) {
            Ok(b) => ("200 OK", content_type(".js"), b),
            Err(_) => (
                "404 Not Found",
                "text/plain",
                b"opfs-worker.js not found".to_vec(),
            ),
        },
        "/glyphwork.js" => match fs::read(glyphwork_path) {
            Ok(b) => ("200 OK", content_type(".js"), b),
            Err(_) => (
                "404 Not Found",
                "text/plain",
                b"glyphwork.js not found".to_vec(),
            ),
        },
        "/grimoire_web.wasm" => match fs::read(wasm_path) {
            Ok(b) => ("200 OK", content_type(".wasm"), b),
            Err(_) => (
                "404 Not Found",
                "text/plain",
                b"grimoire_web.wasm not found (build with --target wasm32-unknown-unknown)"
                    .to_vec(),
            ),
        },
        "/plugins/familiar_gain.wasm" => match fs::read(plugin_wasm_path) {
            Ok(b) => ("200 OK", content_type(".wasm"), b),
            Err(_) => (
                "404 Not Found",
                "text/plain",
                b"familiar_gain_wasm.wasm not found".to_vec(),
            ),
        },
        _ => ("404 Not Found", "text/plain", b"Not Found".to_vec()),
    };

    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: require-corp\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&body);
}

fn main() {
    let addr = env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:8787".to_string());
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let web_dir = manifest_dir.join("web");
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(&manifest_dir);
    let release_dir = workspace_root
        .join("target")
        .join("wasm32-unknown-unknown")
        .join("release");
    let wasm_path = release_dir.join("grimoire_web.wasm");
    let plugin_wasm_path = release_dir.join("familiar_gain_wasm.wasm");
    let glyphwork_path = workspace_root
        .parent()
        .unwrap_or(workspace_root)
        .join("glyphwork-audio-ui")
        .join("dist")
        .join("index.js");

    let listener = TcpListener::bind(&addr).expect("bind local HTTP server");
    println!("Grimoire Web dev server listening at http://{addr}");
    println!("Serving WASM from {}", wasm_path.display());

    for stream in listener.incoming().flatten() {
        handle_client(
            stream,
            &web_dir,
            &wasm_path,
            &plugin_wasm_path,
            &glyphwork_path,
        );
    }
}
