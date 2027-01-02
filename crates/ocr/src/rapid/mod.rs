// SPDX-License-Identifier: GPL-3.0-or-later

//! RapidOCR: PaddleOCR's detection and recognition models, run by rten.
//!
//! `spec/07` §2.2's default, and the owner's choice (`docs/decisions.md` D82). Two models
//! and no more: DBNet says where the text is, a CTC recogniser says what it says, and the
//! angle classifier PaddleOCR puts between them is left out -- a screenshot is never
//! upside down, and the classifier is a run of a third model per line to discover it.
//!
//! The models ran on ONNX Runtime until D212, loaded from the system or the Flatpak. rten
//! reads the same files, gives the same text, is part of the binary, so there is no library
//! to look for, and keeps some 30 MB once a read is over where ONNX Runtime kept as much as
//! the largest read had needed: 1.8 GB after a screen full of text. It is built from
//! `vendor/rten`, whose README says what is changed there.
//!
//! **Nothing here is asked what is installed.** [`crate::packs::installed`] and
//! [`crate::packs::detector`] answer that from the directory, because the settings page and
//! the capture path both need it before a read and neither can pay for opening a model to
//! find out (D97). `Rapid` uses the same two functions for its own `packs()`.

pub mod detect;
pub mod recognise;

use recognise::{Part, Step};

