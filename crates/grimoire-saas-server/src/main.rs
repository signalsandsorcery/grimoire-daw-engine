//! Binary entry point for `grimoire-saas-server`.

use std::env;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use grimoire_saas_server::RunningServer;

fn main() {
    let mut bind = "127.0.0.1:8787".to_owned();
    let mut data_dir = PathBuf::from(r"C:\Users\steve\sas-lab\.studio-saas-data");

    let args: Vec<String> = env::args().collect();
    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--bind" if i + 1 < args.len() => {
                bind = args[i + 1].clone();
                i += 2;
            }
            "--data-dir" if i + 1 < args.len() => {
                data_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            _ => i += 1,
        }
    }

    let srv = RunningServer::start_local(&bind, &data_dir).expect("start grimoire-saas-server");
    println!(
        "Signals & Sorcery Studio SaaS Server listening at http://{}",
        srv.addr()
    );
    println!(
        "Persisting Tapestry stores & CAS blobs under {}",
        data_dir.display()
    );

    loop {
        thread::sleep(Duration::from_secs(60));
    }
}
