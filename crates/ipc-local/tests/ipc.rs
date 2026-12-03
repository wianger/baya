//! ipc-local against the shared `WorkerIpc` contract, plus its own
//! endpoint rules.

use core_ports::{PortError, WorkerEndpoint, WorkerIpc as _};
use ipc_local::LocalIpc;

#[cfg(unix)]
fn endpoint(dir: &tempfile::TempDir, name: &str) -> WorkerEndpoint {
    WorkerEndpoint(
        dir.path()
            .join("run")
            .join(name)
            .to_str()
            .unwrap()
            .to_owned(),
    )
}

#[cfg(windows)]
fn endpoint(_dir: &tempfile::TempDir, name: &str) -> WorkerEndpoint {
    WorkerEndpoint(format!(
        r"\\.\pipe\cockpit-test-{}-{name}",
        std::process::id()
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn local_ipc_meets_the_contract() {
    let dir = tempfile::tempdir().unwrap();
    testkit::contract::worker_ipc(&LocalIpc, &endpoint(&dir, "contract")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_endpoints_are_refused() {
    let too_long = WorkerEndpoint(format!("/tmp/{}", "x".repeat(300)));
    assert!(matches!(
        LocalIpc.listen(&too_long).await,
        Err(PortError::Refused(_))
    ));
    let relative = WorkerEndpoint("worker.sock".to_owned());
    assert!(matches!(
        LocalIpc.listen(&relative).await,
        Err(PortError::Refused(_))
    ));
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::PermissionsExt as _;

    use core_ports::{Duplex as _, PortError, WorkerIpc as _, WorkerListener as _};
    use ipc_local::LocalIpc;

    use super::endpoint;

    #[tokio::test(flavor = "multi_thread")]
    async fn the_socket_directory_is_created_private_and_must_stay_private() {
        let dir = tempfile::tempdir().unwrap();
        let socket = endpoint(&dir, "w.sock");
        let listener = LocalIpc.listen(&socket).await.unwrap();
        let run = dir.path().join("run");
        assert_eq!(
            std::fs::metadata(&run).unwrap().permissions().mode() & 0o7777,
            0o700
        );
        drop(listener);

        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o750)).unwrap();
        assert!(matches!(
            LocalIpc.listen(&socket).await,
            Err(PortError::Refused(_))
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_dead_listeners_socket_is_replaced_but_a_live_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let socket = endpoint(&dir, "w.sock");
        // A crashed worker leaves its socket file behind: std's listener
        // does not remove it on drop.
        let path = std::path::Path::new(&socket.0);
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(path.parent().unwrap())
            .unwrap();
        drop(std::os::unix::net::UnixListener::bind(path).unwrap());
        assert!(path.exists());

        let mut listener = LocalIpc.listen(&socket).await.unwrap();
        let mut client = LocalIpc.connect(&socket).await.unwrap();
        let mut server = listener.accept().await.unwrap();
        client.send(b"up".to_vec()).await.unwrap();
        assert_eq!(server.recv().await.unwrap(), Some(b"up".to_vec()));
        assert!(matches!(
            LocalIpc.listen(&socket).await,
            Err(PortError::Refused(_))
        ));
    }
}
