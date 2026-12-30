// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/07` §2.1's "downloadable language packs (with size shown)".
//!
//! The **only** thing in OctoSnap that reaches the network, and `spec/10` §10 names it:
//! "the only network calls are user-configured providers and OCR pack downloads". So it
//! is deliberately narrow -- it fetches two files from one URL a commit reviewed, checks
//! each against a checksum that was in that same commit, and has no other reachable
//! destination. `crates/ocr`'s `packs` module holds the manifest and says why it is a
//! manifest rather than something fetched.
//!
//! Blocking, and run on `gio::spawn_blocking` by the caller. The alternative --
//! `gio::File::for_uri` over an `https://` URL -- would put the feature behind gvfs's
//! http backend and libsoup being present in whatever sandbox the app is packaged into,
//! which is not something to discover on a user's machine.
//!
//! Every byte goes through [`glib::Checksum`] on its way to disk, so nothing is read
//! twice and nothing has to be held in memory: a CJK pack is 16 MB.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use octosnap_ocr::Script;
use octosnap_ocr::packs::{self, Source};
use tracing::{info, warn};

/// How much is read at a time. Big enough that the checksum and the write are not called
/// once a packet, small enough that Cancel stops within a frame or two of the press.
const CHUNK: usize = 64 * 1024;

/// How long to wait for the connection, and then for the answer and for each part of it:
/// a download ends when nothing has come for [`READ`], however long the whole takes.
const CONNECT: Duration = Duration::from_secs(20);
const READ: Duration = Duration::from_secs(60);

/// The longest one file may take, however steadily it comes. Not what ends a download that
/// has stalled, which [`READ`] without a byte does: this ends the thread reading it, which
/// nothing else can reach once it is waiting on the socket.
const BODY: Duration = Duration::from_secs(60 * 60);

/// How often the wait for the next bytes looks at Cancel.
const TICK: Duration = Duration::from_millis(200);

/// A part of a file as the reading thread hands it over; an empty one is the end.
type Chunk = std::io::Result<Vec<u8>>;

/// What a half-finished file is called. Renamed into place only once its checksum
/// matches, so an interrupted download can never leave a model the engine would load.
const PARTIAL: &str = "part";

/// Numbers each partial file this process starts, so no two workers ever write one file.
static PARTIALS: AtomicU64 = AtomicU64::new(0);

/// The directories being installed into right now, by any worker in this process.
///
/// Two rows can ask for the same directory at once: every first pack brings the shared
/// detection model, and a row rebuilt after Settings was closed and reopened offers
/// Install while the old row's worker is still downloading. The second worker waits for
/// the first and then finds the files already there, instead of fetching them again over
/// the top of a download that is still being written.
static INSTALLING: Installs = Installs::new();

struct Installs {
    held: std::sync::Mutex<Vec<PathBuf>>,
    freed: std::sync::Condvar,
}

/// A directory this worker is installing into, given back when dropped.
struct Claim<'a> {
    installs: &'a Installs,
    directory: PathBuf,
}

impl Installs {
    const fn new() -> Self {
        Self { held: std::sync::Mutex::new(Vec::new()), freed: std::sync::Condvar::new() }
    }

    /// Waits until no other worker is installing into `directory`, then holds it.
    fn claim(&self, directory: &Path, progress: &Progress) -> Result<Claim<'_>, Failure> {
        let mut held = self.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while held.iter().any(|other| other == directory) {
            if progress.cancelled() {
                return Err(Failure::Cancelled);
            }
            held = self
                .freed
                .wait_timeout(held, TICK)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        held.push(directory.to_path_buf());
        Ok(Claim { installs: self, directory: directory.to_path_buf() })
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut held = self.installs.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        held.retain(|other| *other != self.directory);
        drop(held);
        self.installs.freed.notify_all();
    }
}

