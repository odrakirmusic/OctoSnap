// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/07` §4.1's `thumb_path`: a small PNG of a filed capture, made off the main thread.
//!
//! The strip shows a row of these; the card shows the capture itself. Decoding a 5K
//! capture to draw it in a tile would cost the frame that `spec/10` §7 budgets for the
//! whole strip, and would cost it again on every open, so the thumbnail is made once, when
//! the capture is filed, on a worker. A box filter, because a thumbnail's job is to be
//! recognisable and a box over exact source boxes has no ringing and no seam.
//!
//! It is the tile's own picture (D109): the part of the capture a tile shows
//! (`core::history::tile_crop`), at twice the tile's size. A thumbnail of the shape before
//! -- the whole capture inside 256 px -- is made again the first time the strip asks for
//! it, so an existing history catches up by being looked at.

use std::path::{Path, PathBuf};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use octosnap_core::history::{tile_crop, tile_thumb_size};
use tracing::{debug, warn};

/// A capture as something GTK can draw: a PNG as it is, a GIF as its first frame.
///
/// Not `gtk::Picture::for_filename` for a GIF. GTK reads PNG, JPEG and TIFF itself, and a
/// picture made from a GIF's *file* came up as a blank 200 x 200 placeholder in the nested
/// session of 2026-09-23 -- a recording's card showed its black background where the
/// recording should have been, while `gdk::Texture` read the same file correctly. The
/// frame is composed by `gif_edit`, which reads gifski's frames exactly (see below).
pub fn texture_of(path: &Path) -> Option<gdk::Texture> {
    if octosnap_core::history::is_gif(path) {
        let (rgba, width, height) = match first_gif_frame(path) {
            Ok(frame) => frame,
            Err(e) => {
                warn!("could not read the GIF's first frame: {e}");
                return None;
            }
        };
        return memory_texture(rgba, width, height);
    }
    match gdk::Texture::from_filename(path) {
        Ok(texture) => Some(texture),
        Err(e) => {
            warn!(path = %path.display(), "could not load the capture: {e}");
            None
        }
    }
}

/// The card's picture of a capture (D200): read on a worker, and brought down to what
/// covers `target` pixels, the card at the highest scale it is drawn at.
///
/// [`texture_of`] read the whole capture on the main loop while the card was built: about
/// 69 ms for a 3420x2214 PNG (`encode.rs`), against `spec/10` §7's 4 ms for anything on the
/// UI thread, and then a full-size texture held for a picture the size of a thumbnail. Here
/// the card's window is made and placed while this runs. `None` when the file cannot be
/// read, and the card keeps an empty picture, as [`picture_of`] would have given it.
///
/// The worker starts when this is called, not when the answer is first awaited: the card
/// asks before it builds its window, and the window takes about as long as the read.
pub fn card_texture(
    path: PathBuf,
    target: (usize, usize),
) -> impl std::future::Future<Output = Option<gdk::Texture>> + 'static {
    let read = gio::spawn_blocking(move || {
        let started = std::time::Instant::now();
        let whole = |width, height| Cut {
            from: (0, 0),
            size: (width, height),
            to: cover_size((width, height), target),
        };
        let small = match cut_down(&path, whole) {
            Ok(small) => small,
            Err(e) if octosnap_core::history::is_gif(&path) => {
                warn!("could not read the GIF's first frame: {e}");
                return None;
            }
            // Not a PNG after all, an imported JPEG say: GTK's own loaders, at full size.
            Err(_) => {
                return gdk::Texture::from_filename(&path)
                    .inspect_err(
                        |e| warn!(path = %path.display(), "could not load the capture: {e}"),
                    )
                    .ok();
            }
        };
        let Small { rgba, width, height, of } = small;
        debug!(
            ms = started.elapsed().as_millis(),
            width = of.0,
            height = of.1,
            to_w = width,
            to_h = height,
            "card picture made"
        );
        memory_texture(rgba, width, height)
    });
    async move { read.await.ok().flatten() }
}

