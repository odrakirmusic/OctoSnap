// SPDX-License-Identifier: GPL-3.0-or-later
//! The GStreamer graph a GIF is taken through, in system memory at the GIF's own frame
//! rate and size (`spec/06` §4.1, D68):
//!
//! ```text
//! pipewiresrc keepalive-time=K ! video/x-raw,max-framerate=M ! videorate
//!   ! video/x-raw,framerate=F/1 (videorate's fillers end here) ! videocrop
//!   (unchanged frames end here) ! videoscale method=lanczos ! video/x-raw,width=W,height=H ! videoconvert
//!   ! video/x-raw,format=RGBA ! appsink
//! ```
//!
//! `keepalive-time` first: the stream is damage-driven and a still screen otherwise
//! records nothing (`docs/spikes/11`). `max-framerate` is what the compositor is asked to
//! send at most, where the plan has one ([`crate::gif::stream_rate`]): a frame it does not
//! send is one it neither paints nor reads back. `videorate` next, so a frame the GIF will not keep
//! is dropped before it is cropped, scaled or converted. The crop is the selection in the
//! monitor's physical pixels, planned in [`crate::gif`]; the scale is `gif-max-width`, done
//! with Lanczos taps rather than videoscale's default two, so small text survives it.
//! A frame whose crop shows what the last one showed goes no further ([`Unchanged`]): the
//! reel would only compare it and throw it away, and when it shows is all that is kept of it.
//! The copies `videorate` itself makes, to fill its rate when the stream is late, are known for
//! what they are without a look, and stop before even the crop ([`Gate::filler`]).
//! Every frame the sink gets is copied once into an RGBA image and offered to the encoder's
//! thread through a bounded channel -- **offered**, never waited on: a frame the encoder has
//! no room for is dropped at the sink, so the stream stays live whatever the encoder is
//! doing (D103).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gst::prelude::*;
use gst_video::prelude::*;
use imgref::ImgVec;
use rgb::RGBA8;

use crate::gif::GifPlan;
use crate::screencast::Target;

/// One frame for the encoder: its index from zero, when it shows, its pixels.
#[derive(Debug)]
pub struct Frame {
    pub index: usize,
    /// Seconds since the first frame.
    pub pts: f64,
    pub image: ImgVec<RGBA8>,
}

/// The memory of frames that are done with, which the next ones are copied into.
///
/// A frame is megabytes. Memory of that size goes back to the kernel when it is freed (D128),
/// and the kernel clears it again for the next frame, a page at a time. That took as long as
/// the copy itself.
#[derive(Debug, Clone, Default)]
pub struct Spare(Arc<Mutex<Vec<Vec<RGBA8>>>>);

impl Spare {
    /// How many are kept: the reel holds the last frame to compare the next with, so two go
    /// round while its writing keeps up.
    const KEPT: usize = 2;

    /// Memory for a frame, empty, and with room for as much as it held before.
    fn take(&self) -> Vec<RGBA8> {
        self.0.lock().ok().and_then(|mut spare| spare.pop()).unwrap_or_default()
    }

    /// Takes a frame that nobody needs any more.
    pub fn give(&self, frame: ImgVec<RGBA8>) {
        let mut pixels = frame.into_buf();
        pixels.clear();
        if let Ok(mut spare) = self.0.lock()
            && spare.len() < Self::KEPT
        {
            spare.push(pixels);
        }
    }