/// Removes the partial files downloads that never finished left in `directory`.
fn clear_partials(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.extension().is_some_and(|extension| extension == PARTIAL) && path.is_file() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The partial file for `destination`, a name no other download in this process uses.
fn partial_for(destination: &Path) -> PathBuf {
    let n = PARTIALS.fetch_add(1, Ordering::Relaxed);
    let name = destination.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    destination.with_file_name(format!("{name}.{}-{n}.{PARTIAL}", std::process::id()))
}

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    /// The user pressed Cancel. Not an error to report, only a reason to stop.
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Why(String),
}

impl Failure {
    fn why(what: impl std::fmt::Display) -> Self {
        Self::Why(what.to_string())
    }
}

/// How far a download has got, readable from the thread that is watching it.
///
/// The `crates/media` encoder's [`Progress`](octosnap_media::encoder::Progress) pattern
/// and for the same reason: shared counters rather than a channel, because the main loop
/// is going to look at them on a ticker anyway and a channel would only add a queue
/// between two numbers and a progress bar.
#[derive(Debug, Clone, Default)]
pub struct Progress(Arc<Counters>);

#[derive(Debug, Default)]
struct Counters {
    done: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
}

impl Progress {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes written and bytes expected. A total of zero means "not yet known".
    #[must_use]
    pub fn bytes(&self) -> (u64, u64) {
        (self.0.done.load(Ordering::Relaxed), self.0.total.load(Ordering::Relaxed))
    }

    /// 0.0 to 1.0, or `None` while the total is unknown.
    #[must_use]
    pub fn fraction(&self) -> Option<f64> {
        let (done, total) = self.bytes();
        #[allow(clippy::cast_precision_loss)]
        (total > 0).then(|| (done as f64 / total as f64).clamp(0.0, 1.0))
    }