/// A capture at its own size, for a pin, read on a worker: [`texture_of`] as it is, so the
/// pixels are GTK's own, without the main loop waiting for them. On the loop that read was
/// about 70 ms for a 1920x1200 capture (D200), for every pin, with every card and pin
/// frozen while it ran. The worker starts when this is called (D216).
pub fn full_texture(
    path: PathBuf,
) -> impl std::future::Future<Output = Option<gdk::Texture>> + 'static {
    let read = gio::spawn_blocking(move || texture_of(&path));
    async move { read.await.ok().flatten() }
}

/// Straight 8-bit RGBA as a texture GTK can draw.
fn memory_texture(rgba: Vec<u8>, width: usize, height: usize) -> Option<gdk::Texture> {
    let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height)) else {
        return None;
    };
    let bytes = glib::Bytes::from_owned(rgba);
    let format = gdk::MemoryFormat::R8g8b8a8;
    Some(gdk::MemoryTexture::new(w, h, format, &bytes, width * 4).upcast())
}

/// The size a picture of `size` comes down to and still covers `target`, its shape kept:
/// what a `ContentFit::Cover` picture of `target` needs, and no more. Never larger than it
/// was, since GTK scales a picture up as well as a worker could.
fn cover_size(size: (usize, usize), target: (usize, usize)) -> (usize, usize) {
    let ((width, height), (target_w, target_h)) = (size, target);
    if width == 0 || height == 0 || target_w == 0 || target_h == 0 {
        return size;
    }
    // Whichever side has further to come down to its target is the one that decides:
    // the larger ratio leaves both sides at least as long as the target's.
    #[allow(clippy::cast_precision_loss)]
    let ratio = (target_w as f64 / width as f64).max(target_h as f64 / height as f64);
    if ratio >= 1.0 {
        return size;
    }
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scaled = |n: usize| ((n as f64 * ratio).ceil() as usize).clamp(1, n);
    (scaled(width), scaled(height))
}

/// A picture of a capture, by [`texture_of`]: empty rather than absent when it cannot be
/// read, so the widget tree around it is the same either way.
pub fn picture_of(path: &Path) -> gtk::Picture {
    match texture_of(path) {
        Some(texture) => gtk::Picture::for_paintable(&texture),
        None => gtk::Picture::new(),
    }
}

/// Writes `target` from `source` on a worker thread and logs how it went.
///
/// The logging happens on the worker itself, not through a `spawn_future_local` back on the
/// main loop: the result is only a log line, so there is nothing to bring home, and a
/// fire-and-forget local future would need the caller's thread to own a `MainContext` --
/// which a libtest thread calling `History::file` does not, so it panicked there under
/// parallelism. `gio::spawn_blocking` runs the closure whether or not its handle is awaited.
pub fn spawn(source: PathBuf, target: PathBuf) {
    gio::spawn_blocking(move || {
        let started = std::time::Instant::now();
        match write(&source, &target) {
            Ok(()) => debug!(ms = started.elapsed().as_millis(), "history thumbnail written"),
            Err(e) => warn!("could not write a history thumbnail: {e}"),
        }
    });
}

/// Decodes the capture -- a PNG, or a GIF's first frame -- cuts out what a tile shows,
/// brings it down to the tile thumbnail's size and encodes it as a PNG.
fn write(source: &Path, target: &Path) -> Result<(), String> {
    let tile = |width, height| {
        let w = u32::try_from(width).unwrap_or(u32::MAX);
        let h = u32::try_from(height).unwrap_or(u32::MAX);
        let (x, y, crop_w, crop_h) = tile_crop(w, h);
        let (thumb_w, thumb_h) = tile_thumb_size(w, h);
        Cut {
            from: (x as usize, y as usize),
            size: (crop_w as usize, crop_h as usize),
            to: (thumb_w as usize, thumb_h as usize),
        }
    };
    let small = cut_down(source, tile)?;
    // A thumbnail cut short still has its header, which is all `is_tile_thumb` reads: it
    // would be taken for a good one at every open after.
    encode(target, &small.rgba, small.width, small.height).inspect_err(|_| {
        if target.is_file() {
            let _ = std::fs::remove_file(target);
        }
    })
}