use std::{
    cmp::Reverse,
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use rten::{Dimension, Model, ModelOptions, RunOptions, ThreadPool};
use rten_tensor::{NdTensor, Tensor, prelude::*};

use crate::{
    Bounds, Gray, OcrError, Word,
    engine::{Engine, Pace, Pack, Script},
    packs,
};

/// Where the model packs live, under `$XDG_DATA_HOME`.
pub const HOME: &str = "octosnap/ocr";

/// The detection model is one file for every script, and this is its directory.
///
/// The same name the manifest installs it under, taken from there rather than spelled
/// again: the half that downloads and the half that loads have to agree, and two string
/// literals in two files do not.
const DETECT: &str = packs::DETECT.tag;

/// How many lines go through the recogniser at once, at most.
const BATCH: usize = 8;

/// How wide a batch may be, in pixels of all its lines together at [`recognise::ROWS`] rows.
///
/// What a run of the model needs grows with the width of its batch, and eight lines across a
/// whole screen are twenty times this. Short lines still go eight at a time, and a piece of a
/// long line ([`recognise::pieces`]) is as wide as this by itself.
const BATCH_WIDTH: u32 = 2400;

/// How many threads look for the lines of a capture somebody waits for, at most. The detector
/// is small, and gains little from more.
const DETECTING: usize = 4;
/// And how many lines, or batches of them, are read at once. [P]
const LANES: usize = 8;

/// How many pieces of a capture every installed pack reads to find out which script it is in, and
/// how long each is, in heights of its line. [P]
const SAMPLE: usize = 16;
const LONG: f64 = 5.0;
/// How much of what a pack reads there has to be in words of its own letters for the capture to be
/// in its script. [P]
const OWN: f32 = 0.03;
/// Or in letters of its own that may stand alone, as an icon does that is taken for one. [P]
const ALONE: f32 = 0.4;
/// And how much less sure of it than the Latin pack it may be. [P]
const LESS_SURE: f32 = 0.05;
/// What looks the same in Cyrillic and in Latin, and so says nothing of which of them it is.
const ALIKE: &str = "АВЕЅІЈКМНОРСТУХаеѕіјорсух";

/// How sure a pack has to be of a line for it to be one. Of an icon, of a photograph, or of the
/// sliver of a line that the selection cut through, it says a few signs and is not sure of them.
/// PaddleOCR leaves out the same.
const SURE: f32 = 0.5;

/// The file names PaddleX exports under, which the packs keep. In `packs` for the same
/// reason `DETECT` is: the downloader writes them and this reads them.
use packs::{METADATA, MODEL};

/// A loaded recognition model, the alphabet that decodes it, and the script it is for, which
/// says how wide it wants a line ([`recognise::width`]).
#[derive(Debug)]
struct Recogniser {
    model: Model,
    characters: Vec<String>,
    script: Script,
}

/// A line of the picture, on its way through a recogniser.
struct Line {
    bounds: Bounds,
    pixels: Gray,
}

/// A piece of one of the lines: all of it, for most.
struct Piece {
    /// Which of the lines it is of.
    line: usize,
    /// How wide the model is given that line, all its pieces together.
    width: u32,
    /// Which of those columns are the piece's.
    columns: Range<u32>,
}

/// What was read of a piece, and which column of its line it begins at.
struct Said {
    line: usize,
    from: u32,
    steps: Vec<Step>,
}

/// The threads a read runs on.
///
/// Sized here and never left to rten, whose own pool takes a thread for every core: that was
/// measured slower than four, at twice the processor time. That pool also outlives the
/// engine, so nothing here may start it: every run is given one of these, and [`load`] says
/// what else would have.
#[derive(Debug)]
struct Crew {
    /// The detector has one picture to look at, so all its threads work on that.
    detector: Arc<ThreadPool>,
    /// How many those are.
    together: usize,
    /// The recogniser has lines, which have nothing to do with each other. So each lane is
    /// one thread that reads whole batches by itself, and none waits for another. Four
    /// threads on one batch after the other read a page of 22 lines in 4.2 s, and four
    /// lanes in 3.1 (D212).
    lanes: Vec<Arc<ThreadPool>>,
}

impl Crew {
    fn new(together: usize, lanes: usize) -> Self {
        let pool = |threads| Arc::new(ThreadPool::with_num_threads(threads));
        Self { detector: pool(together), together, lanes: (0..lanes).map(|_| pool(1)).collect() }
    }

    /// A crew of one thread, which does all there is.
    fn alone(thread: Arc<ThreadPool>) -> Self {
        Self { lanes: vec![Arc::clone(&thread)], detector: thread, together: 1 }
    }
}

/// The engine.
#[derive(Debug)]
pub struct Rapid {
    home: PathBuf,
    detect: Model,
    /// Loaded when first asked for, because a pack is 8 MB of weights and a capture asks
    /// about one script.
    recognisers: Mutex<HashMap<Script, Arc<Recogniser>>>,
    /// The threads of a read somebody waits for, and the one of a read nobody does. Each
    /// started by the first read that needs it: most of the history's reads happen while no
    /// one is waiting for one, and then there are no others.
    waited: OnceLock<Crew>,
    background: OnceLock<Crew>,
}

impl Rapid {
    /// Loads the detection model.
    ///
    /// # Errors
    /// If the detection model is not installed or will not load.
    pub fn open(home: &Path) -> Result<Self, OcrError> {
        Ok(Self {
            home: home.to_path_buf(),
            detect: load(&home.join(DETECT).join(MODEL))?,
            recognisers: Mutex::new(HashMap::new()),
            waited: OnceLock::new(),
            background: OnceLock::new(),
        })
    }

    fn crew(&self, pace: Pace) -> &Crew {
        match pace {
            Pace::Waited => self.waited.get_or_init(|| Crew::new(share(DETECTING), share(LANES))),
            Pace::Background => self
                .background
                .get_or_init(|| Crew::alone(Arc::new(ThreadPool::with_num_threads(1)))),
        }
    }

    /// The pack directory: `$XDG_DATA_HOME/octosnap/ocr`, or `~/.local/share/...`.
    #[must_use]
    pub fn home() -> PathBuf {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
            .unwrap_or_else(|| PathBuf::from("."));
        data.join(HOME)
    }

    /// The scripts there is a pack for on this machine.
    fn installed(&self) -> Vec<Script> {
        Script::ALL.into_iter().filter(|s| packs::installed(&self.home, *s)).collect()
    }

    /// The model that reads `script`, loaded the first time it is asked for. Not under the
    /// lock: [`Self::guess`] asks for several at once.
    fn recogniser(&self, script: Script) -> Result<Arc<Recogniser>, OcrError> {
        if let Some(recogniser) = self.recognisers.lock().map_err(poisoned)?.get(&script) {
            return Ok(Arc::clone(recogniser));
        }
        let directory = self.home.join(script.tag());
        let model = load(&directory.join(MODEL))?;
        let yml = std::fs::read_to_string(directory.join(METADATA))
            .map_err(|why| OcrError::Engine(script.tag().to_string(), why.to_string()))?;
        let characters = recognise::characters(&yml, classes(&model));
        let recogniser = Arc::new(Recogniser { model, characters, script });
        let mut loaded = self.recognisers.lock().map_err(poisoned)?;
        // The one that was first, should another read have loaded it in the meantime.
        Ok(Arc::clone(loaded.entry(script).or_insert(recogniser)))
    }

    /// Which script to read with, when the caller did not say; what has been read with it in
    /// finding out; and which boxes are left to read.
    ///
    /// `spec/07` §2.1 wants auto-detection "by default (script detection + model
    /// confidence)". Every installed pack reads some of the text, from all over the capture,
    /// and [`choose`] says which of them it was for. Script detection proper would be a third
    /// model to download to decide which of the two the user has to run, which is a worse trade
    /// than reading twice.
    fn guess(
        &self,
        image: &Gray,
        boxes: Vec<Bounds>,
        crew: &Crew,
    ) -> (Script, Vec<Word>, Vec<Bounds>) {
        let installed = self.installed();
        let first = installed.first().copied().unwrap_or(Script::Latin);
        if installed.len() < 2 {
            return (first, Vec::new(), boxes);
        }
        let sample = sample(&boxes);
        let (packs, failed): (Vec<_>, Vec<_>) = installed
            .into_iter()
            .map(|script| self.recogniser(script).map_err(|_| (script, None)))
            .partition(Result::is_ok);
        let packs: Vec<Arc<Recogniser>> = packs.into_iter().flatten().collect();
        let read = read_with(&packs, image, &sample, crew);
        let read = packs.iter().zip(read).map(|(pack, read)| (pack.script, read.ok()));
        let read = read.chain(failed.into_iter().filter_map(Result::err)).collect();
        let Some((script, words)) = choose(read) else { return (first, Vec::new(), boxes) };
        // None of them could read: every box is left, for the caller's own read to say why.
        let Some(mut words) = words else { return (script, Vec::new(), boxes) };
        // A short line is read whole there, and once is enough.
        words.retain(|word| boxes.contains(&word.bounds));
        let left = boxes.into_iter().filter(|found| !sample.contains(found)).collect();
        (script, words, left)
    }
}

impl Engine for Rapid {
    fn packs(&self) -> Vec<Pack> {
        packs::all()
            .iter()
            .map(|pack| Pack {
                script: pack.script,
                bytes: pack.bytes,
                installed: packs::installed(&self.home, pack.script),
            })
            .collect()
    }

    fn read(
        &self,
        image: &Gray,
        script: Option<Script>,
        pace: Pace,
    ) -> Result<Vec<Word>, OcrError> {
        let crew = self.crew(pace);
        // The recogniser's model is opened while the detector looks, which takes longer: the
        // engine is let go half a minute after a read, so nearly every one finds it closed,
        // and it is 20 ms of the 200 that reading a line takes. A read nobody waits for stays
        // on its one thread.
        let boxes = std::thread::scope(|scope| {
            if pace == Pace::Waited {
                scope.spawn(|| self.get_ready(script));
            }
            self.boxes(image, crew)
        })?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }
        let (script, mut words, left) = match script {
            Some(script) => (script, Vec::new(), boxes),
            None => self.guess(image, boxes, crew),
        };
        if left.is_empty() {
            return Ok(words);
        }
        let pack = self.recogniser(script)?;
        match read_with(&[pack], image, &left, crew).pop() {
            Some(Err(why)) if words.is_empty() => return Err(why),
            Some(Err(why)) => tracing::warn!("only a part of it was read: {why}"),
            read => words.extend(read.into_iter().flatten().flatten()),
        }
        Ok(words)
    }

    fn get_ready(&self, script: Option<Script>) {
        self.crew(Pace::Waited);
        let wanted = script.map_or_else(|| self.installed(), |script| vec![script]);
        std::thread::scope(|scope| {
            for script in wanted {
                scope.spawn(move || {
                    if let Err(why) = self.recogniser(script) {
                        tracing::debug!(script = script.tag(), "not opened ahead: {why}");
                    }
                });
            }
        });
    }
}

