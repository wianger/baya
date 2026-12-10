//! What `cockpit service install` hands the service managers.

use std::path::PathBuf;

use cockpit_cli::service::{Service, task_xml, unit, windows_argument};

#[test]
fn the_systemd_unit_runs_cockpitd_alone() {
    let service = Service {
        cockpitd: PathBuf::from("/opt/cockpit 1/cockpitd"),
        root: PathBuf::from("/home/me/.cockpit"),
        path: "/usr/bin:/home/me/100%/bin".into(),
    };
    let unit = unit(&service);
    assert!(
        unit.contains("ExecStart=\"/opt/cockpit 1/cockpitd\" \"--root\" \"/home/me/.cockpit\"\n"),
        "{unit}"
    );
    // `%` is a specifier in a unit, so it is doubled.
    assert!(
        unit.contains("Environment=\"PATH=/usr/bin:/home/me/100%%/bin\"\n"),
        "{unit}"
    );
    // Workers outlive cockpitd: only cockpitd is stopped.
    assert!(unit.contains("\nKillMode=process\n"), "{unit}");
    assert!(unit.contains("\nRestart=on-failure\n"), "{unit}");
    assert!(unit.contains("\nWantedBy=default.target\n"), "{unit}");
}

#[test]
fn the_scheduled_task_runs_cockpitd_headless_with_a_log() {
    let service = Service {
        cockpitd: PathBuf::from(r"C:\Program Files\Cockpit\cockpitd.exe"),
        root: PathBuf::from(r"C:\Users\me\Cockpit & co"),
        path: "".into(),
    };
    let xml = task_xml(&service, r"C:\Windows\", r"HOST\me");
    assert!(xml.contains(r"<UserId>HOST\me</UserId>"), "{xml}");
    assert_eq!(xml.matches("<UserId>").count(), 2, "{xml}");
    assert!(
        xml.contains(r"<Command>C:\Windows\System32\conhost.exe</Command>"),
        "{xml}"
    );
    assert!(
        xml.contains(r"<Arguments>--headless &quot;C:\Program Files\Cockpit\cockpitd.exe&quot; --root &quot;C:\Users\me\Cockpit &amp; co&quot; --log &quot;C:\Users\me\Cockpit &amp; co"),
        "{xml}"
    );
    assert!(
        xml.contains("<LogonType>InteractiveToken</LogonType>"),
        "{xml}"
    );
    assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"), "{xml}");
    assert!(
        xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"),
        "{xml}"
    );
}

#[test]
fn windows_arguments_read_back_as_written() {
    assert_eq!(windows_argument("plain"), "plain");
    assert_eq!(windows_argument(""), "\"\"");
    assert_eq!(windows_argument("a b"), "\"a b\"");
    assert_eq!(windows_argument(r"C:\dir\"), r"C:\dir\");
    assert_eq!(windows_argument(r"C:\my dir\"), r#""C:\my dir\\""#);
    assert_eq!(windows_argument(r#"say "hi""#), r#""say \"hi\"""#);
    assert_eq!(windows_argument(r#"a\"b"#), r#""a\\\"b""#);
}