/// What of a capture to read: the `size` rectangle at `from`, brought down to `to`.
#[derive(Debug, Clone, Copy)]
struct Cut {
    from: (usize, usize),
    size: (usize, usize),
    to: (usize, usize),
}

/// A part of a capture at a small size: straight RGBA, `width * height * 4` bytes of it,
/// made from a capture `of` this many pixels.
struct Small {
    rgba: Vec<u8>,
    width: usize,
    height: usize,
    of: (usize, usize),
}

/// The part of the capture at `source` that `cut` names, given the capture's size,
/// box-filtered as it is decoded (D216).
///
/// A PNG is read a row at a time and each row is folded into the sums of the output row it
/// belongs to, so what is held is one row of the capture and the small picture, not the
/// capture: for a card, about 9 MB less for a 1920x1200 capture and 57 MB less for a 5K
/// one. Nothing is decoded past the last row the cut needs. An interlaced PNG has no rows in order and is
/// decoded whole, as a GIF's first frame is composed whole.
fn cut_down(source: &Path, cut: impl Fn(usize, usize) -> Cut) -> Result<Small, String> {
    if octosnap_core::history::is_gif(source) {
        let (rgba, width, height) = first_gif_frame(source)?;
        return Ok(cut_from(&rgba, width, height, cut(width, height)));
    }
    let failed = |e: &dyn std::fmt::Display| format!("{}: {e}", source.display());
    let mut reader = open_png(source)?;
    let (width, height) = {
        let info = reader.info();
        (usize::try_from(info.width).unwrap_or(0), usize::try_from(info.height).unwrap_or(0))
    };
    if reader.info().interlaced {
        let (rgba, width, height) = decode_png(source)?;
        return Ok(cut_from(&rgba, width, height, cut(width, height)));
    }
    if width == 0 || height == 0 {
        return Err(format!("{}: an empty image", source.display()));
    }
    let cut = cut(width, height);
    let channels = channels(reader.output_color_type().0)
        .ok_or_else(|| format!("{}: still indexed after expansion", source.display()))?;
    let mut shrink = Shrink::new(cut.size, cut.to);
    let ((x, y), (w, h)) = (cut.from, cut.size);
    // A row of the cut as RGBA, when the file's own rows are not.
    let mut widened = Vec::new();
    for row in 0..y + h {
        if shrink.full() {
            break;
        }
        let Some(line) = reader.next_row().map_err(|e| failed(&e))? else { break };
        if row < y {
            continue;
        }
        let Some(samples) = line.data().get(x * channels..(x + w) * channels) else {
            return Err(format!("{}: a short row", source.display()));
        };
        if channels == 4 {
            shrink.push(samples);
        } else {
            widened.clear();
            widen(samples, channels, &mut widened);
            shrink.push(&widened);
        }
    }
    let (to_w, to_h) = cut.to;
    Ok(Small { rgba: shrink.finish(), width: to_w, height: to_h, of: (width, height) })
}

/// [`cut_down`] of a picture already decoded.
fn cut_from(rgba: &[u8], width: usize, height: usize, cut: Cut) -> Small {
    let ((x, y), (w, h), (to_w, to_h)) = (cut.from, cut.size, cut.to);
    let mut shrink = Shrink::new(cut.size, cut.to);
    for row in y..(y + h).min(height) {
        let start = (row * width + x) * 4;
        let Some(line) = rgba.get(start..start + w * 4) else { break };
        shrink.push(line);
    }
    Small { rgba: shrink.finish(), width: to_w, height: to_h, of: (width, height) }
}

/// A box filter fed one source row at a time: every target pixel is the mean of the source
/// box it covers.
struct Shrink {
    /// Source rows, and target rows.
    height: usize,
    to_h: usize,
    /// The source columns under each target column.
    columns: Vec<(usize, usize)>,
    /// The next source row, and the target row being summed.
    y: usize,
    ty: usize,
    /// The sum of each channel of each target pixel of row `ty`, over the rows so far.
    sums: Vec<u64>,
    out: Vec<u8>,
}

impl Shrink {
    fn new((width, height): (usize, usize), (to_w, to_h): (usize, usize)) -> Self {
        let columns = (0..to_w).map(|tx| span(tx, width, to_w)).collect();
        Self {
            height,
            to_h,
            columns,
            y: 0,
            ty: 0,
            sums: vec![0; to_w * 4],
            out: Vec::with_capacity(to_w * to_h * 4),
        }
    }

