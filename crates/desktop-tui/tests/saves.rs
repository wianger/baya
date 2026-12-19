//! Saves off the desk's loop are followed to their end: closing waits for
//! them and says each failure the desk never heard, and what was not done.

use std::time::Duration;

use desktop_tui::saves::Saves;

#[tokio::test]
async fn closing_says_the_failures_never_heard() {
    let mut saves = Saves::default();
    saves.spawn(|_| Err("the disk is full".to_owned()));
    saves.spawn(|_| Err("heard already".to_owned()));
    saves.spawn(|_| Ok("/saved/1.md".to_owned()));
    // The desk heard the second; the first ended unheard.
    tokio::time::sleep(Duration::from_millis(100)).await;
    saves.heard(1);
    let said = saves
        .close(tokio::time::Instant::now() + Duration::from_secs(1))
        .await;
    assert_eq!(said, ["a file was not saved: the disk is full"]);
}

#[tokio::test]
async fn closing_waits_for_a_save_but_no_longer_than_it_has() {
    let mut saves = Saves::default();
    saves.spawn(|_| {
        std::thread::sleep(Duration::from_millis(150));
        Ok("/saved/1.md".to_owned())
    });
    let said = saves
        .close(tokio::time::Instant::now() + Duration::from_secs(1))
        .await;
    assert_eq!(said, Vec::<String>::new(), "waited for and done");
    saves.spawn(|_| {
        std::thread::sleep(Duration::from_millis(600));
        Ok("/saved/2.md".to_owned())
    });
    let said = saves
        .close(tokio::time::Instant::now() + Duration::from_millis(50))
        .await;
    assert_eq!(
        said,
        ["1 file(s) asked to be saved were not saved as the desk closed"]
    );
}
