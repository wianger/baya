//! `PushCore` (design §6, §9): what the app does with a push, with or
//! without the core running. A push is opened with the phone's key, shown
//! once (`push_dedup.db`) and dropped once expired. Deciding an approval
//! from the lock screen goes through the running core's link to the host,
//! or, when no core runs, through a link of its own, closed once answered.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use core_ports::{
    Channel, CloseReason, FrameSink as _, FrameSource as _, SplitDuplex as _, Transport as _,
};
use core_schema::codec;
use core_schema::control::{Control, PushMessage, Reply, Request};
use core_schema::event::Decision;
use core_schema::hex::{hex, unhex};
use core_schema::ids::{DeviceId, FenceEpoch, RequestId, SessionId, UnixMillis};
use store_sqlite::{PhoneHosts, PushDedup, PushKey};

use crate::core::{Answer, answer, running};
use crate::engine::{Ask, Dialer as _};
use crate::views::{self, ApprovalView};

/// How long deciding may take before the app retries.
const RESOLVE_WITHIN: Duration = Duration::from_secs(20);

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum PushError {
    #[error("{what} is not valid")]
    Invalid { what: String },
    #[error("the push does not open with this phone's key: {reason}")]
    Sealed { reason: String },
    #[error("the phone's stores: {reason}")]
    Store { reason: String },
    #[error("the host cannot be reached: {reason}")]
    Unreachable { reason: String },
}

fn store(e: impl std::fmt::Display) -> PushError {
    PushError::Store {
        reason: e.to_string(),
    }
}

fn invalid(what: &str) -> PushError {
    PushError::Invalid {
        what: what.to_owned(),
    }
}

/// What a push asks of the app.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PushNotice {
    /// Show it until it expires: `ttl_secs` from receipt, on the phone's
    /// monotonic clock.
    Approval {
        approval: ApprovalView,
        ttl_secs: u32,
    },
    /// Take down the notification of `request_id`.
    Cancel { host: String, request_id: String },
    /// Shown already, or expired: nothing to do.
    Nothing,
}

#[derive(uniffi::Object)]
pub struct PushCore {
    hosts: PathBuf,
    key: PushKey,
    dedup: Mutex<PushDedup>,
}

impl std::fmt::Debug for PushCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushCore").finish_non_exhaustive()
    }
}

fn now() -> UnixMillis {
    UnixMillis(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
    )
}

#[uniffi::export]
impl PushCore {
    /// Opens the stores in `data_dir`.
    ///
    /// # Errors
    /// The stores cannot be opened.
    #[uniffi::constructor]
    pub fn open(data_dir: String) -> Result<Arc<Self>, PushError> {
        let dir = PathBuf::from(data_dir);
        let hosts = dir.join(crate::core::HOSTS_DB);
        let key = PhoneHosts::open(&hosts)
            .map_err(store)?
            .push_key(crate::engine::make_push_key)
            .map_err(store)?;
        let dedup = PushDedup::open(&dir.join("push_dedup.db")).map_err(store)?;
        Ok(Arc::new(Self {
            hosts,
            key,
            dedup: Mutex::new(dedup),
        }))
    }