    /// Whether every target row is made, and no further source row is wanted.
    const fn full(&self) -> bool {
        self.ty == self.to_h
    }

    /// Takes the next source row, `width * 4` bytes of RGBA.
    fn push(&mut self, row: &[u8]) {
        let y = self.y;
        self.y += 1;
        // A loop, because a picture that grows has one source row under several of its own.
        while self.ty < self.to_h {
            let (y0, y1) = span(self.ty, self.height, self.to_h);
            if y < y0 {
                return;
            }
            for (&(x0, x1), sums) in self.columns.iter().zip(self.sums.as_chunks_mut::<4>().0) {
                for pixel in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                    for (total, &sample) in sums.iter_mut().zip(pixel) {
                        *total += u64::from(sample);
                    }
                }
            }
            if y + 1 < y1 {
                return;
            }
            for (&(x0, x1), sums) in self.columns.iter().zip(self.sums.as_chunks_mut::<4>().0) {
                let count = ((y1 - y0) * (x1 - x0)) as u64;
                for total in sums {
                    let mean = (*total + count / 2) / count;
                    self.out.push(u8::try_from(mean).unwrap_or(255));
                    *total = 0;
                }
            }
            self.ty += 1;
        }
    }

    /// The small picture; rows no source row reached are left see-through black.
    fn finish(mut self) -> Vec<u8> {
        self.out.resize(self.columns.len() * self.to_h * 4, 0);
        self.out
    }
}

/// The source pixels under target pixel `t`, of `from` pixels brought to `to`: never none.
fn span(t: usize, from: usize, to: usize) -> (usize, usize) {
    let start = t * from / to;
    (start, ((t + 1) * from / to).max(start + 1).min(from))
}

/// The strip's picture of a filed capture, read on a worker (D109).
///
/// The thumbnail when one of the tile's shape is on disk, which is nearly always; made
/// from the capture -- and written, so the next open finds it -- when it is missing or of
/// the shape before. `size` is the capture's own, which says what shape to expect.
/// `None` when neither file can be read, and the tile keeps its kind's placeholder.
pub async fn tile_texture(
    thumb: PathBuf,
    source: PathBuf,
    size: (u32, u32),
) -> Option<gdk::Texture> {
    let loaded = gio::spawn_blocking(move || {
        let started = std::time::Instant::now();
        if !is_tile_thumb(&thumb, size) {
            if let Err(e) = write(&source, &thumb) {
                warn!("could not make a tile thumbnail: {e}");
                return None;
            }
            debug!(ms = started.elapsed().as_millis(), "tile thumbnail made");
        }
        gdk::Texture::from_filename(&thumb)
            .inspect_err(|e| warn!(path = %thumb.display(), "could not read the thumbnail: {e}"))
            .ok()
    })
    .await;
    loaded.ok().flatten()
}

/// Whether `path` is a thumbnail of the tile's shape for a capture of `size`: its header
/// read, not its pixels. Within two pixels either way, because the capture's recorded size
/// and its file's can round differently, and a thumbnail that could never match would be
/// made again on every open.
fn is_tile_thumb(path: &Path, size: (u32, u32)) -> bool {
    let Ok(file) = std::fs::File::open(path) else { return false };
    let Ok(reader) = png::Decoder::new(std::io::BufReader::new(file)).read_info() else {
        return false;
    };
    let (want_w, want_h) = tile_thumb_size(size.0, size.1);
    let info = reader.info();
    info.width.abs_diff(want_w) <= 2 && info.height.abs_diff(want_h) <= 2
}

/// The file a recording's first frame is kept in: a PNG of the whole frame, and the pixels
/// [`texture_of`] shows for that capture, so that what wants a PNG of them -- a drag -- can
/// hand over its bytes without decoding it. `None` for a still, and for a GIF with no reel
/// (D216).
pub fn first_frame_file(path: &Path) -> Option<PathBuf> {
    if !octosnap_core::history::is_gif(path) {
        return None;
    }
    let reel = octosnap_media::reel::Reel::open(&octosnap_media::reel::beside(path)).ok()?;
    reel.file(0).map(Path::to_path_buf)
}