    /// Asks the worker to stop at its next chunk.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    fn expect(&self, bytes: u64) {
        self.0.total.store(bytes, Ordering::Relaxed);
    }

    fn advance(&self, bytes: u64) {
        self.0.done.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Installs a script's pack under `home`, blocking until it is on disk.
///
/// The detection model comes with the first pack and is shared by every one after it,
/// which is why the size next to the button includes it and the second install is
/// smaller than the first.
///
/// # Errors
/// [`Failure::Cancelled`] when the user asked to stop, and [`Failure::Why`] with a
/// message already phrased for them otherwise.
pub fn install(home: &Path, script: Script, progress: &Progress) -> Result<(), Failure> {
    let pack = packs::of(script).ok_or_else(|| Failure::Why("no such pack".to_owned()))?;

    // The detection model only when it is not already there: two packs share it, and a
    // second download of five megabytes to overwrite an identical file is pure waste.
    let mut wanted: Vec<(&str, Source)> = Vec::with_capacity(2);
    if !complete(&home.join(packs::DETECT.tag), &packs::DETECT) {
        wanted.push((packs::DETECT.tag, packs::DETECT));
    }
    wanted.push((pack.source.tag, pack.source));

    progress.expect(wanted.iter().map(|(_, source)| source.bytes()).sum());
    // No `timeout_per_call`: it runs from the start of a call to the last byte of its
    // body, so sixty seconds of it was not a wait for each read, as it was meant to be, but
    // the longest any file could take -- and a 16 MB pack on a line slower than about
    // 2 Mbit/s never fits, on the first try or on any after it. Each phase has its own
    // limit instead, and the body's is the quiet [`keep`] measures.
    let agent = ureq::Agent::config_builder()
        .timeout_resolve(Some(CONNECT))
        .timeout_connect(Some(CONNECT))
        .timeout_send_request(Some(READ))
        .timeout_recv_response(Some(READ))
        .timeout_recv_body(Some(BODY))
        // Nothing here follows a redirect off HuggingFace's own CDN by accident: the
        // checksum is the real guard, and a body that does not match it is thrown away.
        .build()
        .new_agent();

    for (tag, source) in wanted {
        let directory = home.join(tag);
        let _claim = INSTALLING.claim(&directory, progress)?;
        // Another worker may have put these files in place while this one waited for it.
        if complete(&directory, &source) {
            progress.advance(source.bytes());
            continue;
        }
        std::fs::create_dir_all(&directory).map_err(Failure::why)?;
        // With the directory held, a partial in it is one a download that died left: no
        // other worker is writing here, and under a name of its own nothing else would
        // ever overwrite it or take it away.
        clear_partials(&directory);
        fetch(
            &agent,
            &source.model_url(),
            &directory.join(packs::MODEL),
            source.model_sha256,
            source.model,
            progress,
        )?;
        fetch(
            &agent,
            &source.metadata_url(),
            &directory.join(packs::METADATA),
            source.metadata_sha256,
            source.metadata,
            progress,
        )?;
        info!(tag, directory = %directory.display(), "installed an OCR model");
    }
    Ok(())
}

/// Deletes a script's pack. The detection model stays: it belongs to every pack, and the
/// user removing one of five has not said they are finished with the feature.
///
/// # Errors
/// The message to show, if the directory is there and will not go.
pub fn remove(home: &Path, script: Script) -> Result<(), String> {
    let directory = home.join(script.tag());
    if !directory.exists() {
        return Ok(());
    }
    std::fs::remove_dir_all(&directory).map_err(|why| why.to_string())?;
    info!(directory = %directory.display(), "removed an OCR model");
    Ok(())
}

/// Whether a directory already holds both of a source's files at the right size.
///
/// The size and not the checksum: this runs on the main thread to decide whether to
/// charge the user five megabytes, and hashing 16 MB to answer it would freeze the
/// dialog. The checksum is still what decides whether a *downloaded* file is kept.
fn complete(directory: &Path, source: &Source) -> bool {
    let right = |name: &str, bytes: u64| {
        std::fs::metadata(directory.join(name)).is_ok_and(|meta| meta.len() == bytes)
    };
    right(packs::MODEL, source.model) && right(packs::METADATA, source.metadata)
}

/// Fetches one file, hashing as it goes, and puts it in place only if the hash matches.
fn fetch(
    agent: &ureq::Agent,
    url: &str,
    destination: &Path,
    sha256: &str,
    bytes: u64,
    progress: &Progress,
) -> Result<(), Failure> {
    let partial = partial_for(destination);
    let outcome = stream(agent, url, &partial, sha256, bytes, progress);
    match outcome {
        Ok(()) => std::fs::rename(&partial, destination).map_err(Failure::why),
        Err(e) => {
            // A half-file is worse than no file: it is the right size on a second glance
            // and the wrong bytes on every read after that.
            if let Err(why) = std::fs::remove_file(&partial)
                && why.kind() != std::io::ErrorKind::NotFound
            {
                warn!(path = %partial.display(), "could not remove a partial download: {why}");
            }
            Err(e)
        }
    }
}

fn stream(
    agent: &ureq::Agent,
    url: &str,
    partial: &Path,
    sha256: &str,
    bytes: u64,
    progress: &Progress,
) -> Result<(), Failure> {
    let response = agent.get(url).call().map_err(|e| Failure::Why(reason(url, &e)))?;
    let status = response.status();
    if !status.is_success() {
        return Err(Failure::Why(format!("{url} answered {status}")));
    }
    let chunks = read_apart(response.into_body().into_reader())?;
    keep(&chunks, url, partial, sha256, bytes, READ, progress)
}

/// Reads a body on a thread of its own and hands it over a chunk at a time.
///
/// A thread, because a read of a socket cannot be asked to stop, and this client has no
/// limit for one read, only for the whole body. Reading here and waiting there is what
/// lets [`keep`] give up on a download that has gone quiet, and see Cancel, without
/// waiting for a read to come back. The thread ends with the body, or at the first chunk
/// nobody is there to take.
fn read_apart(mut body: impl Read + Send + 'static) -> Result<Receiver<Chunk>, Failure> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Chunk>(4);
    std::thread::Builder::new()
        .name("ocr-download".into())
        .spawn(move || {
            loop {
                let mut chunk = vec![0_u8; CHUNK];
                let more = match body.read(&mut chunk) {
                    Ok(read) => {
                        chunk.truncate(read);
                        tx.send(Ok(chunk)).is_ok() && read > 0
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        false
                    }
                };
                if !more {
                    break;
                }
            }
        })
        .map_err(Failure::why)?;
    Ok(rx)
}

/// Writes a body's chunks to `partial`, hashing as they come, until its end.
///
/// Gives up when nothing has come for `quiet`, when the user cancels, and when more has
/// come than the `bytes` the file is: the checksum would refuse that too, but only after
/// all of it was on the disk.
fn keep(
    chunks: &Receiver<Chunk>,
    url: &str,
    partial: &Path,
    sha256: &str,
    bytes: u64,
    quiet: Duration,
    progress: &Progress,
) -> Result<(), Failure> {
    let mut file = std::fs::File::create(partial).map_err(Failure::why)?;
    let mut digest = glib::Checksum::new(glib::ChecksumType::Sha256)
        .ok_or_else(|| Failure::Why("this build of GLib has no SHA-256".to_owned()))?;
    let mut kept = 0_u64;
    let mut heard = Instant::now();
    loop {
        if progress.cancelled() {
            return Err(Failure::Cancelled);
        }
        let chunk = match chunks.recv_timeout(TICK.min(quiet)) {
            Ok(chunk) => chunk.map_err(Failure::why)?,
            Err(RecvTimeoutError::Timeout) if heard.elapsed() < quiet => continue,
            Err(RecvTimeoutError::Timeout) => {
                return Err(Failure::Why(format!("{} stopped sending", host(url))));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Failure::Why(format!("the download from {} ended early", host(url))));
            }
        };
        heard = Instant::now();
        if chunk.is_empty() {
            break;
        }
        kept += chunk.len() as u64;
        if kept > bytes {
            return Err(Failure::Why(format!(
                "{} is larger than the file it should be",
                name(url)
            )));
        }
        digest.update(&chunk);
        file.write_all(&chunk).map_err(Failure::why)?;
        progress.advance(chunk.len() as u64);
    }
    file.flush().map_err(Failure::why)?;

    let got = digest.string().unwrap_or_default();
    if got != sha256 {
        return Err(Failure::Why(format!(
            "{} is not the file it should be: expected {}, got {got}",
            name(url),
            sha256
        )));
    }
    Ok(())
}