    /// Opens a push's `kid` and `ct` (URL-safe base64, unpadded).
    ///
    /// # Errors
    /// The push is malformed or sealed to another key, or the dedup store
    /// fails.
    pub fn open_push(&self, kid: String, ct: String) -> Result<PushNotice, PushError> {
        let kid: [u8; 8] = URL_SAFE_NO_PAD
            .decode(kid)
            .ok()
            .and_then(|k| k.try_into().ok())
            .ok_or_else(|| invalid("kid"))?;
        let ct = URL_SAFE_NO_PAD.decode(ct).map_err(|_| invalid("ct"))?;
        if kid != self.key.kid {
            return Err(PushError::Sealed {
                reason: "it names another key".to_owned(),
            });
        }
        let message =
            push_seal::open(&self.key.secret, &kid, &ct).map_err(|e| PushError::Sealed {
                reason: e.to_string(),
            })?;
        match message {
            PushMessage::Approval { approval, ttl_secs } => {
                if ttl_secs == 0 {
                    return Ok(PushNotice::Nothing);
                }
                let now = now();
                let expires = UnixMillis(now.0.saturating_add(u64::from(ttl_secs) * 1000));
                let first = self
                    .dedup
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .first_time(approval.host, approval.request_id, expires, now)
                    .map_err(store)?;
                Ok(if first {
                    PushNotice::Approval {
                        approval: views::approval(&approval),
                        ttl_secs,
                    }
                } else {
                    PushNotice::Nothing
                })
            }
            PushMessage::Cancel { host, request_id } => Ok(PushNotice::Cancel {
                host: host.to_string(),
                request_id: hex(&request_id.0),
            }),
        }
    }

    /// Decides an approval on its host, waiting for the answer: `option`
    /// is one of its options' IDs, `None` cancels it. Blocks: call it from
    /// a background thread.
    ///
    /// # Errors
    /// The arguments are malformed, or the host cannot be reached in time.
    pub fn resolve_approval(
        &self,
        host: &str,
        session: &str,
        request_id: &str,
        fence_epoch: u32,
        option: Option<String>,
    ) -> Result<Answer, PushError> {
        let host = DeviceId::new(host).map_err(|_| invalid("host"))?;
        let session = unhex(session)
            .map(SessionId)
            .ok_or_else(|| invalid("session"))?;
        let request_id = unhex(request_id)
            .map(RequestId)
            .ok_or_else(|| invalid("request"))?;
        let ask = Ask::Resolve {
            session,
            request_id,
            fence_epoch: FenceEpoch(fence_epoch),
            decision: option.map_or(Decision::Cancelled, Decision::Selected),
        };
        let unreachable = |reason: String| PushError::Unreachable { reason };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| unreachable(e.to_string()))?;
        let reply = if let Some(core) = running() {
            let answered = core.ask_waiting(host, ask.clone());
            drop(core);
            let reply = runtime
                .block_on(tokio::time::timeout(RESOLVE_WITHIN, answered))
                .map_err(|_| unreachable("no answer in time".to_owned()))?
                .map_err(|_| unreachable("the core stopped".to_owned()))?;
            match reply {
                // Not linked right now: try a link of its own.
                Reply::Refused(_) => None,
                reply => Some(reply),
            }
        } else {
            None
        };
        let reply = match reply {
            Some(reply) => reply,
            None => runtime
                .block_on(tokio::time::timeout(
                    RESOLVE_WITHIN,
                    once(&self.hosts, host, ask),
                ))
                .map_err(|_| unreachable("no answer in time".to_owned()))?
                .map_err(unreachable)?,
        };
        Ok(answer(reply))
    }
}