/// A GIF's first frame composed, the picture its card shows (M5's recordings). Through
/// `gif_edit` rather than gdk-pixbuf, for the same reason the GIF editor is: gifski's
/// frames are differences with disposal, and only that reader composes them exactly. A
/// recording with a reel shows its reel's first frame, whether or not its GIF has been
/// written yet (D113).
fn first_gif_frame(source: &Path) -> Result<(Vec<u8>, usize, usize), String> {
    let source = octosnap_media::reel::source_of(source);
    let mut frames = octosnap_media::gif_edit::Frames::open(&source).map_err(|e| e.to_string())?;
    frames
        .next_frame()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{}: a GIF with no frames", source.display()))?;
    let (width, height) = (frames.width() as usize, frames.height() as usize);
    Ok((frames.bytes().to_vec(), width, height))
}

/// A PNG as straight 8-bit RGBA, whatever it was. A save in another format starts here
/// too (`encode`, D164).
pub(crate) fn decode_png(source: &Path) -> Result<(Vec<u8>, usize, usize), String> {
    let mut reader = open_png(source)?;
    let (width, height) = {
        let info = reader.info();
        (usize::try_from(info.width).unwrap_or(0), usize::try_from(info.height).unwrap_or(0))
    };
    if width == 0 || height == 0 {
        return Err(format!("{}: an empty image", source.display()));
    }
    // An upper bound -- four channels of eight bits -- rather than the decoder's own
    // number, so the buffer is right whatever the image turns out to be.
    let mut buffer = vec![0u8; width.saturating_mul(height).saturating_mul(4)];
    let frame = reader.next_frame(&mut buffer).map_err(|e| format!("{}: {e}", source.display()))?;
    let channels = channels(frame.color_type)
        .ok_or_else(|| format!("{}: still indexed after expansion", source.display()))?;
    if channels == 4 {
        // Straight RGBA already, as every screen capture is: the decoder's buffer as it is,
        // not a copy of it, which was 2 to 4 ms of a whole screen's read (D200).
        buffer.truncate(frame.buffer_size());
        return Ok((buffer, width, height));
    }
    Ok((to_rgba(&buffer[..frame.buffer_size()], width, height, channels), width, height))
}

