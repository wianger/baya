//! An in-memory Tailnet for tests (feature `fake`): nodes the test adds,
//! changes and removes, seen through the same LocalAPI calls the real one
//! answers.
//!
//! In process, a [`crate::Tailnet`] reads it directly
//! ([`crate::Tailnet::start_fake`]). For another process, [`FakeTailnet::serve`]
//! answers the LocalAPI over HTTP/1.0 on a Unix socket or named pipe, so the
//! process under test runs the real client against it.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::localapi::{ApiError, Bus, LocalApi, PeerStatus, Status, WhoIs, WhoIsNode};

/// One node of a [`FakeTailnet`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeNode {
    /// Its stable node ID, which becomes its `DeviceId`.
    pub stable_id: String,
    pub host_name: String,
    /// Its addresses; tests use distinct loopback ones (`127.0.0.x`).
    pub ips: Vec<IpAddr>,
    pub user: i64,
    pub tags: Vec<String>,
    pub shared_in: bool,
    pub expired: bool,
    /// Empty: reached through a relay.
    pub cur_addr: String,
    pub relay: String,
}

impl FakeNode {
    /// An untagged node of `user` at `ip`, reached directly.
    #[must_use]
    pub fn new(stable_id: &str, ip: IpAddr, user: i64) -> Self {
        Self {
            stable_id: stable_id.to_owned(),
            host_name: stable_id.to_lowercase(),
            ips: vec![ip],
            user,
            tags: Vec::new(),
            shared_in: false,
            expired: false,
            cur_addr: format!("{ip}:41641"),
            relay: "tok".to_owned(),
        }
    }

    /// The same node, tagged.
    #[must_use]
    pub fn tagged(mut self, tag: &str) -> Self {
        self.tags.push(tag.to_owned());
        self
    }

    fn status(&self) -> PeerStatus {
        PeerStatus {
            id: self.stable_id.clone(),
            host_name: self.host_name.clone(),
            dns_name: format!("{}.fake.ts.net.", self.host_name),
            tailscale_ips: Some(self.ips.clone()),
            tags: (!self.tags.is_empty()).then(|| self.tags.clone()),
            user_id: self.user,
            sharee_node: self.shared_in,
            expired: self.expired,
            cur_addr: self.cur_addr.clone(),
            relay: self.relay.clone(),
        }
    }

    fn whois(&self) -> WhoIs {
        WhoIs {
            node: WhoIsNode {
                stable_id: self.stable_id.clone(),
                name: format!("{}.fake.ts.net.", self.host_name),
                user: self.user,
                sharer: i64::from(self.shared_in) * 99,
                tags: (!self.tags.is_empty()).then(|| self.tags.clone()),
                expired: self.expired,
                addresses: self.ips.iter().map(|ip| format!("{ip}/32")).collect(),
            },
        }
    }
}

#[derive(Debug)]
struct Inner {
    nodes: Mutex<BTreeMap<String, FakeNode>>,
    changes: watch::Sender<u64>,
    /// The IPN bus cannot be watched.
    no_bus: std::sync::atomic::AtomicBool,
}

/// A Tailnet of [`FakeNode`]s. Clones share it.
#[derive(Clone, Debug)]
pub struct FakeTailnet {
    inner: Arc<Inner>,
}

impl Default for FakeTailnet {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeTailnet {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                nodes: Mutex::new(BTreeMap::new()),
                changes: watch::Sender::new(0),
                no_bus: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    fn changed(&self) {
        self.inner.changes.send_modify(|n| *n += 1);
    }

    /// Adds `node`, or replaces the node with its ID.
    pub fn upsert(&self, node: FakeNode) {
        self.inner
            .nodes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(node.stable_id.clone(), node);
        self.changed();
    }

    /// Removes a node from the Tailnet.
    pub fn remove(&self, stable_id: &str) {
        self.inner
            .nodes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(stable_id);
        self.changed();
    }

    /// Changes a node in place.
    ///
    /// # Panics
    /// No node has the ID.
    pub fn update(&self, stable_id: &str, change: impl FnOnce(&mut FakeNode)) {
        change(
            self.inner
                .nodes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(stable_id)
                .expect("a node of the fake Tailnet"),
        );
        self.changed();
    }

    /// Refuses every watch of the IPN bus from now on, or no longer.
    pub fn refuse_bus(&self, refuse: bool) {
        self.inner
            .no_bus
            .store(refuse, std::sync::atomic::Ordering::Relaxed);
    }

    /// The LocalAPI as the node `stable_id` sees it.
    pub(crate) fn api(&self, stable_id: &str) -> MemApi {
        MemApi {
            net: self.clone(),
            me: stable_id.to_owned(),
        }
    }

