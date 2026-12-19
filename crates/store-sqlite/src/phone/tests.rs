use core_schema::event::{Event, StateField};
use core_schema::ids::{TurnId, UnixMillis};

use super::*;

fn peer(id: &str, role: PeerRole) -> KnownPeer {
    KnownPeer {
        id: DeviceId::new(id).unwrap(),
        label: format!("{id} label"),
        addrs: vec!["100.64.0.1".to_owned(), "fd7a::1".to_owned()],
        role,
    }
}

fn title(seq: u64, text: &str) -> Persisted {
    Persisted {
        created_seq: Seq(1),
        updated_seq: Seq(seq),
        event: Event::StateUpdate(StateField::Title(text.to_owned())),
    }
}

fn started(seq: u64) -> Persisted {
    Persisted {
        created_seq: Seq(seq),
        updated_seq: Seq(seq),
        event: Event::TurnStarted {
            turn: TurnId(u32::try_from(seq).unwrap()),
            at: UnixMillis(0),
        },
    }
}

#[test]
fn hosts_keep_seeds_and_hosts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.db");
    {
        let mut hosts = PhoneHosts::open(&path).unwrap();
        hosts.add_seed("desk", UnixMillis(2)).unwrap();
        hosts.add_seed("laptop.tail.ts.net", UnixMillis(1)).unwrap();
        hosts.add_seed("desk", UnixMillis(3)).unwrap();
        assert!(hosts.remove_seed("laptop.tail.ts.net").unwrap());
        assert!(!hosts.remove_seed("laptop.tail.ts.net").unwrap());
        hosts
            .replace_hosts(
                &[
                    peer("desk", PeerRole::Host),
                    peer("phone", PeerRole::Client),
                    peer("lab", PeerRole::Host),
                ],
                UnixMillis(5),
            )
            .unwrap();
    }
    let hosts = PhoneHosts::open(&path).unwrap();
    assert_eq!(hosts.seeds().unwrap(), ["desk"]);
    assert_eq!(
        hosts.hosts().unwrap(),
        [peer("desk", PeerRole::Host), peer("lab", PeerRole::Host)]
    );
}

/// An address is a host's once the host answered there, across restarts;
/// forgetting the host takes every such address with it, at once.
#[test]
fn a_seed_is_its_hosts_and_goes_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.db");
    let id = |s| DeviceId::new(s).unwrap();
    {
        let mut hosts = PhoneHosts::open(&path).unwrap();
        for (address, at) in [("desk", 1), ("10.0.0.5", 2), ("lab", 3)] {
            hosts.add_seed(address, UnixMillis(at)).unwrap();
        }
        hosts.bind_seed("desk", id("desk")).unwrap();
        hosts.bind_seed("10.0.0.5", id("lab")).unwrap();
        // The address now answers as another host.
        hosts.bind_seed("10.0.0.5", id("desk")).unwrap();
        hosts
            .replace_hosts(
                &[peer("desk", PeerRole::Host), peer("lab", PeerRole::Host)],
                UnixMillis(5),
            )
            .unwrap();
    }
    let mut hosts = PhoneHosts::open(&path).unwrap();
    assert_eq!(
        hosts.seed_hosts().unwrap(),
        [
            ("10.0.0.5".to_owned(), id("desk")),
            ("desk".to_owned(), id("desk"))
        ]
    );
    let peers = hosts.hosts().unwrap();
    hosts
        .forget_host(
            id("desk"),
            &peers,
            &["desk.tail.ts.net".to_owned()],
            UnixMillis(6),
        )
        .unwrap();
    assert_eq!(hosts.seeds().unwrap(), ["lab"]);
    assert_eq!(hosts.hosts().unwrap(), [peer("lab", PeerRole::Host)]);
}

