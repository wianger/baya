//! Importing a session an agent keeps itself (design §7): collied lists
//! them with a worker of their own, saying which are imported already.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use core_schema::control::{Refusal, Refused, Reply, Request};
use support::Logs;
use support::phone::{Phone, configure_echo, start_daemon};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_phone_lists_what_an_agent_keeps() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let (host, peers, _seen) = start_daemon(&root).await;
    let mut phone = Phone::connect(1, host, &peers).await;
    let importable = |agent: &str, only: Option<String>| Request::Importable {
        agent: agent.to_owned(),
        only,
    };

    // The fake runs the listing in the data directory.
    let Reply::Importable { sessions, complete } = phone.ask(importable("echo", None)).await else {
        panic!("no listing");
    };
    assert!(complete);
    let same = |a: &str, b: &std::path::Path| {
        std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok()
    };
    let listed: Vec<&str> = sessions.iter().map(|i| i.session.id.as_str()).collect();
    assert_eq!(listed, ["kept-1", "kept-2", "kept-3"]);
    assert!(same(&sessions[0].session.cwd, &root));
    assert!(same(&sessions[1].session.cwd, &root));
    assert_eq!(sessions[2].session.cwd, "/elsewhere");
    assert!(sessions.iter().all(|i| i.imported.is_none()));
    let here_text = sessions[0].session.cwd.clone();
    let here = std::path::PathBuf::from(&here_text);
    assert_eq!(sessions[0].session.title.as_deref(), Some("Kept session 1"));
    assert!(sessions[0].session.updated > sessions[1].session.updated);

    // One directory's.
    let Reply::Importable { sessions, .. } =
        phone.ask(importable("echo", Some(here_text.clone()))).await
    else {
        panic!("no listing");
    };
    assert_eq!(sessions.len(), 2);

    // An agent the host does not have; a directory it does not have.
    let Reply::Refused(why) = phone.ask(importable("nobody", None)).await else {
        panic!("an unknown agent listed");
    };
    assert_eq!(
        why.why,
        Refused::NoSuchAgent {
            agent: "nobody".to_owned()
        }
    );
    let missing = here.join("missing");
    assert_eq!(
        phone
            .ask(importable(
                "echo",
                Some(missing.to_str().unwrap().to_owned())
            ))
            .await,
        Reply::Refused(Refusal::new(
            Refused::NotADirectory {
                path: missing.to_str().unwrap().to_owned()
            },
            format!("{} is not a directory of this host", missing.display()),
        ))
    );
}
