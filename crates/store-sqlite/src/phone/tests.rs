use core_schema::event::{Event, StateField};
use core_schema::ids::TurnId;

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
        },
    }
}

#[test]
fn hosts_keep_seeds_peers_and_one_push_key() {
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
                    peer("relay", PeerRole::Relay),
                ],
                UnixMillis(5),
            )
            .unwrap();
        let made = hosts
            .push_key(|| PushKey {
                secret: [7; 32],
                kid: [1; 8],
            })
            .unwrap();
        assert_eq!(made.kid, [1; 8]);
    }
    let mut hosts = PhoneHosts::open(&path).unwrap();
    assert_eq!(hosts.seeds().unwrap(), ["desk"]);
    assert_eq!(
        hosts.hosts().unwrap(),
        [peer("desk", PeerRole::Host), peer("relay", PeerRole::Relay)]
    );
    let kept = hosts.push_key(|| panic!("made again")).unwrap();
    assert_eq!(kept.secret, [7; 32]);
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
    let mut mirror = Mirror::open(&dir.path().join("mirror.db"), &[1; 32]).unwrap();
    let (host, other) = (
        DeviceId::new("desk").unwrap(),
        DeviceId::new("lap").unwrap(),
    );
    let session = SessionId([9; 16]);
    mirror
        .apply(host, session, &[title(5, "new"), started(2)])
        .unwrap();
    // An older version and a replayed page change nothing.
    mirror
        .apply(host, session, &[title(3, "old"), started(2)])
        .unwrap();
    mirror
        .apply(other, session, &[title(9, "elsewhere")])
        .unwrap();
    assert_eq!(
        mirror.events(host, session).unwrap(),
        [started(2), title(5, "new")]
    );
    assert_eq!(mirror.max_seq(host, session).unwrap(), Seq(5));
    assert_eq!(mirror.max_seq(host, SessionId([0; 16])).unwrap(), Seq(0));
    assert_eq!(
        mirror.sessions(other).unwrap(),
        BTreeMap::from([(session, Seq(9))])
    );
    mirror.forget(host, session).unwrap();
    assert_eq!(mirror.events(host, session).unwrap(), []);
    assert_eq!(mirror.events(other, session).unwrap().len(), 1);
}

#[test]
fn a_mirror_of_another_schema_or_build_starts_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mirror.db");
    let (host, session) = (DeviceId::new("desk").unwrap(), SessionId([9; 16]));
    let mut mirror = Mirror::open(&path, &[1; 32]).unwrap();
    mirror.apply(host, session, &[started(1)]).unwrap();
    drop(mirror);
    assert_eq!(
        Mirror::open(&path, &[1; 32])
            .unwrap()
            .events(host, session)
            .unwrap()
            .len(),
        1
    );

    let mut mirror = Mirror::open(&path, &[2; 32]).unwrap();
    assert_eq!(mirror.events(host, session).unwrap(), []);
    mirror.apply(host, session, &[started(1)]).unwrap();
    drop(mirror);
    Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", MIRROR_DB_VERSION + 1)
        .unwrap();
    let mirror = Mirror::open(&path, &[2; 32]).unwrap();
    assert_eq!(mirror.events(host, session).unwrap(), []);
}

#[test]
fn a_push_is_new_once_until_it_expires() {
    let dir = tempfile::tempdir().unwrap();
    let mut dedup = PushDedup::open(&dir.path().join("push_dedup.db")).unwrap();
    let (host, request) = (DeviceId::new("desk").unwrap(), RequestId([3; 16]));
    let other = DeviceId::new("lap").unwrap();
    assert!(
        dedup
            .first_time(host, request, UnixMillis(100), UnixMillis(10))
            .unwrap()
    );
    assert!(
        !dedup
            .first_time(host, request, UnixMillis(100), UnixMillis(20))
            .unwrap()
    );
    assert!(
        dedup
            .first_time(other, request, UnixMillis(100), UnixMillis(20))
            .unwrap()
    );
    // Forgotten once expired.
    assert!(
        dedup
            .first_time(host, request, UnixMillis(300), UnixMillis(100))
            .unwrap()
    );
}
