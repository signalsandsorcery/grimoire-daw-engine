//! Zero-dependency local HTTP server with COOP/COEP headers for running `grimoire-web` in a browser.

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};

fn content_type(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") || path.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".wasm") {
        "application/wasm"
    } else {
        "application/octet-stream"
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

/// Files served besides the fixed routes: this crate's `web/instrument-*` pages, Aethergate's render-ring
/// module, and, when configured, web instrument builds and presets from local directories (instruments are
/// loaded at runtime and never bundled into this crate).
struct Extra {
    ring_js: PathBuf,
    instruments_dir: Option<PathBuf>,
    presets_dir: Option<PathBuf>,
}

fn extra_file(clean: &str, web_dir: &Path, extra: &Extra) -> Option<PathBuf> {
    if let Some(name) = clean.strip_prefix("/instrument-") {
        return join_safe(web_dir, &format!("instrument-{name}")).filter(|_| !name.contains('/'));
    }
    if clean == "/lib/render-ring.js" {
        return Some(extra.ring_js.clone());
    }
    if let Some(name) = clean.strip_prefix("/plugins/") {
        return join_safe(extra.instruments_dir.as_deref()?, name).filter(|_| !name.contains('/'));
    }
    if let Some(rel) = clean.strip_prefix("/patches/") {
        return join_safe(extra.presets_dir.as_deref()?, rel);
    }
    None
}

fn handle_client(
    mut stream: TcpStream,
    web_dir: &Path,
    wasm_path: &Path,
    plugin_wasm_path: &Path,
    glyphwork_path: &Path,
    extra: &Extra,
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
        other => match extra_file(other, web_dir, extra)
            .and_then(|p| fs::read(&p).ok().map(|b| (p, b)))
        {
            Some((p, b)) => ("200 OK", content_type(&p.to_string_lossy()), b),
            None => ("404 Not Found", "text/plain", b"Not Found".to_vec()),
        },
    };

    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: require-corp\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    if env::var_os("GRIMOIRE_WEB_LOG").is_some() {
        eprintln!("{status} {target} ({} bytes)", body.len());
    }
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

    // Aethergate's render-ring module from the sibling checkout (or AETHERGATE_RING_JS); web instrument builds
    // from GRIMOIRE_WEB_INSTRUMENTS (served at /plugins/) and presets from GRIMOIRE_WEB_PRESETS (at /patches/).
    let extra = Extra {
        ring_js: env::var_os("AETHERGATE_RING_JS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                workspace_root
                    .parent()
                    .unwrap_or(workspace_root)
                    .join("aethergate-audio-platform/crates/aethergate-web/js/render-ring.js")
            }),
        instruments_dir: env::var_os("GRIMOIRE_WEB_INSTRUMENTS").map(PathBuf::from),
        presets_dir: env::var_os("GRIMOIRE_WEB_PRESETS").map(PathBuf::from),
    };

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
            &extra,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_files_stay_inside_their_directories() {
        let extra = Extra {
            ring_js: PathBuf::from("/ag/render-ring.js"),
            instruments_dir: Some(PathBuf::from("/inst")),
            presets_dir: Some(PathBuf::from("/presets")),
        };
        let web = Path::new("/web");
        let f = |p: &str| extra_file(p, web, &extra);
        assert_eq!(
            f("/instrument-host.js"),
            Some(PathBuf::from("/web/instrument-host.js"))
        );
        assert_eq!(
            f("/lib/render-ring.js"),
            Some(PathBuf::from("/ag/render-ring.js"))
        );
        assert_eq!(
            f("/plugins/surge_headless.wasm"),
            Some(PathBuf::from("/inst/surge_headless.wasm"))
        );
        assert_eq!(
            f("/patches/Pads/Bell%20Pad.fxp"),
            Some(PathBuf::from("/presets/Pads/Bell Pad.fxp"))
        );
        for bad in [
            "/patches/../secret",
            "/patches/%2e%2e/secret",
            "/patches/a//b",
            "/patches/a%5cb",
            "/patches/a%00b",
            "/patches/a%zz",
            "/plugins/sub/x.wasm",
            "/instrument-x/../../etc",
            "/elsewhere.js",
        ] {
            assert_eq!(f(bad), None, "{bad}");
        }
        let unconfigured = Extra {
            ring_js: PathBuf::new(),
            instruments_dir: None,
            presets_dir: None,
        };
        assert_eq!(extra_file("/plugins/x.wasm", web, &unconfigured), None);
    }
}