    /// Serves the LocalAPI as the node `stable_id` sees it, on a Unix
    /// socket at `endpoint` or a named pipe of that name, until the
    /// returned server is dropped.
    ///
    /// # Errors
    /// The endpoint cannot be created.
    pub fn serve(&self, stable_id: &str, endpoint: &str) -> io::Result<FakeServer> {
        let api = Arc::new(self.api(stable_id));
        let task = listen(endpoint, api)?;
        Ok(FakeServer { task })
    }
}

/// Answers the LocalAPI until dropped.
#[derive(Debug)]
pub struct FakeServer {
    task: JoinHandle<()>,
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MemApi {
    net: FakeTailnet,
    me: String,
}

impl LocalApi for MemApi {
    type Bus = MemBus;

    fn status(&self) -> impl Future<Output = Result<Status, ApiError>> + Send {
        let nodes = self
            .net
            .inner
            .nodes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::future::ready(Ok(Status {
            backend_state: if nodes.contains_key(&self.me) {
                "Running"
            } else {
                "NeedsLogin"
            }
            .to_owned(),
            self_: nodes.get(&self.me).map(FakeNode::status),
            peer: Some(
                nodes
                    .values()
                    .filter(|n| n.stable_id != self.me)
                    .map(|n| (format!("nodekey:{}", n.stable_id), n.status()))
                    .collect(),
            ),
            user: None,
        }))
    }

    fn whois(
        &self,
        addr: SocketAddr,
    ) -> impl Future<Output = Result<Option<WhoIs>, ApiError>> + Send {
        let nodes = self
            .net
            .inner
            .nodes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::future::ready(Ok(nodes
            .values()
            .find(|n| n.ips.contains(&addr.ip()))
            .map(FakeNode::whois)))
    }

    fn watch(&self) -> impl Future<Output = Result<MemBus, ApiError>> + Send {
        if self
            .net
            .inner
            .no_bus
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return std::future::ready(Err(ApiError::Status("403 to watch-ipn-bus".to_owned())));
        }
        let mut changes = self.net.inner.changes.subscribe();
        changes.mark_changed();
        std::future::ready(Ok(MemBus { changes }))
    }
}

#[derive(Debug)]
pub(crate) struct MemBus {
    changes: watch::Receiver<u64>,
}

impl Bus for MemBus {
    async fn changed(&mut self) -> Result<(), ApiError> {
        self.changes
            .changed()
            .await
            .map_err(|_| ApiError::Unreachable("the fake Tailnet is gone".to_owned()))
    }
}

#[cfg(unix)]
fn listen(endpoint: &str, api: Arc<MemApi>) -> io::Result<JoinHandle<()>> {
    let listener = tokio::net::UnixListener::bind(endpoint)?;
    Ok(tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            tokio::spawn(answer(conn, Arc::clone(&api)));
        }
    }))
}

#[cfg(windows)]
fn listen(endpoint: &str, api: Arc<MemApi>) -> io::Result<JoinHandle<()>> {
    use tokio::net::windows::named_pipe::ServerOptions;
    let name = endpoint.to_owned();
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(&name)?;
    Ok(tokio::spawn(async move {
        loop {
            if server.connect().await.is_err() {
                return;
            }
            let Ok(next) = ServerOptions::new().create(&name) else {
                return;
            };
            let conn = std::mem::replace(&mut server, next);
            tokio::spawn(answer(conn, Arc::clone(&api)));
        }
    }))
}

/// Answers one HTTP/1.0 request.
async fn answer<S: AsyncRead + AsyncWrite + Unpin>(conn: S, api: Arc<MemApi>) {
    let mut conn = BufReader::new(conn);
    let mut line = String::new();
    if conn.read_line(&mut line).await.is_err() {
        return;
    }
    let target = line.split(' ').nth(1).unwrap_or_default().to_owned();
    loop {
        let mut header = String::new();
        match conn.read_line(&mut header).await {
            Ok(0) | Err(_) => return,
            Ok(_) if header.trim().is_empty() => break,
            Ok(_) => {}
        }
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let reply = match path {
        "/localapi/v0/status" => api.status().await.ok().map(|s| json(&s)),
        "/localapi/v0/whois" => {
            let addr = query
                .strip_prefix("addr=")
                .and_then(|a| a.parse::<SocketAddr>().ok());
            match addr {
                Some(addr) => api.whois(addr).await.ok().flatten().map(|w| json(&w)),
                None => None,
            }
        }
        "/localapi/v0/watch-ipn-bus" => {
            let Ok(mut bus) = api.watch().await else {
                return;
            };
            let conn = conn.get_mut();
            if conn.write_all(b"HTTP/1.0 200 OK\r\n\r\n").await.is_err() {
                return;
            }
            while bus.changed().await.is_ok() {
                if conn.write_all(b"{}\n").await.is_err() || conn.flush().await.is_err() {
                    return;
                }
            }
            return;
        }
        _ => None,
    };
    let response = match reply {
        Some(body) => format!("HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{body}"),
        None => "HTTP/1.0 404 Not Found\r\n\r\nnot found".to_owned(),
    };
    let conn = conn.get_mut();
    let _ = conn.write_all(response.as_bytes()).await;
    let _ = conn.shutdown().await;
}

fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("plain data serializes")
}
