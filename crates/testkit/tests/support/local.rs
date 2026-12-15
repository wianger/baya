//! A client of collied on the host's own computer: its local endpoint,
//! the frozen Hello said, requests answered in order and notices kept.

use core_ports::Duplex as _;
use core_schema::codec;
use core_schema::control::{Control, Notice, Reply, Request};
use ipc_local::LocalStream;

/// A client on the host's computer, its Hello said.
pub(crate) struct Local {
    stream: LocalStream,
    next: u32,
    /// Notices heard while waiting for replies.
    pub(crate) heard: Vec<Notice>,
}

impl Local {
    pub(crate) async fn connect(root: &std::path::Path) -> Self {
        let endpoint = ipc_local::collied_endpoint(&root.join("run"));
        let mut stream = ipc_local::connect(&endpoint).await.unwrap();
        ipc_local::control_hello(&mut stream, "test").await.unwrap();
        Self {
            stream,
            next: 0,
            heard: Vec::new(),
        }
    }

    pub(crate) async fn frame(&mut self) -> Control {
        let frame = tokio::time::timeout(super::WAIT, self.stream.recv())
            .await
            .expect("collied said nothing")
            .unwrap()
            .expect("collied closed the stream");
        codec::decode(&frame).unwrap()
    }

    pub(crate) async fn ask(&mut self, body: Request) -> Reply {
        self.next += 1;
        let id = self.next;
        self.stream
            .send(codec::encode(&Control::Request { id, body }))
            .await
            .unwrap();
        loop {
            match self.frame().await {
                Control::Reply { id: got, body } if got == id => return body,
                Control::Notice(notice) => self.heard.push(notice),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// The notices up to and including Ready.
    pub(crate) async fn greeting(&mut self) -> Vec<Notice> {
        let mut said = std::mem::take(&mut self.heard);
        while !said.contains(&Notice::Ready) {
            match self.frame().await {
                Control::Notice(notice) => said.push(notice),
                other => panic!("unexpected {other:?}"),
            }
        }
        said
    }

    /// Waits for a notice `pick` takes, keeping the others it hears.
    pub(crate) async fn notice<T>(&mut self, mut pick: impl FnMut(&Notice) -> Option<T>) -> T {
        if let Some(at) = self.heard.iter().position(|n| pick(n).is_some()) {
            let notice = self.heard.remove(at);
            return pick(&notice).expect("taken once");
        }
        loop {
            match self.frame().await {
                Control::Notice(notice) => match pick(&notice) {
                    Some(found) => return found,
                    None => self.heard.push(notice),
                },
                other => panic!("unexpected {other:?}"),
            }
        }
    }
}
