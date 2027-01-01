//! Binary entry point for `grimoire-saas-server`.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use grimoire_saas_server::RunningServer;
use grimoire_saas_server::auth::{LocalDevAuthProvider, PERSONA_VAR};

const USAGE: &str = "\
Usage: grimoire-saas-server [--bind <address:port>] [--data-dir <folder>] [--allow-insecure-remote-dev]

  --bind <address:port>   where it listens (127.0.0.1:8787)
  --data-dir <folder>     where projects and sounds are kept; else GRIMOIRE_DATA_DIR, else ./.grimoire-saas-data
  --allow-insecure-remote-dev
                          let --bind name an address that other computers can reach. The development sign-in asks for
                          no password: everyone who reaches the server can read and change every project.

GRIMOIRE_DEV_USER_ID names the user of a request that names none (user_local_dev).";

struct Options {
    bind: String,
    data_dir: PathBuf,
    insecure_remote: bool,
}

/// The options of the command line; `data_dir` is the value of `GRIMOIRE_DATA_DIR`. What it does not know is refused, so
/// that a misspelt option is not taken for its default.
fn options(
    args: impl Iterator<Item = OsString>,
    data_dir: Option<OsString>,
) -> Result<Options, String> {
    let mut o = Options {
        bind: "127.0.0.1:8787".to_owned(),
        data_dir: data_dir
            .filter(|d| !d.is_empty())
            .map_or_else(|| PathBuf::from(".grimoire-saas-data"), PathBuf::from),
        insecure_remote: false,
    };
    let mut args = args;
    while let Some(arg) = args.next() {
        let mut value =
            || (args.next()).ok_or_else(|| format!("{} needs a value", arg.to_string_lossy()));
        match arg.to_str() {
            Some("--bind") => {
                o.bind = (value()?.into_string()).map_err(|v| format!("--bind {v:?}: not text"))?;
            }
            Some("--data-dir") => o.data_dir = PathBuf::from(value()?),
            Some("--allow-insecure-remote-dev") => o.insecure_remote = true,
            _ => return Err(format!("unknown option {}", arg.to_string_lossy())),
        }
    }
    Ok(o)
}

fn start(o: &Options) -> Result<RunningServer, String> {
    let persona = env::var_os(PERSONA_VAR).map(|v| v.to_string_lossy().into_owned());
    let auth = LocalDevAuthProvider::with_default(persona.as_deref())?;
    if !o.insecure_remote {
        return RunningServer::start(&o.bind, &o.data_dir, Arc::new(auth));
    }
    let srv = RunningServer::start_insecure_remote(&o.bind, &o.data_dir, auth)?;
    if !srv.addr().ip().to_canonical().is_loopback() {
        eprintln!(
            "WARNING: {} can be reached from other computers, and the development sign-in asks for no password.\n\
             WARNING: everyone who reaches it can read and change every project. Stop it when you are done.",
            srv.addr()
        );
    }
    Ok(srv)
}

fn main() -> ExitCode {
    if env::args_os().skip(1).any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let o = match options(env::args_os().skip(1), env::var_os("GRIMOIRE_DATA_DIR")) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("grimoire-saas-server: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let srv = match start(&o) {
        Ok(srv) => srv,
        Err(e) => {
            eprintln!("grimoire-saas-server: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "Signals & Sorcery Lab SaaS Server listening at http://{}",
        srv.addr()
    );
    println!(
        "Persisting Tapestry stores & CAS blobs under {}",
        o.data_dir.display()
    );

    loop {
        thread::sleep(Duration::from_secs(60));
    }
}