/// What went wrong, in words rather than in a transport's vocabulary.
///
/// Every one of these is a thing the user can act on -- turn the network on, wait, try
/// again -- and "http error: connection failed" is not.
fn reason(url: &str, error: &ureq::Error) -> String {
    match error {
        ureq::Error::ConnectionFailed | ureq::Error::Io(_) => {
            format!("could not reach {}", host(url))
        }
        ureq::Error::Timeout(_) => format!("{} did not answer in time", host(url)),
        ureq::Error::StatusCode(code) => format!("{} answered {code}", host(url)),
        other => format!("could not download from {}: {other}", host(url)),
    }
}

/// The host part of a URL, for a message that names somewhere the user recognises.
fn host(url: &str) -> &str {
    url.trim_start_matches("https://").split('/').next().unwrap_or(url)
}

/// The file's own name, for the checksum message.
fn name(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

#[cfg(test)]
// A failing assertion should panic, so expect() is the right tool here. The
// workspace-wide ban exists to keep panics out of D-Bus handlers, not out of tests.
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_fraction_needs_a_total() {
        let progress = Progress::new();
        assert_eq!(progress.fraction(), None);
        progress.expect(100);
        progress.advance(25);
        assert_eq!(progress.fraction(), Some(0.25));
        assert_eq!(progress.bytes(), (25, 100));
    }

    /// A server that sends more than it promised must not push the bar past the end.
    #[test]
    fn a_fraction_never_goes_past_one() {
        let progress = Progress::new();
        progress.expect(10);
        progress.advance(40);
        assert_eq!(progress.fraction(), Some(1.0));
    }

    #[test]
    fn cancelling_is_visible_to_the_worker() {
        let progress = Progress::new();
        assert!(!progress.cancelled());
        progress.clone().cancel();
        assert!(progress.cancelled());
    }

    #[test]
    fn a_partial_left_by_a_download_that_died_is_cleared() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let stale = partial_for(&dir.path().join(packs::MODEL));
        std::fs::write(&stale, b"half a model").expect("writes");
        let model = dir.path().join(packs::MODEL);
        std::fs::write(&model, b"a model").expect("writes");
        clear_partials(dir.path());
        assert!(!stale.exists());
        assert!(model.exists(), "only partials go");
    }

    #[test]
    fn two_downloads_never_share_a_partial_file() {
        let destination = Path::new("/home/u/.local/share/ocr/detect/inference.onnx");
        let (first, second) = (partial_for(destination), partial_for(destination));
        assert_ne!(first, second);
        assert_eq!(first.parent(), destination.parent());
        assert_ne!(first, destination.with_extension(PARTIAL));
    }

    /// A second install into a directory waits for the first to give it back.
    #[test]
    fn one_install_at_a_time_per_directory() {
        let installs = Arc::new(Installs::new());
        let directory = Path::new("/home/u/ocr/detect");
        let first = installs.claim(directory, &Progress::new()).expect("free");
        // Another directory is not held up by this one.
        drop(installs.claim(Path::new("/home/u/ocr/latin"), &Progress::new()).expect("free"));

        let second_done = Arc::new(AtomicBool::new(false));
        let waiter = {
            let (installs, done) = (Arc::clone(&installs), Arc::clone(&second_done));
            std::thread::spawn(move || {
                let claim = installs.claim(Path::new("/home/u/ocr/detect"), &Progress::new());
                done.store(true, Ordering::SeqCst);
                claim.is_ok()
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        assert!(!second_done.load(Ordering::SeqCst), "the second claim did not wait");
        drop(first);
        assert!(waiter.join().expect("the waiter"));
        assert!(second_done.load(Ordering::SeqCst));
    }

    /// Cancel reaches a worker that is still waiting for another one's install.
    #[test]
    fn a_waiting_install_can_be_cancelled() {
        let installs = Installs::new();
        let directory = Path::new("/home/u/ocr/detect");
        let _first = installs.claim(directory, &Progress::new()).expect("free");
        let progress = Progress::new();
        progress.cancel();
        assert!(matches!(installs.claim(directory, &progress), Err(Failure::Cancelled)));
    }

    const URL: &str = "https://example.org/pack/inference.onnx";

    fn sha256(bytes: &[u8]) -> String {
        let mut digest = glib::Checksum::new(glib::ChecksumType::Sha256).expect("SHA-256");
        digest.update(bytes);
        digest.string().expect("a digest").to_string()
    }

    /// A body sent `part` at a time with `gap` between the parts, then its end, then
    /// nothing: the sender is kept so the channel stays open, as a socket does.
    fn body(parts: Vec<Vec<u8>>, gap: Duration) -> Receiver<Chunk> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Chunk>(4);
        std::thread::spawn(move || {
            for part in parts {
                std::thread::sleep(gap);
                if tx.send(Ok(part)).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_secs(30));
            drop(tx);
        });
        rx
    }

    /// The whole of the bug: a file that keeps coming is kept however long all of it
    /// takes. Here it takes four times the quiet a download is given up after.
    #[test]
    fn a_slow_download_is_kept_as_long_as_it_keeps_coming() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let partial = dir.path().join("inference.part");
        let parts: Vec<Vec<u8>> = (0..8_u8).map(|n| vec![n; 100]).collect();
        let whole: Vec<u8> = parts.concat();
        let mut sent = parts;
        sent.push(Vec::new());
        let chunks = body(sent, Duration::from_millis(100));
        let progress = Progress::new();

        let quiet = Duration::from_millis(250);
        keep(&chunks, URL, &partial, &sha256(&whole), 800, quiet, &progress)
            .expect("the download is kept");

        assert_eq!(std::fs::read(&partial).expect("the file"), whole);
        assert_eq!(progress.bytes().0, 800);
    }

    /// And one that stops coming is given up on after that quiet, with the server named.
    #[test]
    fn a_download_that_goes_quiet_is_given_up_on() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let chunks = body(vec![vec![1; 10]], Duration::ZERO);
        let began = Instant::now();
        let outcome = keep(
            &chunks,
            URL,
            &dir.path().join("x.part"),
            "",
            100,
            Duration::from_millis(150),
            &Progress::new(),
        );
        match outcome {
            Err(Failure::Why(why)) => assert_eq!(why, "example.org stopped sending"),
            other => panic!("expected a stall, got {other:?}"),
        }
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    /// Cancel is seen while nothing is arriving, not at the next byte.
    #[test]
    fn cancel_does_not_wait_for_the_next_bytes() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let chunks = body(Vec::new(), Duration::ZERO);
        let progress = Progress::new();
        let canceller = progress.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            canceller.cancel();
        });
        let began = Instant::now();
        let outcome = keep(
            &chunks,
            URL,
            &dir.path().join("x.part"),
            "",
            100,
            Duration::from_secs(20),
            &progress,
        );
        assert!(matches!(outcome, Err(Failure::Cancelled)), "{outcome:?}");
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    /// A server that sends more than the file holds is stopped at the file's size, not
    /// after the disk has taken all of it.
    #[test]
    fn more_than_the_file_holds_is_refused() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let partial = dir.path().join("x.part");
        let chunks = body(vec![vec![7; 60], vec![7; 60], vec![7; 60]], Duration::ZERO);
        let outcome =
            keep(&chunks, URL, &partial, "", 100, Duration::from_secs(5), &Progress::new());
        match outcome {
            Err(Failure::Why(why)) => {
                assert_eq!(why, "inference.onnx is larger than the file it should be");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(std::fs::metadata(&partial).expect("the file").len(), 60);
    }

    /// The message names somewhere the user has heard of, not a URL path.
    #[test]
    fn a_failure_names_the_host() {
        let url = "https://huggingface.co/PaddlePaddle/x/resolve/main/inference.onnx";
        assert_eq!(host(url), "huggingface.co");
        assert_eq!(name(url), "inference.onnx");
    }

    /// The one test that actually reaches the network, and therefore the only one that
    /// can say the manifest is right: the URLs resolve, the sizes are the sizes and every
    /// checksum is the file's. Ignored by default so `cargo test` stays offline and
    /// silent; run it after touching `packs.rs` with
    /// `cargo test -p octosnap-app --bin octosnap-app -- --ignored --nocapture`.
    #[test]
    #[ignore = "downloads about 13 MB from huggingface.co"]
    fn a_real_pack_downloads_and_verifies() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let progress = Progress::new();
        install(dir.path(), Script::Cyrillic, &progress).expect("the pack installs");

        let detect = packs::DETECT;
        assert!(complete(&dir.path().join(detect.tag), &detect), "the detection model");
        let pack = packs::of(Script::Cyrillic).expect("a pack");
        assert!(complete(&dir.path().join(pack.source.tag), &pack.source), "the recogniser");

        let (done, total) = progress.bytes();
        assert_eq!(total, detect.bytes() + pack.source.bytes());
        assert_eq!(done, total, "every byte the manifest promised");

        // And it goes away again, leaving the shared model for the next pack.
        remove(dir.path(), Script::Cyrillic).expect("removed");
        assert!(!dir.path().join(pack.source.tag).exists());
        assert!(complete(&dir.path().join(detect.tag), &detect), "the detection model stays");
    }

    /// `complete` is what decides whether the detection model is downloaded again, so a
    /// truncated file has to read as missing rather than as there.
    #[test]
    fn a_file_of_the_wrong_size_is_not_complete() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let source = packs::DETECT;
        assert!(!complete(dir.path(), &source));
        std::fs::write(dir.path().join(packs::MODEL), b"not the model").expect("write");
        std::fs::write(dir.path().join(packs::METADATA), b"nor the metadata").expect("write");
        assert!(!complete(dir.path(), &source));
    }
}