impl Rapid {
    /// Where the text is in `image`, in its own pixels.
    ///
    /// A long capture is looked at a band at a time, each band as a screen would be, with the
    /// boxes moved back into the whole capture's pixels. See `detect::bands`.
    fn boxes(&self, image: &Gray, crew: &Crew) -> Result<Vec<Bounds>, OcrError> {
        let bands = detect::bands(image.width(), image.height());
        if bands.len() == 1 {
            return self.find(image, crew);
        }
        let mut boxes = Vec::new();
        for (at, &(top, tall)) in bands.iter().enumerate() {
            let whole = Bounds::new(0, top as i32, image.width() as i32, tall as i32);
            let Some(band) = image.crop(whole) else { continue };
            boxes.extend(
                self.find(&band, crew)?
                    .into_iter()
                    .map(|found| Bounds { y: found.y + top as i32, ..found })
                    .filter(|found| detect::owns(&bands, at, *found)),
            );
        }
        Ok(boxes)
    }

    /// Where the text is in one band.
    fn find(&self, image: &Gray, crew: &Crew) -> Result<Vec<Bounds>, OcrError> {
        if let Some(roomy) = detect::roomy(image) {
            let found = self.find_as_it_is(&roomy, crew)?;
            let found = found.into_iter().filter_map(|found| detect::unroomy(found, image));
            let found: Vec<Bounds> = found.collect();
            // A button that is all there is of the capture was found without the room and not
            // with it, about once in a thousand captures.
            if !found.is_empty() {
                return Ok(found);
            }
        }
        self.find_as_it_is(image, crew)
    }

    fn find_as_it_is(&self, image: &Gray, crew: &Crew) -> Result<Vec<Bounds>, OcrError> {
        let (width, height, ratio) = detect::scout(image.width(), image.height());
        let mut boxes = self.look(image, width, height, ratio, crew)?;
        // One throwaway look to find out how big the type is, then the real one at the
        // scale that answer implies. See `detect::scout`.
        if let Some(wanted) = detect::again(&boxes, ratio) {
            let (width, height, ratio) = detect::fit(image.width(), image.height(), wanted);
            boxes = self.look(image, width, height, ratio, crew)?;
        }
        Ok(boxes)
    }

    /// One detection pass, at the size given.
    fn look(
        &self,
        image: &Gray,
        width: u32,
        height: u32,
        ratio: f64,
        crew: &Crew,
    ) -> Result<Vec<Bounds>, OcrError> {
        let values = detect::tensor(image, width, height);
        let shape = [1, 3, height as usize, width as usize];
        let (_, map) = run(&self.detect, &crew.detector, shape, values)
            .map_err(|why| OcrError::Engine("the detection model".to_string(), why))?;
        let found = detect::boxes(&map, width, height, (image.width(), image.height()));
        tracing::debug!(width, height, ratio, boxes = found.len(), "a detection pass");
        Ok(found)
    }
}