/// A PNG opened and its header read, set to give 8-bit samples of one to four channels,
/// whatever it was.
fn open_png(source: &Path) -> Result<png::Reader<std::io::BufReader<std::fs::File>>, String> {
    let file = std::fs::File::open(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    decoder.read_info().map_err(|e| format!("{}: {e}", source.display()))
}

/// The samples in a pixel, or `None` for a palette's index, which the expansion leaves none of.
const fn channels(color: png::ColorType) -> Option<usize> {
    match color {
        png::ColorType::Rgba => Some(4),
        png::ColorType::Rgb => Some(3),
        png::ColorType::GrayscaleAlpha => Some(2),
        png::ColorType::Grayscale => Some(1),
        png::ColorType::Indexed => None,
    }
}

/// Straight RGBA from whatever channel count the decoder produced.
fn to_rgba(samples: &[u8], width: usize, height: usize, channels: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(width * height * 4);
    widen(&samples[..samples.len().min(width * height * channels)], channels, &mut out);
    out
}

/// Appends `samples`, pixels of `channels` samples each, to `out` as straight RGBA.
fn widen(samples: &[u8], channels: usize, out: &mut Vec<u8>) {
    for pixel in samples.chunks_exact(channels) {
        match channels {
            4 => out.extend_from_slice(pixel),
            3 => {
                out.extend_from_slice(pixel);
                out.push(255);
            }
            2 => out.extend_from_slice(&[pixel[0], pixel[0], pixel[0], pixel[1]]),
            _ => out.extend_from_slice(&[pixel[0], pixel[0], pixel[0], 255]),
        }
    }
}

fn encode(target: &Path, rgba: &[u8], width: usize, height: usize) -> Result<(), String> {
    let file = std::fs::File::create(target).map_err(|e| format!("{}: {e}", target.display()))?;
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(file),
        u32::try_from(width).unwrap_or(u32::MAX),
        u32::try_from(height).unwrap_or(u32::MAX),
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|e| format!("{}: {e}", target.display()))?;
    // Finished, so that a full disk is an error: dropped, the writer and its buffer write
    // what is left and say nothing when that fails (D223).
    writer
        .write_image_data(rgba)
        .and_then(|()| writer.finish())
        .map_err(|e| format!("{}: {e}", target.display()))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    /// The whole-picture box filter `cut_down` replaced, as the measure of its bytes.
    fn downscale(rgba: &[u8], width: usize, height: usize, to_w: usize, to_h: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(to_w * to_h * 4);
        for ty in 0..to_h {
            let (y0, y1) = span(ty, height, to_h);
            for tx in 0..to_w {
                let (x0, x1) = span(tx, width, to_w);
                let mut sum = [0u64; 4];
                for y in y0..y1 {
                    for x in x0..x1 {
                        for (channel, total) in sum.iter_mut().enumerate() {
                            *total += u64::from(rgba[(y * width + x) * 4 + channel]);
                        }
                    }
                }
                let count = ((y1 - y0) * (x1 - x0)) as u64;
                for total in sum {
                    out.push(u8::try_from((total + count / 2) / count).unwrap_or(255));
                }
            }
        }
        out
    }

    fn crop(rgba: &[u8], width: usize, at: (usize, usize), size: (usize, usize)) -> Vec<u8> {
        let ((x, y), (w, h)) = (at, size);
        (y..y + h).flat_map(|row| &rgba[(row * width + x) * 4..][..w * 4]).copied().collect()
    }

    /// A PNG of `width` x `height` in the colour type and depth given, every sample a
    /// different function of where it is, so a row or a column out of place shows.
    fn write_as(
        path: &Path,
        (width, height): (u32, u32),
        color: png::ColorType,
        depth: png::BitDepth,
    ) {
        let samples = color.samples() * (depth as usize / 8);
        let data: Vec<u8> = (0..width as usize * height as usize * samples)
            .map(|n| (n * 7 + n / 13 + n / 251) as u8)
            .collect();
        let file = std::fs::File::create(path).expect("create");
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        if color == png::ColorType::Indexed {
            encoder.set_palette((0..=255u8).flat_map(|i| [i, 255 - i, i / 2]).collect::<Vec<_>>());
            encoder.set_trns((0..=255u8).collect::<Vec<_>>());
        }
        let mut writer = encoder.write_header().expect("header");
        writer.write_image_data(&data).expect("data");
    }

    /// The bytes a drag of a recording hands over are the picture its card shows: the
    /// first frame's file, which holds the pixels the decoded first frame does.
    #[test]
    fn a_recordings_first_frame_file_holds_the_pixels_its_card_shows() {
        let temp = tempfile::tempdir().expect("tempdir");
        let gif = temp.path().join("01A.gif");
        assert_eq!(first_frame_file(&gif), None, "no frames and no file");
        crate::recording::render::tests::write_reel(&octosnap_media::reel::beside(&gif), 3);
        let file = first_frame_file(&gif).expect("a frame on disk");
        let shown = first_gif_frame(&gif).expect("decoded");
        assert_eq!(decode_png(&file).expect("a PNG"), shown);
        // A still beside frames of the same name is not one.
        assert_eq!(first_frame_file(&temp.path().join("01A.png")), None);
    }

    /// Read a row at a time, a cut of a PNG is the bytes that decoding it whole, cropping
    /// and filtering gives, for every colour type and at every ratio -- larger included.
    #[test]
    fn a_cut_read_by_rows_is_the_cut_of_the_whole_picture() {
        use png::{BitDepth, ColorType};
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source.png");
        let kinds = [
            (ColorType::Rgba, BitDepth::Eight),
            (ColorType::Rgb, BitDepth::Eight),
            (ColorType::Grayscale, BitDepth::Eight),
            (ColorType::GrayscaleAlpha, BitDepth::Eight),
            (ColorType::Indexed, BitDepth::Eight),
            (ColorType::Rgba, BitDepth::Sixteen),
            (ColorType::Rgb, BitDepth::Sixteen),
        ];
        let cuts = [
            ((0, 0), (61, 47), (61, 47)),
            ((0, 0), (61, 47), (13, 9)),
            ((0, 0), (61, 47), (60, 46)),
            ((5, 3), (41, 29), (16, 10)),
            ((11, 0), (7, 47), (7, 5)),
            ((2, 40), (9, 7), (4, 3)),
            ((0, 0), (61, 47), (1, 1)),
            ((3, 3), (5, 4), (12, 11)),
        ];
        for (color, depth) in kinds {
            write_as(&source, (61, 47), color, depth);
            let (whole, width, height) = decode_png(&source).expect("whole");
            for (from, size, to) in cuts {
                let small = cut_down(&source, |_, _| Cut { from, size, to }).expect("read by rows");
                let cropped = crop(&whole, width, from, size);
                let expected = downscale(&cropped, size.0, size.1, to.0, to.1);
                assert_eq!(small.rgba, expected, "{color:?} {depth:?} {from:?} {size:?} {to:?}");
                assert_eq!((small.width, small.height, small.of), (to.0, to.1, (width, height)));
                // And from a picture already decoded, as a GIF's frame is.
                let cut = cut_from(&whole, width, height, Cut { from, size, to });
                assert_eq!(cut.rgba, expected);
            }
        }
    }

    /// An interlaced PNG has no rows in order; it is decoded whole and cut the same.
    #[test]
    fn an_interlaced_png_is_cut_too() {
        // 2 x 2 RGB, interlaced (Adam7): red, green / blue, white.
        const INTERLACED: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAGK06rlAAAAD0lEQVR4nGP4zwAEEAIIACDuBfv1K+nKAAAAAElFTkSuQmCC";
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("interlaced.png");
        std::fs::write(&source, gtk::glib::base64_decode(INTERLACED)).expect("write");
        assert!(open_png(&source).expect("open").info().interlaced);
        let cut = |w, h| Cut { from: (0, 0), size: (w, h), to: (1, 1) };
        assert_eq!(cut_down(&source, cut).expect("cut").rgba, vec![128, 128, 128, 255]);
    }

    /// Nothing past the last row a cut needs is decoded: a tall capture's tile is its top.
    #[test]
    fn rows_below_a_cut_are_never_read() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("cut-off.png");
        write_as(&source, (64, 4000), png::ColorType::Rgba, png::BitDepth::Eight);
        let whole = std::fs::read(&source).expect("read");
        std::fs::write(&source, &whole[..whole.len() / 2]).expect("truncate");
        assert!(decode_png(&source).is_err(), "the file is cut off");
        let top = |_, _| Cut { from: (0, 0), size: (64, 40), to: (8, 5) };
        assert!(cut_down(&source, top).is_ok());
    }

    #[test]
    fn a_cut_takes_the_rectangle_it_names() {
        // A 3 x 2 picture whose pixels are numbered 0..6 in the red channel.
        let rgba: Vec<u8> = (0..6).flat_map(|n| [n, 0, 0, 255]).collect();
        let red = |ns: &[u8]| -> Vec<u8> { ns.iter().flat_map(|&n| [n, 0, 0, 255]).collect() };
        let cut = |from, size| cut_from(&rgba, 3, 2, Cut { from, size, to: size }).rgba;
        assert_eq!(cut((1, 0), (2, 2)), red(&[1, 2, 4, 5]));
        assert_eq!(cut((0, 1), (3, 1)), red(&[3, 4, 5]));
        // A rectangle past the edge is padded rather than panicking.
        assert_eq!(cut((0, 2), (1, 1)), vec![0, 0, 0, 0]);
    }

    /// The picture a tile of a tall capture shows is its top, at the thumbnail's size.
    #[test]
    fn a_tall_capture_makes_a_tile_thumbnail_of_its_top() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (source, target) = (temp.path().join("tall.png"), temp.path().join("thumb.png"));
        // 800 x 2000: the top 500 rows white, the rest black.
        let rgba: Vec<u8> = (0..2000usize)
            .flat_map(|row| {
                let v = if row < 500 { 255 } else { 0 };
                std::iter::repeat_n([v, v, v, 255], 800).flatten()
            })
            .collect();
        encode(&source, &rgba, 800, 2000).expect("source written");
        write(&source, &target).expect("thumbnail written");
        let (thumb, w, h) = decode_png(&target).expect("thumbnail read");
        assert_eq!((w, h), (416, 260));
        assert!(is_tile_thumb(&target, (800, 2000)));
        assert!(!is_tile_thumb(&target, (300, 300)), "a thumbnail of another size is remade");
        // A thumbnail of the shape before -- a 16:10 screen fitted inside 256 px -- is too.
        let old = temp.path().join("old.png");
        encode(&old, &vec![0; 256 * 160 * 4], 256, 160).expect("old thumbnail written");
        assert!(!is_tile_thumb(&old, (1920, 1200)), "a thumbnail from before D109 is remade");
        // The crop is the top 500 rows: all white.
        let white = thumb.as_chunks::<4>().0.iter().all(|px| px[0] == 255);
        assert!(white, "the top of the page, not its middle");
    }

    #[test]
    fn a_thumbnail_that_does_not_fit_on_the_disk_is_an_error() {
        let written = encode(Path::new("/dev/full"), &[7; 16], 2, 2);
        assert!(written.is_err(), "{written:?}");
    }

    #[test]
    fn a_box_filter_averages_the_source_box() {
        // 2 x 2 down to 1 x 1: the mean of four pixels, channel by channel.
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];
        let shrunk = |to| cut_from(&rgba, 2, 2, Cut { from: (0, 0), size: (2, 2), to }).rgba;
        assert_eq!(shrunk((1, 1)), vec![128, 128, 128, 255]);
        // Same size is a copy.
        assert_eq!(shrunk((2, 2)), rgba.to_vec());
    }

    #[test]
    fn every_channel_count_becomes_straight_rgba() {
        assert_eq!(to_rgba(&[9, 8, 7, 6], 1, 1, 4), vec![9, 8, 7, 6]);
        assert_eq!(to_rgba(&[9, 8, 7], 1, 1, 3), vec![9, 8, 7, 255]);
        assert_eq!(to_rgba(&[9, 6], 1, 1, 2), vec![9, 9, 9, 6]);
        assert_eq!(to_rgba(&[9], 1, 1, 1), vec![9, 9, 9, 255]);
    }

    #[test]
    fn a_card_picture_comes_down_to_cover_its_box_and_never_goes_up() {
        // A whole 1920x1200 screen for a 560x360 box: height decides, width overhangs.
        assert_eq!(cover_size((1920, 1200), (560, 360)), (576, 360));
        // A 5K capture: the same, at a smaller ratio.
        assert_eq!(cover_size((5120, 2880), (560, 360)), (640, 360));
        // A wide strip: width decides, and the picture stays as wide as the box.
        assert_eq!(cover_size((4000, 400), (560, 360)), (3600, 360));
        // Already small, or too narrow to cover: kept as it is, for GTK to scale up.
        assert_eq!(cover_size((320, 200), (560, 360)), (320, 200));
        assert_eq!(cover_size((400, 3000), (560, 360)), (400, 3000));
        // Exactly the box, and nothing to cover.
        assert_eq!(cover_size((560, 360), (560, 360)), (560, 360));
        assert_eq!(cover_size((0, 0), (560, 360)), (0, 0));
        assert_eq!(cover_size((1920, 1200), (0, 0)), (1920, 1200));
    }

    #[test]
    fn a_covering_picture_is_at_least_its_box_on_both_sides() {
        for (size, target) in [
            ((1921, 1201), (560, 360)),
            ((3420, 2214), (562, 362)),
            ((1366, 768), (480, 300)),
            ((777, 4321), (300, 480)),
        ] {
            let (w, h) = cover_size(size, target);
            assert!(w >= target.0 && h >= target.1, "{size:?} into {target:?} gave {w}x{h}");
            assert!(w <= size.0 && h <= size.1, "{size:?} into {target:?} grew to {w}x{h}");
        }
    }
}
