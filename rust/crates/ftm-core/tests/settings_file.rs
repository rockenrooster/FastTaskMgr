//! Saving and loading settings.json for real, in a development instance's own folder. One test,
//! because the instance name is read from the environment once per process.

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ftm_core::settings::{Settings, data_dir, dev_instance, file_path};

#[test]
fn saves_keep_their_order_and_a_damaged_file_is_kept() {
    // SAFETY: this is the only test in its process, and no other thread is running yet.
    unsafe { std::env::set_var("FASTTASKMGR_DEV", format!("settingstest{}", std::process::id())) };
    assert!(dev_instance().is_some_and(|name| name.starts_with("settingstest")));
    let mut settings = Settings::default();
    settings.save().expect("save");

    // Queued saves: the newest wins, and a reader never sees half a file.
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                if let Ok(text) = fs::read_to_string(file_path()) {
                    Settings::parse(&text).expect("a whole file");
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        for round in 1..=60 {
            settings.window_left = round;
            settings.save_later();
            if round % 20 == 0 {
                // A direct save (at exit) is never overwritten by one queued before it.
                settings.window_left = round * 10;
                settings.save().expect("save");
                assert_eq!(Settings::load().window_left, round * 10);
            }
        }
        settings.window_left = 777;
        settings.save_later();
        for _ in 0..100 {
            if Settings::load().window_left == 777 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::Relaxed);
    });
    assert_eq!(Settings::load().window_left, 777);

    // A file another program holds for a moment is read a little later.
    settings.theme = "Dark".into();
    settings.save().expect("save");
    let holder = fs::OpenOptions::new().read(true).share_mode(0).open(file_path()).expect("hold");
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        drop(holder);
    });
    assert_eq!(Settings::load().theme, "Dark");
    release.join().expect("release");

    // One that cannot be read is set aside, not replaced by defaults.
    fs::write(file_path(), "{ \"Theme\": \"Dark\" \"WindowLeft\": 5 }").expect("write");
    Settings::load().save().expect("save");
    assert!(fs::read_to_string(data_dir().join("settings.json.bad")).expect("kept").contains("Dark"));
    let _ = fs::remove_dir_all(data_dir());
}
