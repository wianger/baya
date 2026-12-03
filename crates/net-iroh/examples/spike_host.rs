//! Host side of the P3 real-device spike.
//!
//! ```text
//! cargo run -p net-iroh --example spike_host [-- --mismatch]
//! ```
//!
//! 1. Shows an enrollment ticket (also written to `spike-ticket.txt`) and
//!    waits for the phone's Admin to enroll this host.
//! 2. Accepts the Admin and streams ticks on Ch1-Live at 10 Hz (`[seq u64
//!    BE][host ms u64 BE]`), printing every path change and the phone's
//!    acknowledgements.
//!
//! With `--mismatch`, step 2 instead restarts as build `9.9.9-spike` of
//! another schema and answers every connection with a Reject, to show the
//! phone's upgrade prompt.

#![expect(clippy::print_stdout, reason = "a manual test tool reports on stdout")]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use core_ports::{Channel, Duplex as _, Transport as _};
use core_schema::frozen::hello::{BuildVersion, Reject, RejectReason};
use futures::StreamExt as _;
use net_iroh::{EnrollListener, Incoming, IrohTransport, Network, PeerRole, ticket_to_text};

fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    getrandom::fill(&mut out).expect("OS randomness");
    out
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

#[tokio::main]
async fn main() {
    // `RUST_LOG=iroh=debug` shows path selection and relay traffic.
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let mismatch = std::env::args().any(|a| a == "--mismatch");
    let secret: [u8; 32] = random();
    let version = BuildVersion::new(env!("CARGO_PKG_VERSION")).unwrap();
    let network = Network::internet(Vec::new());

    let mut listener = EnrollListener::bind(
        secret,
        random(),
        "spike-host".to_owned(),
        version.clone(),
        &network,
    )
    .await
    .unwrap();
    let ticket = ticket_to_text(&listener.ticket().await);
    std::fs::write("spike-ticket.txt", &ticket).unwrap();
    println!("ticket (also in spike-ticket.txt):\n{ticket}\n");
    let enrolled = loop {
        match listener.next().await {
            Ok(enrolled) => break enrolled,
            Err(e) => println!("enrollment attempt failed: {e}"),
        }
    };
    println!("enrolled by Admin {:?}", enrolled.chain);

    // Same endpoint: the phone dials the ticket's addresses right away.
    let node = listener
        .into_node(enrolled, vec![PeerRole::Admin, PeerRole::Client])
        .await
        .unwrap();
    if mismatch {
        // Come back as another build, as after a one-sided upgrade.
        node.close().await;
        return serve_mismatch(secret).await;
    }
    println!("listening as {:?}", node.id());
    while let Some(incoming) = node.accept().await {
        match incoming {
            Incoming::Connected(transport) => {
                tokio::spawn(serve(transport));
            }
            Incoming::Rejected { remote, error } => println!("rejected {remote:?}: {error}"),
        }
    }
}

async fn serve(transport: IrohTransport) {
    let peer = transport.peer().clone();
    println!("connected: {} ({:?})", peer.label, peer.role);
    let mut paths = transport.path_changes();
    let watch = async {
        while let Some(path) = paths.next().await {
            println!("path: {path:?}");
        }
    };
    let ticks = async {
        let mut stream = transport.open(Channel::Live).await.unwrap();
        let mut seq = 0u64;
        let mut interval = tokio::time::interval(Duration::from_millis(100));
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    let mut frame = seq.to_be_bytes().to_vec();
                    frame.extend_from_slice(&now_ms().to_be_bytes());
                    if let Err(e) = stream.send(frame).await {
                        println!("send failed at {seq}: {e}");
                        break;
                    }
                    seq += 1;
                }
                ack = stream.recv() => match ack {
                    Ok(Some(ack)) if ack.len() == 8 => {
                        let acked = u64::from_be_bytes(ack.try_into().unwrap());
                        println!("ack {acked} (sent {seq}, path {:?})", transport.path().kind);
                    }
                    other => {
                        println!("ack stream ended: {other:?}");
                        break;
                    }
                },
            }
        }
    };
    tokio::join!(watch, ticks);
    println!("connection ended: {:?}", transport.closed().await);
}

/// Answers like a host built from another schema.
async fn serve_mismatch(secret: [u8; 32]) {
    let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::N0)
        .secret_key(iroh::SecretKey::from_bytes(&secret))
        .alpns(vec![core_schema::net::ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    println!("answering every connection as build 9.9.9-spike");
    while let Some(incoming) = endpoint.accept().await {
        tokio::spawn(async move {
            let Ok(conn) = incoming.accept().unwrap().await else {
                return;
            };
            let Ok((mut send, mut recv)) = conn.accept_bi().await else {
                return;
            };
            let mut buf = [0; 64];
            let _ = recv.read(&mut buf).await;
            let reject = Reject {
                reason: RejectReason::VersionMismatch,
                build_version: BuildVersion::new("9.9.9-spike").unwrap(),
            };
            let _ = send.write_all(&reject.encode()).await;
            let _ = send.finish();
            println!("rejected {}: {:?}", conn.remote_id(), conn.closed().await);
        });
    }
}
