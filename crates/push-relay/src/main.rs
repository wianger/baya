//! `push-relay --root <dir>`: the push relay. Reads
//! `<dir>/push-relay.toml`, keeps its key and the CRL in `<dir>`. Prints
//! `relay <node id>`, then `online <relay URLs and direct addresses>`
//! once reachable: what hosts put in their `[push]` table.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use core_schema::frozen::hello::BuildVersion;
use core_schema::hex::hex;
use net_iroh::PushListener;
use push_relay::config::Config;
use push_relay::fcm::Fcm;
use push_relay::store::Store;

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
    let store = Arc::new(Store::new(&root));
    let ring = store.ring(config.root_key)?;
    let version = BuildVersion::new(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
    let listener = PushListener::bind(store.secret_key()?, config.network, ring, version)
        .await
        .map_err(|e| e.to_string())?;
    let listener = Arc::new(listener);
    let mut stdout = std::io::stdout();
    let say = |stdout: &mut std::io::Stdout, line: String| {
        writeln!(stdout, "{line}").and_then(|()| stdout.flush())
    };
    say(&mut stdout, format!("relay {}", hex(&listener.id().0))).map_err(|e| e.to_string())?;
    listener.online().await;
    let addr = listener.addr();
    let mut line = "online".to_owned();
    for addr in addr
        .relays
        .into_iter()
        .chain(addr.direct.iter().map(ToString::to_string))
    {
        line.push(' ');
        line.push_str(&addr);
    }
    say(&mut stdout, line).map_err(|e| e.to_string())?;
    push_relay::serve(listener, fcm, store).await;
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