    /// The same for one that somebody else may still hold: the last to let go of it gives it.
    pub fn give_shared(&self, frame: Arc<ImgVec<RGBA8>>) {
        if let Some(frame) = Arc::into_inner(frame) {
            self.give(frame);
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    #[error("GStreamer could not be initialised: {0}")]
    Init(#[from] glib::Error),
    #[error("GStreamer has no `{0}` element; is the plugin installed?")]
    MissingElement(&'static str),
    #[error("the graph could not be linked: {0}")]
    Link(#[from] glib::BoolError),
    #[error("a size of {0} does not fit the graph's properties")]
    Range(u32),
    #[error("the graph would not start playing")]
    Play,
}

/// The built graph. Frames flow to the channel it was built with until EOS or
/// [`Graph::shutdown`].
#[derive(Debug)]
pub struct Graph {
    pipeline: gst::Pipeline,
    frames: Arc<Mutex<Option<SyncSender<Frame>>>>,
    taken: Arc<AtomicU64>,
    /// Frames the sink dropped because the encoder had no room for them.
    dropped: Arc<AtomicU64>,
    /// When `play` was called, so the sink can say how long the first frame took.
    played: Arc<Mutex<Option<Instant>>>,
    /// How long the first frame took after `play`, in milliseconds; zero until it comes.
    first_frame: Arc<AtomicU64>,
    /// False while the graph is *armed*: running, negotiated, and throwing its frames
    /// away. See [`Graph::set_capturing`].
    capturing: Arc<AtomicBool>,
    /// Frames that showed what the one before them did, and were stopped before the scale.
    unchanged: Arc<AtomicU64>,
}

impl Graph {
    /// Builds the graph for `plan` against `target`, delivering into `frames`.
    ///
    /// `capturing` false builds it **armed**: it plays and negotiates like any other, and
    /// drops every frame at the sink until [`Graph::set_capturing`] turns it on. That is
    /// what lets the whole start happen during the countdown (D70).
    ///
    /// `until` is written with the time of the last frame captured, in milliseconds from the
    /// first, whether or not it reaches `frames`: a screen that stands still sends none, and
    /// the recording is no shorter for that.
    ///
    /// `spare` is where whoever reads `frames` gives them back ([`Spare`]).
    pub fn build(
        plan: &GifPlan,
        target: Target,
        frames: SyncSender<Frame>,
        capturing: bool,
        until: Arc<AtomicU64>,
        spare: Spare,
    ) -> Result<Self, GraphError> {
        gst::init()?;

        let pipewiresrc = factory("pipewiresrc")?;
        let src = pipewiresrc
            .create()
            .property("keepalive-time", int(plan.keepalive_ms)?)
            .property("do-timestamp", true);
        let src = match target {
            Target::NodeId(id) => src.property("path", id.to_string()),
            Target::Serial(serial) => src.property("target-object", serial.to_string()),
        }
        .build()?;

        // System memory, which Mutter fills by painting the stage afresh. The extension
        // keeps the red frame out of what that paint puts in this crop (D115); a stream of
        // another kind is not known to put its pixels in the same places.
        let system_memory = factory("capsfilter")?
            .create()
            .property("caps", source_caps(plan.max_framerate)?)
            .build()?;
        let rate = factory("videorate")?.create().build()?;
        let at_rate = factory("capsfilter")?
            .create()
            .property(
                "caps",
                gst::Caps::builder("video/x-raw")
                    .field("framerate", gst::Fraction::new(int(plan.fps)?, 1))
                    .build(),
            )
            .build()?;
        let crop = factory("videocrop")?
            .create()
            .property("left", int(plan.crop.left)?)
            .property("top", int(plan.crop.top)?)
            .property("right", int(plan.crop.right)?)
            .property("bottom", int(plan.crop.bottom)?)
            .build()?;
        // Lanczos, not the default bilinear. GStreamer's bilinear is a **2-tap** filter:
        // scaling 1920 px down to `gif-max-width` it reads two source pixels per output
        // pixel and throws the rest away, which on screen content -- one-pixel strokes,
        // hairlines, hard edges -- aliases the small text into mush and then hands the
        // mush to a 256-colour palette. Lanczos sizes its taps from the scale factor, so
        // every source pixel that contributes is read; text downscaled with it stays
        // legible. It costs nothing at 1:1, where videoscale passes the buffer through,
        // and at GIF sizes the cost is well under a frame interval.
        let scale =
            factory("videoscale")?.create().property_from_str("method", "lanczos").build()?;
        let at_size = factory("capsfilter")?
            .create()
            .property(
                "caps",
                gst::Caps::builder("video/x-raw")
                    .field("width", int(plan.output.width)?)
                    .field("height", int(plan.output.height)?)
                    .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                    .build(),
            )
            .build()?;
        let convert = factory("videoconvert")?.create().build()?;

        let frames = Arc::new(Mutex::new(Some(frames)));
        let taken = Arc::new(AtomicU64::new(0));
        let dropped = Arc::new(AtomicU64::new(0));
        let played: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let first_frame = Arc::new(AtomicU64::new(0));
        let capturing = Arc::new(AtomicBool::new(capturing));
        let unchanged = Arc::new(AtomicU64::new(0));
        let gate = Gate {
            capturing: Arc::clone(&capturing),
            dropped: Arc::clone(&dropped),
            unchanged: Arc::clone(&unchanged),
            until,
            state: Mutex::default(),
        };
        Arc::new(gate).watch(&at_rate, &crop)?;
        let sink = gst_app::AppSink::builder()
            .caps(&gst::Caps::builder("video/x-raw").field("format", "RGBA").build())
            .sync(false)
            // Shallow, and never full: the callback below takes every sample the moment it
            // arrives and never waits, so this only absorbs a scheduling hiccup.
            .max_buffers(3)
            .callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(new_sample(
                        Arc::clone(&frames),
                        Arc::clone(&taken),
                        Arc::clone(&dropped),
                        Arc::clone(&played),
                        Arc::clone(&first_frame),
                        Arc::clone(&capturing),
                        spare,
                        plan.fps,
                    ))
                    .build(),
            )
            .build();

        let pipeline = gst::Pipeline::builder().name("octosnap-gif").build();
        let elements = [
            &src,
            &system_memory,
            &rate,
            &at_rate,
            &crop,
            &scale,
            &at_size,
            &convert,
            sink.upcast_ref::<gst::Element>(),
        ];
        pipeline.add_many(elements)?;
        gst::Element::link_many(elements)?;
        Ok(Self { pipeline, frames, taken, dropped, played, first_frame, capturing, unchanged })
    }

    /// Starts the graph. The first frame follows when the stream negotiates.
    pub fn play(&self) -> Result<(), GraphError> {
        if let Ok(mut slot) = self.played.lock() {
            *slot = Some(Instant::now());
        }
        self.pipeline.set_state(gst::State::Playing).map_err(|_| GraphError::Play)?;
        Ok(())
    }

    /// Turns the sink's frames on or off without touching the pipeline's state.
    ///
    /// An armed graph is already playing: the ScreenCast session is open, PipeWire has
    /// negotiated, `videorate` has its cadence and the sink is being handed frames --
    /// which it drops before it copies them. Flipping this is therefore the whole of
    /// "start recording", and costs one atomic store instead of the second and a half
    /// that building all of that takes (D70). The frame that arrives after it becomes
    /// frame zero at pts zero, so a discarded countdown leaves no trace in the GIF.
    pub fn set_capturing(&self, on: bool) {
        self.capturing.store(on, Ordering::Relaxed);
    }

    /// The graph's bus, for EOS and errors.
    pub fn bus(&self) -> Result<gst::Bus, GraphError> {
        self.pipeline.bus().ok_or(GraphError::Play)
    }

    /// Asks the graph to finish: every frame in flight reaches the sink, then EOS is posted
    /// on the bus. Without it the encoder never learns the recording is over.
    pub fn send_eos(&self) -> bool {
        self.pipeline.send_event(gst::event::Eos::new())
    }

    /// Frames the sink has handed on so far.
    #[must_use]
    pub fn frames_taken(&self) -> u64 {
        self.taken.load(Ordering::Relaxed)
    }

    /// Frames the sink dropped because the encoder was still busy with earlier ones --
    /// the difference between the rate asked for and the rate the encoder can keep.
    #[must_use]
    pub fn frames_dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Frames captured that showed what the one before did, and so never reached the sink.
    #[must_use]
    pub fn frames_unchanged(&self) -> u64 {
        self.unchanged.load(Ordering::Relaxed)
    }

    /// How long after `play` the first frame reached the sink, in milliseconds. Zero
    /// until one has: the compositor's negotiation, which is most of a slow start.
    #[must_use]
    pub fn first_frame_ms(&self) -> u64 {
        self.first_frame.load(Ordering::Relaxed)
    }

    /// Tears the graph down and closes the frame channel, which is what ends the encoder's
    /// collector thread. Idempotent.
    pub fn shutdown(&self) {
        if let Err(e) = self.pipeline.set_state(gst::State::Null) {
            tracing::warn!("the graph would not stop: {e}");
        }
        if let Ok(mut slot) = self.frames.lock() {
            slot.take();
        }
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// What `pipewiresrc` is held to: frames in system memory, and no more of them a second
/// than `max_framerate` where there is one.
///
/// One structure, with no plain one after it to fall back on. Mutter offers `max-framerate`
/// only up to the monitor's refresh and fails the stream over a number above it, but every
/// number asked here is two thirds of the refresh or less, read as the recording starts. A
/// second structure was measured to cost 0.2 to 0.4 s of CPU in negotiation, at every
/// start, and a range instead of a number is answered with one frame a second (D215).
pub(crate) fn source_caps(max_framerate: Option<(u32, u32)>) -> Result<gst::Caps, GraphError> {
    let caps = gst::Caps::builder("video/x-raw");
    Ok(match max_framerate {
        Some((numer, denom)) => {
            caps.field("max-framerate", gst::Fraction::new(int(numer)?, int(denom)?)).build()
        }
        None => caps.build(),
    })
}

/// The two pad probes around the crop: what goes on to be cropped, and what of that goes on to
/// be scaled, converted and copied. Both run on the one streaming thread, which also runs the
/// sink's callback, so what the sink did with a frame is known when the next one comes.
struct Gate {
    capturing: Arc<AtomicBool>,
    /// The frames the sink had no room for, as [`Graph::frames_dropped`] counts them.
    dropped: Arc<AtomicU64>,
    unchanged: Arc<AtomicU64>,
    until: Arc<AtomicU64>,
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    seen: Unchanged,
    /// Whether any frame has been let through: the first one is, armed or not, because it is
    /// what says the stream is ready ([`Graph::first_frame_ms`]).
    started: bool,
    /// The timestamp of the first frame captured.
    first_pts: Option<u64>,
    /// [`Gate::dropped`] as it was at the frame before.
    dropped: u64,
    /// [`Gate::dropped`] as it was when a captured frame last went into the crop, once one has.
    passed: Option<u64>,
}

impl Gate {
    /// Watches what `rate`, the filter after `videorate`, sends to `crop`, and what `crop` makes
    /// of it.
    fn watch(self: Arc<Self>, rate: &gst::Element, crop: &gst::Element) -> Result<(), GraphError> {
        let fillers = Arc::clone(&self);
        rate.static_pad("src")
            .ok_or(GraphError::MissingElement("capsfilter"))?
            .add_probe(gst::PadProbeType::BUFFER, move |_, info| fillers.filler(info));
        crop.static_pad("src")
            .ok_or(GraphError::MissingElement("videocrop"))?
            .add_probe(gst::PadProbeType::BUFFER, move |pad, info| self.probe(pad, info));
        Ok(())
    }

    /// Stops the copies `videorate` makes of a frame to fill its rate, once the frame has gone
    /// on itself.
    ///
    /// They come when the stream is late, and it is late when this thread is. Scaling a 4K
    /// screen to a GIF's width takes about one interval of 30 frames a second, so each copy
    /// that was scaled as well made the next frame later, which made more copies. Six seconds
    /// of a moving window kept 35 to 84 different pictures of 180 and could be a second and a
    /// half short, and keep 107 to 132 without them, at full length (D215). It is what the
    /// sink used to do by waiting (D103), one element further up.
    ///
    /// `videorate` marks them with the flag for a gap, and unmarks every other frame. This has
    /// to be read before the crop, which makes a new frame where it cuts anything off, without
    /// the flag. A `videorate` that marks nothing leaves them to [`Unchanged`], as before.
    ///
    /// One goes on all the same when the sink had no room for the frame it is a copy of: the
    /// reel never had that picture, and this is the next chance to give it.
    fn filler(&self, info: &gst::PadProbeInfo<'_>) -> gst::PadProbeReturn {
        let Some(buffer) = info.buffer() else { return gst::PadProbeReturn::Ok };
        let Ok(mut state) = self.state.lock() else { return gst::PadProbeReturn::Ok };
        if !self.capturing.load(Ordering::Relaxed) {
            // A copy of one of the countdown's frames is the recording's first picture.
            state.passed = None;
            return gst::PadProbeReturn::Ok;
        }
        let dropped = self.dropped.load(Ordering::Relaxed);
        if !buffer.flags().contains(gst::BufferFlags::GAP) || state.passed != Some(dropped) {
            state.passed = Some(dropped);
            return gst::PadProbeReturn::Ok;
        }
        self.saw(&mut state, buffer);
        self.unchanged.fetch_add(1, Ordering::Relaxed);
        gst::PadProbeReturn::Drop
    }

    /// Notes when a captured frame shows, which is how long the recording is so far.
    fn saw(&self, state: &mut GateState, buffer: &gst::BufferRef) {
        if let Some(now) = buffer.pts().map(gst::ClockTime::nseconds) {
            let first = *state.first_pts.get_or_insert(now);
            self.until.fetch_max(now.saturating_sub(first) / 1_000_000, Ordering::Relaxed);
        }
    }

    fn probe(&self, pad: &gst::Pad, info: &mut gst::PadProbeInfo<'_>) -> gst::PadProbeReturn {
        let Some(buffer) = info.buffer() else { return gst::PadProbeReturn::Ok };
        let Ok(mut state) = self.state.lock() else { return gst::PadProbeReturn::Ok };
        if !self.capturing.load(Ordering::Relaxed) {
            // Armed, not recording: nothing of the countdown is scaled or remembered.
            state.seen.forget();
            return if std::mem::replace(&mut state.started, true) {
                gst::PadProbeReturn::Drop
            } else {
                gst::PadProbeReturn::Ok
            };
        }
        state.started = true;
        self.saw(&mut state, buffer);
        let dropped = self.dropped.load(Ordering::Relaxed);
        if std::mem::replace(&mut state.dropped, dropped) != dropped {
            state.seen.forget();
        }
        let repeats = pad
            .current_caps()
            .and_then(|caps| gst_video::VideoInfo::from_caps(&caps).ok())
            .and_then(|video| {
                let frame =
                    gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &video).ok()?;
                let stride = usize::try_from(*frame.plane_stride().first()?).ok()?;
                let row = (frame.width() as usize).checked_mul(
                    usize::try_from(*frame.format_info().pixel_stride().first()?).ok()?,
                )?;
                Some(state.seen.repeats(frame.plane_data(0).ok()?, stride, row))
            })
            // A frame that cannot be read is the sink's to complain about.
            .unwrap_or(false);
        if repeats {
            self.unchanged.fetch_add(1, Ordering::Relaxed);
            gst::PadProbeReturn::Drop
        } else {
            gst::PadProbeReturn::Ok
        }
    }
}

/// Frames passed on, after a copy that the next frame proved stale, before another is taken.
const PASSED_AFTER_A_MISS: u8 = 3;

/// Whether a frame shows what the last one passed on did, told from a copy of that one.
///
/// A copy, rather than a hold on the buffer, which is the compositor's to fill again. It is a
/// millisecond for a whole monitor, so a screen that keeps changing is not copied every time:
/// after a copy that proved stale, a few frames go by before the next. A screen that comes to
/// rest is found out that many frames later, and costs nothing from then on.
#[derive(Default)]
struct Unchanged {
    /// The visible bytes of the last frame passed on, row after row, while [`Self::held`].
    rows: Vec<u8>,
    held: bool,
    wait: u8,
}

impl Unchanged {
    /// Nothing is known of what was passed on last: the next frame goes, and is copied.
    fn forget(&mut self) {
        self.held = false;
        self.wait = 0;
    }

    /// Whether the frame in `data`, its rows `stride` bytes apart and `row` bytes of each
    /// visible, repeats the last one this said no to. A frame it says no to is taken to be
    /// passed on.
    fn repeats(&mut self, data: &[u8], stride: usize, row: usize) -> bool {
        if row == 0 || stride < row {
            return false;
        }
        let rows = || data.chunks(stride).filter_map(move |line| line.get(..row));
        if self.held {
            if self.rows.len() == rows().count() * row
                && rows().zip(self.rows.chunks_exact(row)).all(|(now, then)| now == then)
            {
                return true;
            }
            self.held = false;
            self.wait = PASSED_AFTER_A_MISS;
        } else if self.wait > 0 {
            self.wait -= 1;
        } else {
            self.rows.clear();
            rows().for_each(|line| self.rows.extend_from_slice(line));
            self.held = true;
        }
        false
    }
}

/// The factory for `name`, or the message that says which plugin is missing.
pub(crate) fn factory(name: &'static str) -> Result<gst::ElementFactory, GraphError> {
    gst::ElementFactory::find(name).ok_or(GraphError::MissingElement(name))
}

pub(crate) fn int(value: u32) -> Result<i32, GraphError> {
    i32::try_from(value).map_err(|_| GraphError::Range(value))
}

/// The sink's callback, on the streaming thread: one copy per frame into an RGBA image,
/// then the channel -- or, when the encoder has no room, nowhere.
#[allow(clippy::too_many_arguments)]
fn new_sample(
    frames: Arc<Mutex<Option<SyncSender<Frame>>>>,
    taken: Arc<AtomicU64>,
    dropped: Arc<AtomicU64>,
    played: Arc<Mutex<Option<Instant>>>,
    first_frame: Arc<AtomicU64>,
    capturing: Arc<AtomicBool>,
    spare: Spare,
    fps: u32,
) -> impl FnMut(&gst_app::AppSink) -> Result<gst::FlowSuccess, gst::FlowError> + Send + 'static {
    let mut first_pts: Option<u64> = None;
    let mut index: usize = 0;
    let mut arrived = false;
    move |sink| {
        let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
        if !arrived {
            arrived = true;
            // The number that says whether a slow start is ours or the compositor's:
            // everything before this is setup, this is PipeWire negotiating and the first
            // buffer coming out of it. Stamped on the first frame to *arrive*, kept or
            // dropped, because that is when the stream is ready -- which for an armed
            // graph is during the countdown, where it costs nothing.
            let waited = played
                .lock()
                .ok()
                .and_then(|slot| *slot)
                .map_or(0, |at| u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX));
            first_frame.store(waited, Ordering::Relaxed);
            tracing::info!(first_frame_ms = waited, "the stream produced its first frame");
        }
        if !capturing.load(Ordering::Relaxed) {
            // Armed, not recording: this frame is the countdown's. Dropped before it is
            // copied, so the arming costs a negotiated stream and nothing else.
            return Ok(gst::FlowSuccess::Ok);
        }
        let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
        let caps = sample.caps().ok_or(gst::FlowError::NotNegotiated)?;
        let info =
            gst_video::VideoInfo::from_caps(caps).map_err(|_| gst::FlowError::NotNegotiated)?;
        let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
            .map_err(|_| gst::FlowError::Error)?;
        let image = rgba_image(&frame, spare.take()).ok_or(gst::FlowError::Error)?;

        // Seconds since the first frame, from the buffer's own clock; a buffer without one
        // is placed by its index, which `videorate` makes exact anyway.
        let pts = buffer.pts().map(gst::ClockTime::nseconds);
        let seconds = match (pts, first_pts) {
            (Some(now), Some(first)) => now.saturating_sub(first) as f64 / 1e9,
            (Some(now), None) => {
                first_pts = Some(now);
                0.0
            }
            (None, _) => index as f64 / f64::from(fps.max(1)),
        };

        // Offered, never waited on. This runs on the streaming thread, and a sink that
        // waits for the encoder stalls the source: `videorate` then fills each stalled
        // interval with copies of the last frame, which gives the encoder more to do,
        // which stalls the source for longer. On the target machine an unoptimised
        // encoder managed two frames a second against fifty asked for, the stream fell
        // further behind with every frame, Stop's EOS queued behind a burst of copies for
        // twenty seconds, and the recording was thrown away (2026-09-23, D103). A frame
        // the encoder has no room for is dropped here instead: the GIF holds the previous
        // one for longer, which is exactly what a lower frame rate looks like, and the
        // stream -- and Stop -- stay live. `index` counts only frames sent, because
        // gifski waits for every index it has not seen yet.
        let tx = frames.lock().ok().and_then(|slot| slot.as_ref().cloned());
        let Some(tx) = tx else {
            tracing::warn!("the encoder is gone; the graph stops");
            return Err(gst::FlowError::Error);
        };
        match tx.try_send(Frame { index, pts: seconds, image }) {
            Ok(()) => {}
            Err(TrySendError::Full(frame)) => {
                spare.give(frame.image);
                // Counted, and read by the [`Gate`] before the next frame: the reel never had
                // this picture, so the next frame of it must not be stopped as one it has.
                dropped.fetch_add(1, Ordering::Relaxed);
                return Ok(gst::FlowSuccess::Ok);
            }
            Err(TrySendError::Disconnected(_)) => {
                tracing::warn!("the encoder is gone; the graph stops");
                return Err(gst::FlowError::Error);
            }
        }
        if index == 0 {
            tracing::info!(
                width = info.width(),
                height = info.height(),
                "the first frame reached the sink"
            );
        }
        index += 1;
        taken.fetch_add(1, Ordering::Relaxed);
        Ok(gst::FlowSuccess::Ok)
    }
}

/// The frame's RGBA plane, row by row past the stride, as the image the encoder wants, in the
/// memory it is given.
fn rgba_image(
    frame: &gst_video::VideoFrameRef<&gst::BufferRef>,
    mut pixels: Vec<RGBA8>,
) -> Option<ImgVec<RGBA8>> {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    let stride = usize::try_from(*frame.plane_stride().first()?).ok()?;
    let data = frame.plane_data(0).ok()?;
    let row_bytes = width.checked_mul(4)?;
    pixels.reserve_exact(width.checked_mul(height)?);
    for y in 0..height {
        let row = data.get(y * stride..y * stride + row_bytes)?;
        pixels.extend(row.as_chunks::<4>().0.iter().map(|p| RGBA8::new(p[0], p[1], p[2], p[3])));
    }
    Some(ImgVec::new(pixels, width, height))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_copied_into_the_memory_of_one_that_is_done_with() {
        let spare = Spare::default();
        assert_eq!(spare.take().capacity(), 0, "nothing has been given yet");
        let shared = Arc::new(ImgVec::new(vec![RGBA8::new(1, 2, 3, 4); 64], 8, 8));
        spare.give_shared(Arc::clone(&shared));
        assert_eq!(spare.take().capacity(), 0, "somebody still reads this one");
        spare.give_shared(shared);
        for _ in 0..4 {
            spare.give(ImgVec::new(vec![RGBA8::new(0, 0, 0, 0); 64], 8, 8));
        }
        let taken: Vec<_> = std::iter::from_fn(|| Some(spare.take()).filter(|v| v.capacity() > 0))
            .take(9)
            .collect();
        assert_eq!(taken.len(), Spare::KEPT, "no more than go round");
        assert!(taken.iter().all(|pixels| pixels.is_empty() && pixels.capacity() >= 64));
    }

    /// Two rows of four visible bytes, six apart.
    fn frame(shade: u8, padding: u8) -> [u8; 12] {
        let (s, p) = (shade, padding);
        [s, s, s, s, p, p, s, s, s, s, p, p]
    }

    #[test]
    fn a_still_screen_passes_once_and_a_change_passes() {
        let mut seen = Unchanged::default();
        assert!(!seen.repeats(&frame(1, 0), 6, 4), "the first");
        assert!(seen.repeats(&frame(1, 0), 6, 4));
        assert!(seen.repeats(&frame(1, 9), 6, 4), "what is past the row is not looked at");
        assert!(!seen.repeats(&frame(2, 0), 6, 4), "a change");
        assert!(!seen.repeats(&frame(1, 0), 6, 4), "and back again is a change");
    }

    #[test]
    fn a_screen_that_comes_to_rest_is_found_out_a_few_frames_later() {
        let mut seen = Unchanged::default();
        assert!(!seen.repeats(&frame(1, 0), 6, 4));
        assert!(!seen.repeats(&frame(2, 0), 6, 4), "the copy proved stale");
        // The same picture from here on: passed while no copy is taken, then copied, then
        // stopped. Every one passed is the picture already passed, which the reel leaves out.
        let passed = (0..20).filter(|_| !seen.repeats(&frame(2, 0), 6, 4)).count();
        assert_eq!(passed, usize::from(PASSED_AFTER_A_MISS) + 1);
    }

    /// A screen that goes still sends nothing past the gate, and how long it was recorded is
    /// then the gate's alone to tell: without it, ten seconds that end on a still screen
    /// were a GIF as long as the last change.
    #[test]
    fn the_gate_tells_how_long_a_still_screen_was_recorded() {
        gst::init().expect("gstreamer");
        let until = Arc::new(AtomicU64::new(0));
        let unchanged = Arc::new(AtomicU64::new(0));
        let gate = Gate {
            capturing: Arc::new(AtomicBool::new(true)),
            dropped: Arc::default(),
            unchanged: Arc::clone(&unchanged),
            until: Arc::clone(&until),
            state: Mutex::default(),
        };
        // Thirty black frames, ten a second.
        let still = gst::parse::launch(
            "videotestsrc num-buffers=30 pattern=black \
             ! video/x-raw,format=BGRx,width=32,height=16,framerate=10/1 \
             ! identity name=crop ! fakesink",
        )
        .expect("a pipeline")
        .downcast::<gst::Pipeline>()
        .expect("a pipeline");
        still
            .by_name("crop")
            .and_then(|crop| crop.static_pad("src"))
            .expect("a pad")
            .add_probe(gst::PadProbeType::BUFFER, move |pad, info| gate.probe(pad, info));
        still.set_state(gst::State::Playing).expect("playing");
        let bus = still.bus().expect("a bus");
        let last = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(20),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        still.set_state(gst::State::Null).expect("stopped");
        assert_eq!(last.map(|message| message.type_()), Some(gst::MessageType::Eos));
        assert_eq!(unchanged.load(Ordering::Relaxed), 29, "all but the first are stopped");
        assert_eq!(until.load(Ordering::Relaxed), 2900, "and the last one's time is kept");
    }

    /// What the gate let past, as times in milliseconds, how many frames it stopped, and until
    /// when it saw the recording.
    struct Past {
        frames: Vec<u64>,
        stopped: u64,
        until: u64,
    }

    /// [`LATE`] through `videorate` to thirty a second, and through a crop that cuts something
    /// off, with the gate around it. The sink has no room for the frames that are `refused`,
    /// counted among those that reach it. `armed` is how many go by before the recording begins.
    fn through_the_gate(armed: u64, refused: &'static [usize]) -> Past {
        gst::init().expect("gstreamer");
        let pipeline = gst::parse::launch(&format!(
            "{LATE} ! videorate ! capsfilter name=rate caps=video/x-raw,framerate=30/1 \
             ! videocrop name=crop left=8 top=4 right=16 bottom=2 ! fakesink name=sink"
        ))
        .expect("a pipeline")
        .downcast::<gst::Pipeline>()
        .expect("a pipeline");
        let until = Arc::new(AtomicU64::new(0));
        let unchanged = Arc::new(AtomicU64::new(0));
        let dropped = Arc::new(AtomicU64::new(0));
        let capturing = Arc::new(AtomicBool::new(armed == 0));
        let gate = Arc::new(Gate {
            capturing: Arc::clone(&capturing),
            dropped: Arc::clone(&dropped),
            unchanged: Arc::clone(&unchanged),
            until: Arc::clone(&until),
            state: Mutex::default(),
        });
        let element = |name: &str| pipeline.by_name(name).expect("an element");
        let (rate, crop) = (element("rate"), element("crop"));
        // Before the gate's own probe, which is asked in the order they were added.
        let (begin, count) = (Arc::clone(&capturing), AtomicU64::new(0));
        rate.static_pad("src").expect("a pad").add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            if count.fetch_add(1, Ordering::Relaxed) == armed {
                begin.store(true, Ordering::Relaxed);
            }
            gst::PadProbeReturn::Ok
        });
        gate.watch(&rate, &crop).expect("the probes");
        let frames = Arc::new(Mutex::new(Vec::new()));
        let past = Arc::clone(&frames);
        element("sink").static_pad("sink").expect("a pad").add_probe(
            gst::PadProbeType::BUFFER,
            move |_, info| {
                let pts = info.buffer().and_then(|buffer| buffer.pts()).expect("a time");
                if capturing.load(Ordering::Relaxed) {
                    let mut past = past.lock().expect("the frames");
                    if refused.contains(&past.len()) {
                        dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    past.push(pts.mseconds());
                }
                gst::PadProbeReturn::Ok
            },
        );
        pipeline.set_state(gst::State::Playing).expect("playing");
        let last = pipeline.bus().expect("a bus").timed_pop_filtered(
            gst::ClockTime::from_seconds(20),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        pipeline.set_state(gst::State::Null).expect("stopped");
        assert_eq!(last.map(|message| message.type_()), Some(gst::MessageType::Eos));
        let frames = std::mem::take(&mut *frames.lock().expect("the frames"));
        Past {
            frames,
            stopped: unchanged.load(Ordering::Relaxed),
            until: until.load(Ordering::Relaxed),
        }
    }

    /// Twelve different pictures at six a second, so that `videorate` makes five of each.
    const LATE: &str = "videotestsrc num-buffers=12 pattern=ball \
                        ! video/x-raw,format=BGRx,width=320,height=240,framerate=6/1";

    #[test]
    fn what_videorate_adds_to_a_late_stream_stops_before_the_crop() {
        let Past { frames, stopped, until } = through_the_gate(0, &[]);
        // As the stream ends `videorate` lets the last picture go twice without a mark, and the
        // reel is what leaves the second out.
        assert!((12..=13).contains(&frames.len()), "each picture once: {frames:?}");
        assert!(
            frames[1..12].windows(2).all(|two| (166..=167).contains(&(two[1] - two[0]))),
            "as far apart as they were: {frames:?}"
        );
        assert!(stopped >= 44, "{stopped}");
        let all = frames.len() as u64 + stopped;
        assert_eq!(until, (all - 1) * 1000 / 30, "their time is in the recording's");
    }

    #[test]
    fn a_copy_of_a_frame_the_sink_refused_goes_on() {
        // The third picture, and the first copy of it.
        let Past { frames, .. } = through_the_gate(0, &[2, 3]);
        assert!((14..=15).contains(&frames.len()), "{frames:?}");
        assert!(frames[2..5].windows(2).all(|two| two[1] - two[0] <= 34), "at once: {frames:?}");
        assert!(frames[5] - frames[4] > 34, "and no copy once it was taken: {frames:?}");
    }

    #[test]
    fn a_copy_of_a_frame_from_the_countdown_is_the_first_of_the_recording() {
        // The eighth frame is a copy of the second picture.
        let Past { frames, until, .. } = through_the_gate(7, &[]);
        assert_eq!(frames[0], 233, "{frames:?}");
        assert!(
            (11..=12).contains(&frames.len()),
            "that picture, and the ten after it: {frames:?}"
        );
        assert!(until >= frames[10] - frames[0]);
    }

    /// A frame is only ever stopped when it is the last one passed, whatever came between.
    #[test]
    fn nothing_but_the_last_frame_passed_is_stopped() {
        let mut seen = Unchanged::default();
        let mut last = None;
        for i in 0..400u32 {
            // Runs of one to seven frames of a picture, the picture one of five.
            let shade = u8::try_from((i * i / 7 + i / 3) % 5).unwrap_or(0);
            if seen.repeats(&frame(shade, 0), 6, 4) {
                assert_eq!(Some(shade), last, "frame {i} was stopped");
            } else {
                last = Some(shade);
            }
        }
    }

    #[test]
    fn a_frame_the_reel_never_had_is_offered_again() {
        let mut seen = Unchanged::default();
        assert!(!seen.repeats(&frame(1, 0), 6, 4));
        seen.forget();
        assert!(!seen.repeats(&frame(1, 0), 6, 4));
        assert!(seen.repeats(&frame(1, 0), 6, 4));
        // Another size is another picture.
        assert!(!seen.repeats(&frame(1, 0)[..6], 6, 4));
    }
}