/// A delete is kept from before it is asked until its end is known,
/// across restarts; forgetting its host forgets it too.
#[test]
fn deletes_are_kept_until_their_end_is_known() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.db");
    let id = |s| DeviceId::new(s).unwrap();
    let (one, two) = (SessionId([1; 16]), SessionId([2; 16]));
    {
        let mut hosts = PhoneHosts::open(&path).unwrap();
        hosts.intend_delete(id("desk"), one).unwrap();
        hosts.intend_delete(id("desk"), one).unwrap();
        hosts.intend_delete(id("desk"), two).unwrap();
        hosts.intend_delete(id("lab"), one).unwrap();
    }
    let mut hosts = PhoneHosts::open(&path).unwrap();
    assert_eq!(
        hosts.deleting().unwrap(),
        [(id("desk"), one), (id("desk"), two), (id("lab"), one)]
    );
    hosts.delete_known(id("desk"), two).unwrap();
    hosts
        .forget_host(id("lab"), &[], &[], UnixMillis(1))
        .unwrap();
    assert_eq!(hosts.deleting().unwrap(), [(id("desk"), one)]);
}

#[test]
fn hosts_from_another_build_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.db");
    drop(PhoneHosts::open(&path).unwrap());
    Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", HOSTS_DB_VERSION + 1)
        .unwrap();
    assert!(matches!(
        PhoneHosts::open(&path),
        Err(OpenError::VersionMismatch { .. })
    ));
}

#[test]
fn the_mirror_keeps_the_newest_of_each_entity_in_any_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut mirror = Mirror::open(&dir.path().join("mirror.db")).unwrap();
    let (host, other) = (
        DeviceId::new("desk").unwrap(),
        DeviceId::new("lap").unwrap(),
    );
    let session = SessionId([9; 16]);
    mirror
        .apply(host, session, &[title(5, "new"), started(2)], Some(Seq(5)))
        .unwrap();
    // An older version and a replayed page change nothing.
    mirror
        .apply(host, session, &[title(3, "old"), started(2)], Some(Seq(3)))
        .unwrap();
    mirror
        .apply(other, session, &[title(9, "elsewhere")], Some(Seq(9)))
        .unwrap();
    assert_eq!(
        mirror.events(host, session).unwrap(),
        [started(2), title(5, "new")]
    );
    // How far it reaches never moves back.
    assert_eq!(mirror.through(host, session).unwrap(), Seq(5));
    assert_eq!(mirror.through(host, SessionId([0; 16])).unwrap(), Seq(0));
    assert_eq!(mirror.sessions(other).unwrap(), [session]);
    mirror.forget(host, session).unwrap();
    assert_eq!(mirror.events(host, session).unwrap(), []);
    assert_eq!(mirror.through(host, session).unwrap(), Seq(0));
    assert_eq!(mirror.sessions(host).unwrap(), []);
    assert_eq!(mirror.events(other, session).unwrap().len(), 1);
}

#[test]
fn events_held_beyond_a_gap_do_not_move_where_the_next_sync_starts() {
    let dir = tempfile::tempdir().unwrap();
    let mut mirror = Mirror::open(&dir.path().join("mirror.db")).unwrap();
    let (host, session) = (DeviceId::new("desk").unwrap(), SessionId([9; 16]));
    mirror
        .apply(host, session, &[started(2)], Some(Seq(2)))
        .unwrap();
    // A later batch written after an earlier one failed: held, but the
    // sync still starts after 2.
    mirror
        .apply(host, session, &[title(7, "later")], None)
        .unwrap();
    assert_eq!(mirror.events(host, session).unwrap().len(), 2);
    assert_eq!(mirror.through(host, session).unwrap(), Seq(2));
}

#[test]
fn a_mirror_of_other_events_or_another_build_starts_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mirror.db");
    let (host, session) = (DeviceId::new("desk").unwrap(), SessionId([9; 16]));
    let mut mirror = Mirror::open(&path).unwrap();
    mirror
        .apply(host, session, &[started(1)], Some(Seq(1)))
        .unwrap();
    drop(mirror);
    assert_eq!(
        Mirror::open(&path)
            .unwrap()
            .events(host, session)
            .unwrap()
            .len(),
        1
    );

    // Events of another shape.
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE meta SET events_hash = zeroblob(32)", [])
        .unwrap();
    let mut mirror = Mirror::open(&path).unwrap();
    assert_eq!(mirror.events(host, session).unwrap(), []);
    mirror
        .apply(host, session, &[started(1)], Some(Seq(1)))
        .unwrap();
    drop(mirror);
    // Another layout.
    Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", MIRROR_DB_VERSION + 1)
        .unwrap();
    let mirror = Mirror::open(&path).unwrap();
    assert_eq!(mirror.events(host, session).unwrap(), []);
}
