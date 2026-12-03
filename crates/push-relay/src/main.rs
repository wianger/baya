//! `push-relay --root <dir>`: the push relay. Reads
//! `<dir>/push-relay.toml`, waits for tailscaled, listens on this device's
//! Tailscale addresses and prints `online <device id> <address>…` once it
//! does.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use core_schema::control::PeerRole;
use net_tailscale::{LinkConfig, PUSH_PORT, Tailnet};
use push_relay::config::Config;
use push_relay::fcm::Fcm;

#[expect(clippy::print_stderr, reason = "the relay's log is its stderr")]
fn fail(message: &str) -> ExitCode {
    eprintln!("push-relay: {message}");
    ExitCode::FAILURE
}

async fn run(root: PathBuf) -> Result<(), String> {
    let config = Config::load(&root)?;
    let account = std::fs::read_to_string(&config.service_account)
        .map_err(|e| format!("{}: {e}", config.service_account.display()))?;
    let fcm = Arc::new(Fcm::new(&account, &config.fcm_url)?);
    let tailnet = Tailnet::start(config.tailnet, PeerRole::Relay, LinkConfig::default())
        .await
        .map_err(|e| e.to_string())?;
    let listener = tailnet
        .listen_push(PUSH_PORT)
        .await
        .map_err(|e| format!("listening on port {PUSH_PORT}: {e}"))?;
    let mut line = format!("online {}", tailnet.me().id);
    for ip in &tailnet.me().addrs {
        line.push(' ');
        line.push_str(&std::net::SocketAddr::new(*ip, PUSH_PORT).to_string());
    }
    let mut stdout = std::io::stdout();
    writeln!(stdout, "{line}")
        .and_then(|()| stdout.flush())
        .map_err(|e| e.to_string())?;
    push_relay::serve(listener, fcm).await;
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [flag, root] = args.as_slice() else {
        return fail("usage: push-relay --root <dir>");
    };
    if flag != "--root" {
        return fail("usage: push-relay --root <dir>");
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fail(&format!("cannot start the async runtime: {e}")),
    };
    match runtime.block_on(run(PathBuf::from(root))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e),
    }
}
