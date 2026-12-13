//! `acp-worker list`: an agent's own sessions, every page, as v2 and v1
//! say them.

mod support;

use std::sync::Arc;

use acp_worker::list::{Ask, list};
use core_schema::control::AgentSession;
use core_schema::ids::UnixMillis;
use core_schema::worker::Listing;
use testkit::acp::{Kept, Protocol, Script};

fn kept(id: &str, cwd: &str, updated: Option<&str>) -> Kept {
    Kept {
        id: id.to_owned(),
        cwd: cwd.to_owned(),
        title: Some(format!("about {id}")),
        updated: updated.map(str::to_owned),
        dirs: Vec::new(),
        history: Vec::new(),
    }
}

fn ask(protocol: Protocol, script: Script, only: Option<&str>) -> Ask {
    let cwd = std::env::temp_dir();
    Ask {
        agent: support::connector(protocol, Arc::new(script), Arc::default(), Arc::default()),
        cwd,
        only: only.map(Into::into),
        client_name: "collie".to_owned(),
        client_version: "test".to_owned(),
    }
}

fn ids(listing: &Listing) -> (Vec<&str>, bool) {
    match listing {
        Listing::Listed { sessions, complete } => {
            (sessions.iter().map(|s| s.id.as_str()).collect(), *complete)
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_page_of_an_agents_sessions_is_listed() {
    for protocol in [Protocol::V2, Protocol::V1] {
        let script = || Script {
            kept: vec![
                kept("a", "/w/one", Some("2025-12-13T04:34:56Z")),
                kept("b", "/w/two", Some("2025-12-13T12:34:56+08:00")),
                kept("c", "/w/one", Some("last week")),
                kept("d", "/w/one", None),
                kept("e", "/w/two", None),
            ],
            ..Script::default()
        };
        let all = list(ask(protocol, script(), None)).await;
        assert_eq!(
            ids(&all),
            (vec!["a", "b", "c", "d", "e"], true),
            "{protocol:?}"
        );
        let Listing::Listed { sessions, .. } = &all else {
            unreachable!()
        };
        let at = Some(UnixMillis(1_765_600_496_000));
        assert_eq!(
            sessions[..3]
                .iter()
                .map(|s: &AgentSession| s.updated)
                .collect::<Vec<_>>(),
            vec![at, at, None],
            "{protocol:?}: times in either form read; others do not"
        );
        assert_eq!(sessions[0].title.as_deref(), Some("about a"));
        assert_eq!(sessions[0].cwd, "/w/one");

        let one = list(ask(protocol, script(), Some("/w/one"))).await;
        assert_eq!(ids(&one), (vec!["a", "c", "d"], true), "{protocol:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_does_not_list_says_so() {
    // A v1 agent offers listing only as a capability.
    let listing = list(ask(Protocol::V1, Script::default(), None)).await;
    assert_eq!(listing, Listing::Unsupported);
}
