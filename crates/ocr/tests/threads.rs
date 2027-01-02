// SPDX-License-Identifier: GPL-3.0-or-later

//! No thread of the engine's outlives it (D212).
//!
//! rten has a pool of its own, with a thread for every core, that starts when something is
//! run without one of ours and stays until the process ends. Loading a model did that. So
//! this counts the process's threads, which is also why it is the only test in its file: a
//! test beside it would start some.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    fs,
    time::{Duration, Instant},
};

use octosnap_ocr::{Engine, Gray, Pace, Rapid, packs};

/// How many threads rten's pools have here, by the name it gives each.
fn threads() -> usize {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|task| fs::read_to_string(task.unwrap().path().join("comm")).ok())
        .filter(|name| name.starts_with("rten-"))
        .count()
}

/// Waits for the threads to be `wanted` many: a pool names its threads and ends them in its
/// own time.
fn settles_at(wanted: usize) -> bool {
    let start = Instant::now();
    while threads() != wanted {
        if start.elapsed() > Duration::from_secs(5) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// One protobuf field of bytes: its number and its length, each in one byte, and the bytes.
fn field(number: u8, bytes: &[u8]) -> Vec<u8> {
    let mut field = vec![number << 3 | 2, u8::try_from(bytes.len()).unwrap()];
    field.extend_from_slice(bytes);
    field
}

/// The smallest model that stands in for the detector: `y = Relu(x)`, which finds text
/// wherever a picture is brighter than the models' middle grey.
fn model() -> Vec<u8> {
    let node = [field(1, b"x"), field(2, b"y"), field(4, b"Relu")].concat();
    let value = |name| field(1, name);
    let graph = [field(1, &node), field(2, b"g"), field(11, &value(b"x")), field(12, &value(b"y"))]
        .concat();
    // The format's version, 8, and the operators', 17: numbers, so not fields of bytes.
    [vec![1 << 3, 8], field(7, &graph), field(8, &[2 << 3, 17])].concat()
}

#[test]
fn a_background_read_has_one_thread_and_none_is_left_when_the_engine_goes() {
    let home = tempfile::tempdir().unwrap();
    let detect = home.path().join(packs::DETECT.tag);
    fs::create_dir_all(&detect).unwrap();
    fs::write(detect.join(packs::MODEL), model()).unwrap();

    let engine = Rapid::open(home.path()).expect("the model loads");
    assert!(settles_at(0), "loading a model leaves {} threads", threads());

    let black = Gray::from_rgba(64, 64, &[0, 0, 0, 255].repeat(64 * 64)).unwrap();
    assert_eq!(engine.read(&black, None, Pace::Background).expect("a read"), Vec::new());
    assert!(settles_at(1), "a background read has one thread, not {}", threads());

    drop(engine);
    assert!(settles_at(0), "{} threads outlived the engine", threads());
}