/// Every box, read by each of these packs, a batch of lines at a time.
///
/// A run of the model has a cost of its own, whatever it is given: a page of 120 labels takes
/// 13 % longer with one line a run (D212), and on ONNX Runtime most of a line's 30 ms was
/// that. So lines that are alike in shape go through together.
///
/// Sorted by width first, because a batch is as wide as its widest member and every
/// narrower line in it is padded out to that width -- pairing a word with a paragraph
/// wastes more arithmetic than the batching saves.
fn read_with(
    packs: &[Arc<Recogniser>],
    image: &Gray,
    boxes: &[Bounds],
    crew: &Crew,
) -> Vec<Result<Vec<Word>, OcrError>> {
    let lines: Vec<Line> = boxes
        .iter()
        .filter_map(|bounds| Some(Line { bounds: *bounds, pixels: image.crop(*bounds)? }))
        .collect();
    let pieces: Vec<Vec<Piece>> = packs.iter().map(|pack| pieces(&lines, pack.script)).collect();
    let most = batch_width(pieces.iter().flatten().map(Piece::wide), crew.lanes.len());
    let mut batches: Vec<(usize, &[Piece])> = pieces
        .iter()
        .enumerate()
        .flat_map(|(pack, pieces)| {
            let widths: Vec<u32> = pieces.iter().map(Piece::wide).collect();
            batches(&widths, most).into_iter().map(move |batch| (pack, &pieces[batch]))
        })
        .collect();
    // The widest are taken first: the last batches decide when the read is over, and a narrow
    // one leaves the other lanes the least time with nothing to do.
    batches.sort_by_key(|(_, batch)| Reverse(batch.last().map(Piece::wide)));

    // One batch or two, which is what a capture of a line or two comes to, would leave most
    // lanes with nothing to do. So the detector's threads read them together.
    let few = batches.len() <= crew.together / 2;
    let lanes = if few { std::slice::from_ref(&crew.detector) } else { &crew.lanes };
    let read = shared(lanes, batches.len(), |pool, at| {
        let (pack, batch) = batches[at];
        read_batch(&packs[pack], pool, batch, &lines)
    });

    let mut said: Vec<Vec<Said>> = packs.iter().map(|_| Vec::new()).collect();
    let mut failures: Vec<Vec<String>> = packs.iter().map(|_| Vec::new()).collect();
    for ((pack, batch), read) in batches.iter().zip(read) {
        match read {
            Ok(read) => said[*pack].extend(read),
            Err(why) => {
                tracing::warn!(lines = batch.len(), "a batch of lines could not be read: {why}");
                failures[*pack].push(why);
            }
        }
    }
    let read = packs.iter().zip(said).zip(failures);
    read.map(|((pack, said), failures)| finish(pack.words(&lines, said), &failures)).collect()
}

impl Recogniser {
    /// What was `said` of the pieces of these lines, as a word for each line that has text.
    fn words(&self, lines: &[Line], mut said: Vec<Said>) -> Vec<Word> {
        said.sort_by_key(|piece| (piece.line, piece.from));
        let mut words = Vec::with_capacity(lines.len());
        for of_a_line in said.chunk_by_mut(|one, next| one.line == next.line) {
            let line = of_a_line.first().map_or(0, |piece| piece.line);
            let of_a_line = of_a_line.iter_mut();
            let steps = of_a_line.map(|piece| (piece.from, std::mem::take(&mut piece.steps)));
            let (text, sure) = recognise::text(&recognise::join(steps.collect()), &self.characters);
            if sure >= SURE && !text.trim().is_empty() {
                words.push(Word::new(text, lines[line].bounds, sure));
            }
        }
        words
    }
}

impl Piece {
    fn wide(&self) -> u32 {
        self.columns.len() as u32
    }
}

/// These lines as the pack for `script` is given them, the narrowest first.
fn pieces(lines: &[Line], script: Script) -> Vec<Piece> {
    let mut pieces: Vec<Piece> = lines
        .iter()
        .enumerate()
        .flat_map(|(line, Line { pixels, .. })| {
            let width = recognise::width(pixels, script);
            let of_it = recognise::pieces(width).into_iter();
            of_it.map(move |columns| Piece { line, width, columns })
        })
        .collect();
    pieces.sort_by_key(Piece::wide);
    pieces
}