/// Asks `host` once over a link of its own, at each address `hosts.db`
/// knows for it in turn.
async fn once(hosts: &Path, host: DeviceId, ask: Ask) -> Result<Reply, String> {
    let Ask::Resolve {
        session,
        request_id,
        fence_epoch,
        decision,
    } = ask
    else {
        return Err("only approvals are decided this way".to_owned());
    };
    let known = PhoneHosts::open(hosts)
        .map_err(|e| e.to_string())?
        .hosts()
        .map_err(|e| e.to_string())?;
    let addrs = known
        .into_iter()
        .find(|p| p.id == host)
        .map(|p| p.addrs)
        .ok_or_else(|| format!("{host} is not a known host"))?;
    let mut last = format!("{host} has no address");
    for address in addrs {
        let link = match crate::core::Tailnet.dial(&address).await {
            Ok(link) => link,
            Err(e) => {
                last = format!("{e:?}");
                continue;
            }
        };
        if link.remote() != host {
            link.close(CloseReason::Normal);
            last = format!("{address} is another host");
            continue;
        }
        let asked = async {
            let (mut sink, mut source) = link
                .take(Channel::Control)
                .map_err(|e| e.to_string())?
                .split();
            let request = Control::Request {
                id: 1,
                body: Request::Resolve {
                    session,
                    request_id,
                    fence_epoch,
                    decision: decision.clone(),
                },
            };
            sink.send(codec::encode(&request))
                .await
                .map_err(|e| e.to_string())?;
            loop {
                let frame = source
                    .recv()
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("the host closed the link")?;
                if let Control::Reply { id: 1, body } =
                    codec::decode(&frame).map_err(|e| e.to_string())?
                {
                    return Ok(body);
                }
            }
        };
        let reply = asked.await;
        link.close(CloseReason::Normal);
        match reply {
            Ok(reply) => return Ok(reply),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use core_schema::control::PendingApproval;
    use core_schema::event::{ApprovalContext, ApprovalKind, ApprovalOption};

    use super::*;

    fn asked(expires: u64) -> PushMessage {
        PushMessage::Approval {
            approval: PendingApproval {
                host: DeviceId::new("desk").unwrap(),
                session: SessionId([1; 16]),
                request_id: RequestId([2; 16]),
                fence_epoch: FenceEpoch(3),
                context: ApprovalContext {
                    tool_call: None,
                    command: None,
                    title: "rm -rf build".to_owned(),
                    summary: None,
                    options: vec![ApprovalOption {
                        id: "ok".to_owned(),
                        label: "Allow".to_owned(),
                        kind: ApprovalKind::AllowOnce,
                    }],
                    expires_at: UnixMillis(expires),
                },
            },
            ttl_secs: 60,
        }
    }

    fn sealed(core: &PushCore, message: &PushMessage) -> (String, String) {
        let public = push_seal::public_key(&core.key.secret);
        let ct = push_seal::seal(message, &public, &core.key.kid, &[9; 32]).unwrap();
        (
            URL_SAFE_NO_PAD.encode(core.key.kid),
            URL_SAFE_NO_PAD.encode(ct),
        )
    }

    #[test]
    fn a_push_opens_once_and_only_with_the_phones_key() {
        let dir = tempfile::tempdir().unwrap();
        let core = PushCore::open(dir.path().to_str().unwrap().to_owned()).unwrap();
        let (kid, ct) = sealed(&core, &asked(u64::MAX));
        let PushNotice::Approval { approval, ttl_secs } =
            core.open_push(kid.clone(), ct.clone()).unwrap()
        else {
            panic!("not shown");
        };
        assert_eq!(ttl_secs, 60);
        assert_eq!(approval.title, "rm -rf build");
        assert_eq!(approval.options[0].kind, "allow_once");
        // The same push again, say redelivered: nothing to show.
        assert_eq!(
            core.open_push(kid, ct.clone()).unwrap(),
            PushNotice::Nothing
        );

        // Another phone's key, and garbage.
        let other = tempfile::tempdir().unwrap();
        let other = PushCore::open(other.path().to_str().unwrap().to_owned()).unwrap();
        let (kid, _) = sealed(&other, &asked(u64::MAX));
        assert!(matches!(
            core.open_push(kid, ct),
            Err(PushError::Sealed { .. })
        ));
        assert!(matches!(
            core.open_push("!".to_owned(), String::new()),
            Err(PushError::Invalid { .. })
        ));

        let cancel = PushMessage::Cancel {
            host: DeviceId::new("desk").unwrap(),
            request_id: RequestId([2; 16]),
        };
        let (kid, ct) = sealed(&core, &cancel);
        assert_eq!(
            core.open_push(kid, ct).unwrap(),
            PushNotice::Cancel {
                host: "desk".to_owned(),
                request_id: hex(&[2; 16]),
            }
        );
    }

    #[test]
    fn the_same_key_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap().to_owned();
        let first = PushCore::open(path.clone()).unwrap().key.clone();
        assert_eq!(PushCore::open(path).unwrap().key, first);
    }
}
