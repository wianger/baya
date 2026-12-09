//! Against this computer's own displays and driver, on request only:
//! `cargo test -p screen-vdd -- --ignored`. The host's own screens must
//! come through every step as they were; the virtual monitor is off the
//! desktop at the end.
#![cfg(windows)]

use core_ports::{ScreenRequest, VirtualScreen as _};
use screen_vdd::Vdd;

fn screens() -> Vec<String> {
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Screen]::AllScreens | ForEach-Object { \"$($_.DeviceName) $($_.Bounds)\" }",
        ])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
#[ignore = "changes this computer's display layout"]
async fn the_virtual_monitor_comes_and_goes_beside_the_host_screens() {
    let vdd = Vdd::new();
    vdd.hide().await.unwrap();
    let host = screens();

    // The last is new to the driver the first time: it reloads to offer it.
    for (width, height, fps) in [(1920, 1080, 60), (2424, 1080, 60), (2400, 1080, 120)] {
        vdd.show(ScreenRequest { width, height, fps })
            .await
            .unwrap();
        let now = screens();
        assert_eq!(now.len(), host.len() + 1, "{now:?}");
        assert!(host.iter().all(|s| now.contains(s)), "{now:?}");
    }
    vdd.hide().await.unwrap();
    vdd.hide().await.unwrap();
    assert_eq!(screens(), host);
}