/// `many` pieces of work, done by as many lanes as there are for them, with their results in
/// order. Each is one lane's from end to end, and a lane takes the next there is when it has
/// done the last.
fn shared<T: Send>(
    lanes: &[Arc<ThreadPool>],
    many: usize,
    work: impl Fn(&Arc<ThreadPool>, usize) -> T + Sync,
) -> Vec<T> {
    let taken = AtomicUsize::new(0);
    let run = |lane: &Arc<ThreadPool>| {
        let next = || Some(taken.fetch_add(1, Ordering::Relaxed)).filter(|at| *at < many);
        std::iter::from_fn(next).map(|at| (at, work(lane, at))).collect::<Vec<_>>()
    };
    let mut done = Vec::with_capacity(many);
    std::thread::scope(|scope| {
        let mut lanes = lanes.iter().take(many);
        let own = lanes.next();
        let others: Vec<_> = lanes.map(|lane| scope.spawn(|| run(lane))).collect();
        // The first lane is run from here, so work on one thread starts no other.
        done.extend(own.map(run).unwrap_or_default());
        for other in others {
            match other.join() {
                Ok(more) => done.extend(more),
                // As it would have if the work had been done on this thread.
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, done)| done).collect()
}

/// How wide a batch may be when so many lanes share the lines.
///
/// A dozen short lines fill three batches, and three lanes of six then have nothing to do while
/// somebody waits. So of few lines the batches are small enough for every lane to get two.
fn batch_width(widths: impl IntoIterator<Item = u32>, lanes: usize) -> u32 {
    let all: u64 = widths.into_iter().map(u64::from).sum();
    let each = if lanes == 1 { all } else { all / (2 * lanes as u64) };
    each.min(BATCH_WIDTH.into()) as u32
}

/// Which lines go through together, by their widths in the order they will be read: at most
/// [`BATCH`] of them, and at most `most` once each is padded to the widest.
fn batches(widths: &[u32], most: u32) -> Vec<Range<usize>> {
    let mut batches: Vec<Range<usize>> = Vec::new();
    let mut widest = 0;
    for (at, width) in widths.iter().enumerate() {
        if let Some(batch) = batches.last_mut() {
            let wide = widest.max(*width);
            let lines = batch.len() + 1;
            if lines <= BATCH && wide.saturating_mul(lines as u32) <= most {
                batch.end = at + 1;
                widest = wide;
                continue;
            }
        }
        batches.push(at..at + 1);
        widest = *width;
    }
    batches
}

/// One batch through the recogniser: what it says of every piece in it.
fn read_batch(
    recogniser: &Recogniser,
    pool: &Arc<ThreadPool>,
    batch: &[Piece],
    lines: &[Line],
) -> Result<Vec<Said>, String> {
    let parts: Vec<Part> = batch
        .iter()
        .map(|Piece { line, width, columns }| {
            let line = &lines[*line].pixels;
            Part { line, width: *width, columns: columns.clone() }
        })
        .collect();
    let (wide, values) = recognise::tensor(&parts);
    let shape = [batch.len(), 3, recognise::ROWS as usize, wide];
    let (shape, logits) = run(&recogniser.model, pool, shape, values)?;
    let &[_, steps, classes] = shape.as_slice() else {
        return Err(format!("an output of shape {shape:?}, not [lines, steps, classes]"));
    };
    let said = batch.iter().zip(logits.chunks_exact((steps * classes).max(1)));
    Ok(said
        .map(|(Piece { line, columns, .. }, logits)| Said {
            line: *line,
            from: columns.start,
            steps: recognise::likeliest(logits, classes, columns.len() as u32),
        })
        .collect())
}

/// What a read comes to once every batch has been tried.
///
/// A batch that failed while others read keeps what the others found: a partial page is
/// more use than an error. A read where batches failed and nothing was found is an error,
/// because "no text" would tell the user the picture is blank when it is the model that
/// would not run.
fn finish(words: Vec<Word>, failures: &[String]) -> Result<Vec<Word>, OcrError> {
    match failures.first() {
        Some(why) if words.is_empty() => {
            Err(OcrError::Engine("the recognition model".to_string(), why.clone()))
        }
        _ => Ok(words),
    }
}

/// What every pack reads to find out which script a capture is in: [`SAMPLE`] pieces, evenly
/// over all of its text, as if the lines were laid end to end. Or all of it, if that is no more.
///
/// Whole lines until D212, and four of them: a paragraph in another script had one of the four at
/// best, and four lines right across a page took each pack longer than the choice was worth.
fn sample(boxes: &[Bounds]) -> Vec<Bounds> {
    let long = |line: &Bounds| f64::from(line.width) / f64::from(line.height.max(1));
    let apart = boxes.iter().map(long).sum::<f64>() / SAMPLE as f64;
    if apart <= LONG {
        return boxes.to_vec();
    }
    let mut pieces = Vec::with_capacity(SAMPLE);
    // Where the middle of the next piece is, from where the line begins.
    let mut middle = apart / 2.0;
    for line in boxes {
        let (all, tall) = (long(line), f64::from(line.height));
        while middle <= all {
            let some = LONG.min(all);
            let from = (middle - some / 2.0).clamp(0.0, all - some);
            pieces.push(Bounds {
                x: line.x + (from * tall) as i32,
                width: (some * tall).round() as i32,
                ..*line
            });
            middle += apart;
        }
        middle -= all;
    }
    pieces
}

/// The pack a capture is for, with what it read of the sample. `None` for the words is one that
/// could not read at all: it is taken only when none could, and the caller's own read then says
/// why.
///
/// Every model reads Latin letters, and the Latin one nothing else. So how sure they are says
/// little about a capture in Latin letters: the surest was the pack of another script for 154 of
/// 355 such pages, and it reads them slower and a little worse (D212). What says something is a
/// pack that finds words of its own. It is taken then, and few of them are enough: it reads the
/// Latin letters around them nearly as well, and the Latin one leaves a hole where they are.
/// Unless the Latin one is surer still, for then they are a pack's guess at something else.
fn choose(read: Vec<(Script, Option<Vec<Word>>)>) -> Option<(Script, Option<Vec<Word>>)> {
    // All together and not on average: a line a pack made nothing of is one it is not sure of.
    let sure = |words: &Option<Vec<Word>>| {
        words.as_ref().map_or(-1.0, |words| words.iter().map(|word| word.confidence).sum::<f32>())
    };
    let lines = read.iter().flat_map(|(_, words)| words).map(Vec::len).max().unwrap_or(0) as f32;
    let latin = read.iter().find(|(script, words)| *script == Script::Latin && words.is_some());
    let latin = latin.map(|(_, words)| sure(words));
    let fits = |(script, words): &(Script, Option<Vec<Word>>)| match latin {
        // With no Latin pack to fall back on, any of the others does for its letters.
        None => true,
        Some(latin) => {
            *script != Script::Latin
                && writes(*script, words.as_deref().unwrap_or_default())
                && sure(words) + LESS_SURE * lines >= latin
        }
    };
    let (fit, rest): (Vec<_>, Vec<_>) = read.into_iter().partition(fits);
    fit.into_iter()
        .max_by(|(_, a), (_, b)| sure(a).total_cmp(&sure(b)))
        .or_else(|| rest.into_iter().find(|(script, _)| *script == Script::Latin))
}

/// Whether enough of the letters in `words` are `script`'s own, by [`OWN`] and [`ALONE`].
///
/// A syllable of Korean and a character of Chinese or Japanese say as much as two letters, and
/// count for two.
fn writes(script: Script, words: &[Word]) -> bool {
    let each = if matches!(script, Script::Cjk | Script::Korean) { 2 } else { 1 };
    let says = |letters: &str| letters.chars().filter(|letter| !ALIKE.contains(*letter)).count();
    let (mut together, mut alone, mut others) = (0, 0, 0);
    for text in words.iter().map(|word| word.text.as_str()) {
        for own in text.split(|letter| !script.writes(letter)) {
            let place = if own.chars().nth(1).is_some() { &mut together } else { &mut alone };
            *place += each * says(own);
        }
        let other = |letter: char| letter.is_alphabetic() && !script.writes(letter);
        others += says(&text.replace(|letter| !other(letter), ""));
    }
    let share = |own: usize| own as f32 / (together + alone + others).max(1) as f32;
    share(together) >= OWN || share(together + alone) >= ALONE
}

/// One run of a model on `pool`: a picture in, as the models want it, and the shape and
/// values of their one output.
fn run(
    model: &Model,
    pool: &Arc<ThreadPool>,
    shape: [usize; 4],
    values: Vec<f32>,
) -> Result<(Vec<usize>, Vec<f32>), String> {
    let input = NdTensor::from_data(shape, values);
    // Always a pool of ours. rten's own has a thread for every core, which was measured
    // slower than four, at twice the processor time.
    let options = RunOptions::default().with_thread_pool(Some(Arc::clone(pool)));
    let output = model.run_one(input.into(), Some(options)).map_err(|why| why.to_string())?;
    let output: Tensor<f32> =
        output.try_into().map_err(|_| "an output that is not of 32-bit floats".to_string())?;
    Ok((output.shape().to_vec(), output.into_data()))
}

/// How many classes the recogniser's output has, which is what says whether the model was
/// trained with a space character. Zero when the model does not say.
fn classes(model: &Model) -> usize {
    let output = model.output_ids().first().and_then(|id| model.node_info(*id));
    match output.and_then(|info| info.shape()).and_then(|shape| shape.last().cloned()) {
        Some(Dimension::Fixed(classes)) => classes,
        _ => 0,
    }
}

fn load(model: &Path) -> Result<Model, OcrError> {
    if !model.is_file() {
        return Err(OcrError::Missing("the model"));
    }
    // Every operator rten has, not only the ones today's packs use: that would be 1.9 MB
    // less, and a pack that needed one more would not load.
    //
    // rten rewrites the graph as it loads it. Our copy of rten does two things there that the
    // published one does not: it joins each convolution with the scaling and the activation
    // that follow it in these models, which takes 15 to 17 % off a read, and it starts no pool
    // of threads that outlives the loading. See vendor/README.md (D212).
    ModelOptions::with_all_ops()
        .enable_optimization(true)
        .load_file(model)
        .map_err(|why| OcrError::Engine(model.display().to_string(), why.to_string()))
}

/// Half the processors, and at most so many. A screenshot tool that takes every one while
/// somebody waits is worse than a slow one.
fn share(most: usize) -> usize {
    std::thread::available_parallelism().map_or(2, |all| (all.get() / 2).clamp(1, most))
}

fn poisoned<T>(_: std::sync::PoisonError<T>) -> OcrError {
    OcrError::Engine("the engine".to_string(), "a previous read panicked".to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn word() -> Word {
        Word::new("text".to_string(), Bounds { x: 0, y: 0, width: 10, height: 10 }, 0.9)
    }

    /// A model that would not run is not a picture with no text in it.
    #[test]
    fn a_read_where_every_batch_failed_is_an_error() {
        assert!(matches!(
            finish(Vec::new(), &["bad shape".to_string()]),
            Err(OcrError::Engine(..))
        ));
        assert_eq!(finish(Vec::new(), &[]).unwrap(), Vec::<Word>::new());
    }

    fn said(text: &str, sure: f32) -> Option<Vec<Word>> {
        Some(vec![Word { text: text.to_string(), confidence: sure, ..word() }])
    }

    /// Which pack is taken of those that read what they are given here.
    fn chosen<const N: usize>(read: [(Script, Option<Vec<Word>>); N]) -> Script {
        choose(read.to_vec()).expect("a pack").0
    }

    #[test]
    fn a_pack_is_taken_for_the_letters_that_are_its_own() {
        // Every pack reads Latin letters, and one of them is always a little surer.
        let latin = said("Save as PDF", 0.97);
        assert_eq!(
            chosen([
                (Script::Latin, latin.clone()),
                (Script::Cyrillic, said("Save as РDF", 0.99)),
                (Script::Cjk, said("Save as PDF 口", 0.98)),
                (Script::Arabic, latin.clone()),
            ]),
            Script::Latin
        );
        // The Latin one makes something of any script, and is not so sure of it.
        let read = [
            (Script::Latin, said("CoxpaHTb Kak PDF", 0.78)),
            (Script::Cyrillic, said("Сохранить как PDF", 0.98)),
            (Script::Cjk, said("Coxpahitb kak PDF", 0.71)),
        ];
        assert_eq!(chosen(read), Script::Cyrillic);
        // Hardly less sure is no reason to lose what it cannot read.
        let read = [(Script::Latin, said("OK 100", 0.99)), (Script::Korean, said("OK 확인", 0.96))];
        assert_eq!(chosen(read), Script::Korean);
        let read = [(Script::Latin, said("OK 100", 0.99)), (Script::Korean, said("OK 확인", 0.6))];
        assert_eq!(chosen(read), Script::Latin);
        // Letters that look the same in both are not a capture in the other script.
        let read = [
            (Script::Latin, said("CH99 3127 TOP", 0.98)),
            (Script::Cyrillic, said("СН99 3127 ТОР", 0.99)),
        ];
        assert_eq!(chosen(read), Script::Latin);
        // Sure of the one scrap it read of two lines, where the other read both.
        let mut both = said("مرحبا", 0.8);
        both.as_mut().expect("words").extend(said("بالعالم", 0.8).expect("words"));
        assert_eq!(
            chosen([(Script::Latin, said(")", 0.97)), (Script::Arabic, both)]),
            Script::Arabic
        );
        // A single word among Latin ones is lost by the pack that is not for it, and an icon
        // that was taken for a letter is no word.
        let page = "Anna wrote to all of us on Monday. Subject: ";
        let read = |more: &str| {
            [
                (Script::Latin, said(page, 0.97)),
                (Script::Cyrillic, said(&format!("{page}{more}"), 0.96)),
            ]
        };
        assert_eq!(chosen(read("Отчёт")), Script::Cyrillic);
        assert_eq!(chosen(read("Ж 12 Д")), Script::Latin);
        assert_eq!(
            chosen([(Script::Latin, said("n", 0.6)), (Script::Cjk, said("是", 0.9))]),
            Script::Cjk,
            "but one letter that is all there is, is"
        );
        // Of two that find letters of their own, the surer.
        let read = [
            (Script::Latin, said("A-t3", 0.4)),
            (Script::Cjk, said("하국어", 0.5)),
            (Script::Korean, said("한국어", 0.99)),
        ];
        assert_eq!(chosen(read), Script::Korean);
    }

    #[test]
    fn a_pack_that_failed_is_taken_only_when_all_have() {
        let words = said("text", 0.6);
        let read = vec![(Script::Latin, words.clone()), (Script::Arabic, None)];
        assert_eq!(choose(read), Some((Script::Latin, words.clone())));
        // Without a Latin pack, or with one that will not run, the surest of the rest.
        let read = [(Script::Cyrillic, words.clone()), (Script::Cjk, said("text", 0.9))];
        assert_eq!(chosen(read), Script::Cjk);
        let read = [(Script::Latin, None), (Script::Cyrillic, words)];
        assert_eq!(chosen(read), Script::Cyrillic);
        // Nothing found is an answer, where a failure is none.
        let read = [(Script::Cjk, Some(Vec::new())), (Script::Arabic, None)];
        assert_eq!(chosen(read), Script::Cjk);
        assert_eq!(choose(vec![(Script::Arabic, None)]), Some((Script::Arabic, None)));
        assert_eq!(choose(Vec::new()), None);
    }

    #[test]
    fn the_sample_is_pieces_from_all_over_the_text() {
        // Ten lines of 40 heights each: 400 in all, so a piece every 25.
        let lines: Vec<Bounds> = (0..10).map(|y| Bounds::new(7, y * 20, 400, 10)).collect();
        let pieces = sample(&lines);
        assert_eq!(pieces.len(), SAMPLE);
        assert_eq!(pieces[0], Bounds::new(7 + 100, 0, 50, 10), "12.5 heights in, less half of 5");
        assert_eq!(pieces[1], Bounds::new(7 + 350, 0, 50, 10));
        assert_eq!(pieces[2], Bounds::new(7 + 200, 20, 50, 10));
        assert_eq!(pieces[SAMPLE - 1].y, 180);
        // A line that is no longer than a piece is one, whole: it need not be read again.
        let labels: Vec<Bounds> = (0..60).map(|y| Bounds::new(0, y * 20, 30, 10)).collect();
        let whole = sample(&labels);
        assert_eq!(whole.len(), SAMPLE);
        assert!(whole.iter().all(|piece| labels.contains(piece)));
        // Of little text it is all.
        assert_eq!(sample(&labels[..26]), &labels[..26]);
        assert_eq!(sample(&[]), Vec::new());
        // Nor does a box without a height end it, or one line alone.
        assert_eq!(sample(&[Bounds::new(0, 0, 900, 0)]).len(), SAMPLE);
        let one = sample(&[Bounds::new(0, 0, 1000, 10)]);
        assert!(one.len() == SAMPLE && one.iter().all(|b| b.x >= 0 && b.x + b.width <= 1000));
    }

    #[test]
    fn work_is_shared_among_the_lanes_and_comes_back_in_order() {
        let crew = Crew::new(1, 3);
        let here = std::thread::current().id();
        let done = shared(&crew.lanes, 40, |_, at| {
            std::thread::sleep(std::time::Duration::from_millis(u64::from(at % 3 == 0)));
            (at, std::thread::current().id())
        });
        assert_eq!(done.iter().map(|(at, _)| *at).collect::<Vec<_>>(), (0..40).collect::<Vec<_>>());
        // One lane, or one piece of work, starts no thread.
        assert!(
            shared(&crew.lanes[..1], 5, |_, _| std::thread::current().id())
                .iter()
                .all(|t| *t == here)
        );
        assert_eq!(shared(&crew.lanes, 1, |_, _| std::thread::current().id()), vec![here]);
        assert_eq!(shared(&crew.lanes, 0, |_, at| at), Vec::<usize>::new());
    }

    #[test]
    fn a_batch_is_eight_lines_or_as_wide_as_allowed_whichever_comes_first() {
        let batches = |widths: &[u32]| batches(widths, BATCH_WIDTH);
        // Short lines go eight at a time.
        assert_eq!(batches(&[100; 20]), vec![0..8, 8..16, 16..20]);
        // Three of 800 pixels are the whole width, and a fourth is the next batch.
        assert_eq!(batches(&[800; 4]), vec![0..3, 3..4]);
        // Every line is padded to the widest, so a wide one counts for all of them.
        assert_eq!(batches(&[100, 100, 100, 600, 900]), vec![0..4, 4..5]);
        // What is as wide as a batch may be, or wider, is still read, alone.
        assert_eq!(batches(&[2400, 2408]), vec![0..1, 1..2]);
        assert_eq!(batches(&[]), Vec::<std::ops::Range<usize>>::new());
    }

    #[test]
    fn few_lines_are_in_small_batches_so_that_every_lane_has_some() {
        let short = [600; 12];
        assert_eq!(batches(&short, batch_width(short, 6)).len(), 12);
        assert_eq!(batches(&short, batch_width(short, 2)).len(), 4);
        // Not with one lane, which has them all to read either way.
        assert_eq!(batches(&short, batch_width(short, 1)).len(), 3);
        // Nor where there are enough for every lane as it is.
        assert_eq!(batch_width([600; 60], 6), BATCH_WIDTH);
        assert_eq!(batches(&[90, 90], batch_width([90, 90], 8)), vec![0..1, 1..2]);
        assert_eq!(batch_width([], 6), 0);
    }

    /// The history's reads are to leave the person's cores alone.
    #[test]
    fn a_background_read_has_one_thread_and_a_waited_one_half_the_processors_at_most() {
        let crew = Crew::alone(Arc::new(ThreadPool::with_num_threads(1)));
        assert_eq!(crew.lanes.len(), 1);
        assert!(Arc::ptr_eq(&crew.lanes[0], &crew.detector), "the one thread does both");
        assert_eq!(Crew::new(4, 6).lanes.len(), 6);
        let all = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
        assert!((1..=DETECTING.min(all)).contains(&share(DETECTING)));
        assert!((1..=LANES.min(all)).contains(&share(LANES)));
    }

    #[test]
    fn a_batch_that_failed_beside_one_that_read_keeps_what_was_read() {
        assert_eq!(finish(vec![word()], &["bad shape".to_string()]).unwrap(), vec![word()]);
    }
}
