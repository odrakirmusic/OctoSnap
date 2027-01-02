// SPDX-License-Identifier: GPL-3.0-or-later

//! The PNG file of a picture: what an editor exports, what a scrolling capture is saved as,
//! and what a pasted picture becomes.
//!
//! D54 took the `png` crate's `Compression::Fast`, which only looks for runs of one value.
//! It is the quickest there is and barely compresses a picture of text or of windows, where
//! most of the redundancy is a letter or an icon seen before. zlib's level 2, over rows
//! with the one above taken off, finds that: such files come out 1.2 to 2.9 times smaller
//! for about 6 ms more on a megapixel, the choosing included, and are read back faster. On
//! a photograph it takes some four times as long, a quarter of a second more on a whole
//! screen, for a file that is no smaller. So the choice is made for each picture (D223),
//! by looking at it and then by trying a little of it both ways, and what gains but would
//! take long about it is left as it was.
//!
//! Either way the pixels are the same to the last bit: PNG is lossless at every level.

use std::io::{BufWriter, Write};

/// How many rows apart the ones are that are looked at first.
const EVERY: usize = 8;

/// The rows in a band of the trial, and the bands. A picture no taller than twice what
/// they add up to is tried whole.
///
/// Sixty-four rows, spread from the top to the bottom, told the two ways apart about as
/// well as twice as many, in half the time: 2 ms on a megapixel. The rows are whole, so it
/// grows with the width, and on a picture 5120 wide it is 5 to 13 ms, which one that is
/// then written with runs pays for nothing. Four bands of sixteen were not enough places:
/// on a window over a backdrop most of them landed on the backdrop.
const BAND: u32 = 8;
const BANDS: u32 = 8;

/// How much smaller, in hundredths, a trial has to come out for the longer encode to be
/// worth its time.
///
/// A trial of short bands comes out less well than the whole picture does, since each band
/// begins with no row above it that is its own. So this is lower than the gain wanted: a
/// window on a dithered backdrop at 3840 x 2160 tried at 1.20 and was 1.55 times smaller
/// whole. A photograph tries at 1.01 or under.
const WORTH: usize = 115;

/// The most bytes a pixel, in hundredths, that the matched trial may come to.
///
/// The gain says what is saved and nothing of the time. Level 2 is about as quick as the
/// runs where it finds what it saw before, and many times as slow where it does not, as on
/// a photograph; what it then has to write is a measure of how much of the picture is like
/// that. A page of text with a photograph on a sixth of it passed the look and tried at
/// 1.18, and level 2 took 150 ms longer over it at 5120 x 2880, for a file 1.3 times
/// smaller. Text, code and windows over a backdrop tried at 0.38 bytes a pixel or under,
/// pages a sixth photograph at 0.49 to 0.72, and dense coloured text, as in a terminal, at
/// 0.41 to 0.94, where the gain was 1.66 at best for 7 to 25 ms a megapixel. A page a
/// tenth photograph can still pass: about 100 ms more at 5120 x 2880, for a file some 1.5
/// times smaller.
const MOST: usize = 40;

/// The two ways a picture is compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// Runs of one value only, at many hundreds of megabytes a second.
    Runs,
    /// zlib's level 2 after the Up filter, which also finds what was seen before.
    Matches,
}

/// Straight 8-bit RGBA, `stride` bytes from one row to the next.
#[derive(Clone, Copy)]
struct Picture<'a> {
    width: u32,
    height: u32,
    stride: usize,
    bytes: &'a [u8],
}

impl<'a> Picture<'a> {
    /// The picture, if there are the bytes for it.
    fn new(
        width: u32,
        height: u32,
        stride: usize,
        bytes: &'a [u8],
    ) -> Result<Self, png::EncodingError> {
        let row = (width as usize).saturating_mul(4);
        if stride < row || bytes.len() < stride.saturating_mul(height as usize) {
            return Err(std::io::Error::other("the picture has fewer bytes than its size").into());
        }
        Ok(Self { width, height, stride, bytes })
    }

    /// The pixels of row `y`, without the padding after them.
    fn row(&self, y: u32) -> &'a [u8] {
        let start = y as usize * self.stride;
        &self.bytes[start..start + self.width as usize * 4]
    }
}

/// Writes `height` rows of `width` straight RGBA pixels, each `stride` bytes after the one
/// before, into `out` as a whole PNG.
///
/// Every error there is to have is asked for. The PNG writer would write the end of the
/// file, and flush what is buffered of it, as it is dropped, and say nothing when that
/// fails: a disk filling up in the last few kilobytes left a truncated file that counted
/// as written.
pub fn write_png(
    mut out: impl Write,
    width: u32,
    height: u32,
    stride: usize,
    bytes: &[u8],
) -> Result<(), png::EncodingError> {
    let picture = Picture::new(width, height, stride, bytes)?;
    let way = way_for(picture)?;
    encode(&mut out, way, width, height, (0..height).map(|y| picture.row(y)))
}

/// [`write_png`] for a picture whose rows follow one another with nothing between them: a
/// scrolling capture, and a picture from elsewhere.
///
/// Where only runs are looked for, the encoder is given the whole of it at once, which is
/// how those two were written before and is kept for two reasons. It is quicker: a
/// 1000 x 9000 capture of photographs took 92 ms this way and 150 ms row by row. And it
/// stores as it is what packing would make larger, where rows handed over one at a time
/// made a file of noise 37 % larger than its pixels. The packed picture is held in memory
/// meanwhile, which [`write_png`] does not do.
pub fn write_png_whole(
    mut out: impl Write,
    width: u32,
    height: u32,
    bytes: &[u8],
) -> Result<(), png::EncodingError> {
    let picture = Picture::new(width, height, (width as usize).saturating_mul(4), bytes)?;
    match way_for(picture)? {
        Way::Runs => {
            let mut writer = start(&mut out, Way::Runs, width, height)?;
            writer.write_image_data(bytes)?;
            writer.finish()
        }
        way => encode(&mut out, way, width, height, (0..height).map(|y| picture.row(y))),
    }
}

/// Which way suits the picture.
///
/// Looking comes first because it costs next to nothing: a photograph or noise is told
/// apart by its neighbours hardly ever being alike, and is written as it always was.
/// Looking is not enough, since a window on one of the editor's backdrops passes it and may
/// gain nothing, and a page with a photograph on part of it passes it and takes long, so
/// what passes is tried.
fn way_for(picture: Picture) -> Result<Way, png::EncodingError> {
    if !mostly_runs(picture) {
        return Ok(Way::Runs);
    }
    let rows = trial_rows(picture.height);
    let Ok(tried) = u32::try_from(rows.len()) else { return Ok(Way::Runs) };
    let length = |way| -> Result<usize, png::EncodingError> {
        let mut length = Length(0);
        let rows = rows.iter().map(|&y| picture.row(y));
        encode(&mut length, way, picture.width, tried, rows)?;
        Ok(length.0)
    };
    let matched = length(Way::Matches)?;
    // Too slow whatever it saves, so there is nothing to compare it with.
    let pixels = (picture.width as usize).saturating_mul(rows.len());
    if matched.saturating_mul(100) > pixels.saturating_mul(MOST) {
        return Ok(Way::Runs);
    }
    let worth = length(Way::Runs)? * 100 >= matched * WORTH;
    Ok(if worth { Way::Matches } else { Way::Runs })
}

/// Whether, in every eighth row, seven pixels in ten or more are the colour of the one to
/// their left, as they are in text, windows and pages.
fn mostly_runs(picture: Picture) -> bool {
    let (mut alike, mut pairs) = (0u64, 0u64);
    for y in (0..picture.height).step_by(EVERY) {
        let pixels = picture.row(y).as_chunks::<4>().0;
        alike += pixels.iter().zip(pixels.iter().skip(1)).filter(|(a, b)| a == b).count() as u64;
        pairs += pixels.len().saturating_sub(1) as u64;
    }
    pairs > 0 && alike * 10 >= pairs * 7
}

/// The rows the trial is made of: eight bands of eight, the first at the top and the last at
/// the bottom, or every row of a picture too short for that to be less than half of it.
fn trial_rows(height: u32) -> Vec<u32> {
    if height <= 2 * BAND * BANDS {
        return (0..height).collect();
    }
    (0..BANDS)
        .flat_map(|band| {
            let top = u64::from(band) * u64::from(height - BAND) / u64::from(BANDS - 1);
            // Below `height - BAND`, so it fits where `height` did.
            let top = top as u32;
            top..top + BAND
        })
        .collect()
}

/// A PNG begun in `out`, to be compressed one way. Behind a `dyn`, so that the encoder is
/// built into the program once and not once for every kind of file.
fn start(
    out: &mut dyn Write,
    way: Way,
    width: u32,
    height: u32,
) -> Result<png::Writer<BufWriter<&mut dyn Write>>, png::EncodingError> {
    let mut encoder = png::Encoder::new(BufWriter::new(out), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    match way {
        Way::Runs => encoder.set_compression(png::Compression::Fast),
        Way::Matches => {
            encoder.set_deflate_compression(png::DeflateCompression::Level(2));
            encoder.set_filter(png::Filter::Up);
        }
    }
    encoder.write_header()
}

/// One PNG of `rows`, of which there are `height`, compressed one way.
fn encode<'a>(
    out: &mut dyn Write,
    way: Way,
    width: u32,
    height: u32,
    rows: impl Iterator<Item = &'a [u8]>,
) -> Result<(), png::EncodingError> {
    let mut writer = start(out, way, width, height)?;
    // Row by row, since the rows of a downloaded texture are padded apart.
    let mut stream = writer.stream_writer()?;
    for row in rows {
        stream.write_all(row)?;
    }
    stream.finish()?;
    writer.finish()
}

/// Counts the bytes of a trial, which are not kept.
struct Length(usize);

impl Write for Length {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Numbers that look like none: the same on every run.
    struct Dice(u32);

    impl Dice {
        fn throw(&mut self) -> u8 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0.to_le_bytes()[3]
        }
    }

    fn painted(width: u32, height: u32, mut paint: impl FnMut(u32, u32) -> [u8; 4]) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| paint(x, y))
            .collect()
    }

    /// Dark letters on white, a line every eighteen rows, each letter one of forty: what a
    /// page of text is to a compressor.
    fn page(width: u32, height: u32) -> Vec<u8> {
        let mut dice = Dice(7);
        let letters: Vec<[u8; 7 * 11]> = (0..40)
            .map(|_| {
                std::array::from_fn(|_| [255, 255, 255, 255, 140, 20][dice.throw() as usize % 6])
            })
            .collect();
        let (columns, lines) = (width / 8 + 1, height / 18 + 1);
        let text: Vec<usize> = (0..columns * lines).map(|_| dice.throw() as usize % 48).collect();
        painted(width, height, |x, y| {
            let (column, across, line, down) = (x / 8, x % 8, y / 18, y % 18);
            let letter = letters.get(text[(line * columns + column) as usize]);
            let shade = match letter {
                Some(letter) if across < 7 && (3..14).contains(&down) => {
                    letter[((down - 3) * 7 + across) as usize]
                }
                _ => 255,
            };
            [shade, shade, shade, 255]
        })
    }

    fn noise(width: u32, height: u32) -> Vec<u8> {
        let mut dice = Dice(3);
        painted(width, height, |_, _| std::array::from_fn(|_| dice.throw()))
    }

    /// A slow change in two directions with a grain on it, which is what a photograph is to
    /// a compressor.
    fn photograph(width: u32, height: u32) -> Vec<u8> {
        let mut dice = Dice(11);
        painted(width, height, |x, y| {
            let base = (x / 3 + y / 5) as u8;
            let mut near = |shift: u8| base.wrapping_add(shift).wrapping_add(dice.throw() % 7);
            [near(0), near(60), near(120), 255]
        })
    }

    /// A dark sweep from one corner to the other, as the editor's backdrops are: most
    /// pixels are the one to their left, and no more of it repeats than that.
    fn backdrop(width: u32, height: u32) -> Vec<u8> {
        painted(width, height, |x, y| {
            let at = f64::from(x) * 0.34 + f64::from(y) * 0.94;
            let along = at / (f64::from(width) * 0.34 + f64::from(height) * 0.94);
            let tone = |from: f64, to: f64| (from + (to - from) * along).round() as u8;
            [tone(27.0, 10.0), tone(35.0, 13.0), tone(64.0, 26.0), 255]
        })
    }

    /// Every pixel another colour, and see-through here and there.
    fn patchwork(width: u32, height: u32) -> Vec<u8> {
        painted(width, height, |x, y| {
            let alpha = if (x + y) % 3 == 0 { 255 } else { (x * 40 + y) as u8 };
            [(x * 7) as u8, (y * 5) as u8, (x ^ y) as u8, alpha]
        })
    }

    fn file(width: u32, height: u32, stride: usize, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        write_png(&mut out, width, height, stride, bytes).expect("written");
        out
    }

    fn whole_file(width: u32, height: u32, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        write_png_whole(&mut out, width, height, bytes).expect("written");
        out
    }

    fn decoded(file: &[u8]) -> (u32, u32, Vec<u8>) {
        let mut reader = png::Decoder::new(std::io::Cursor::new(file)).read_info().unwrap();
        let mut image = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut image).unwrap();
        assert_eq!(
            (frame.color_type, frame.bit_depth),
            (png::ColorType::Rgba, png::BitDepth::Eight)
        );
        // The end of the file as well as its pixels.
        reader.finish().unwrap();
        (frame.width, frame.height, image)
    }

    fn way_of(width: u32, height: u32, bytes: &[u8]) -> Way {
        way_for(Picture { width, height, stride: width as usize * 4, bytes }).unwrap()
    }

    /// The same pixels and alpha to the last bit, whichever way is taken: whole pictures,
    /// one pixel, one row, one column, and rows padded apart.
    #[test]
    fn what_is_read_back_is_what_was_written_either_way() {
        for (width, height) in [(1, 1), (1, 40), (40, 1), (33, 17), (90, 300)] {
            for bytes in [page(width, height), patchwork(width, height), noise(width, height)] {
                let row = width as usize * 4;
                for padding in [0, 12] {
                    let stride = row + padding;
                    let mut padded = vec![0xaa; stride * height as usize];
                    for (to, from) in padded.chunks_mut(stride).zip(bytes.chunks(row)) {
                        to[..row].copy_from_slice(from);
                    }
                    let picture = Picture { width, height, stride, bytes: &padded };
                    for way in [Way::Runs, Way::Matches] {
                        let mut out = Vec::new();
                        let rows = (0..height).map(|y| picture.row(y));
                        encode(&mut out, way, width, height, rows).expect("written");
                        assert_eq!(decoded(&out), (width, height, bytes.clone()), "{way:?}");
                    }
                    let chosen = file(width, height, stride, &padded);
                    assert_eq!(decoded(&chosen), (width, height, bytes.clone()));
                }
                let whole = whole_file(width, height, &bytes);
                assert_eq!(decoded(&whole), (width, height, bytes.clone()));
            }
        }
    }

    #[test]
    fn a_page_of_text_is_matched_and_what_would_gain_nothing_is_not() {
        let (width, height) = (600, 400);
        assert_eq!(way_of(width, height, &page(width, height)), Way::Matches);
        assert_eq!(way_of(width, height, &noise(width, height)), Way::Runs);
        assert_eq!(way_of(width, height, &photograph(width, height)), Way::Runs);
        assert_eq!(way_of(width, height, &backdrop(width, height)), Way::Runs);
        // The backdrop passes the look and is turned down by the trial.
        let bytes = backdrop(width, height);
        let picture = Picture { width, height, stride: width as usize * 4, bytes: &bytes };
        assert!(mostly_runs(picture));
    }

    /// A page with a picture on part of it looks like a page, and level 2 would make it
    /// smaller. It is turned down for the time it would take.
    #[test]
    fn a_page_with_a_picture_on_it_is_not_matched() {
        let (width, height) = (600, 400);
        let row = width as usize * 4;
        let mut bytes = page(width, height);
        // Paragraphs apart, and down the left a tenth that repeats nothing, as a
        // photograph does not.
        let picture = noise(width / 10, height);
        for (y, (line, part)) in
            bytes.chunks_mut(row).zip(picture.chunks(width as usize / 10 * 4)).enumerate()
        {
            if y / 18 % 2 != 0 {
                line.fill(255);
            }
            line[..part.len()].copy_from_slice(part);
        }
        assert!(mostly_runs(Picture { width, height, stride: row, bytes: &bytes }), "a page");
        let (mut runs, mut matches) = (Vec::new(), Vec::new());
        encode(&mut runs, Way::Runs, width, height, bytes.chunks(row)).expect("written");
        encode(&mut matches, Way::Matches, width, height, bytes.chunks(row)).expect("written");
        assert!(runs.len() * 100 >= matches.len() * WORTH, "which would gain");
        assert_eq!(way_of(width, height, &bytes), Way::Runs);
    }

    /// The whole picture handed over at once is written as it was before this module: the
    /// same bytes, and noise stored as it is, not packed into something larger.
    #[test]
    fn a_whole_picture_of_runs_goes_to_the_encoder_in_one_piece() {
        let (width, height) = (600, 400);
        let bytes = noise(width, height);
        let mut before = Vec::new();
        let mut encoder = png::Encoder::new(&mut before, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&bytes).unwrap();
        writer.finish().unwrap();
        let whole = whole_file(width, height, &bytes);
        assert!(whole == before, "{} bytes against {}", whole.len(), before.len());
        assert!(whole.len() < bytes.len() + bytes.len() / 100, "{}", whole.len());
    }

    /// The point of it: the file of a page is much smaller than the runs alone make it.
    #[test]
    fn a_matched_page_is_well_under_the_size() {
        let (width, height) = (600, 400);
        let bytes = page(width, height);
        let mut runs = Vec::new();
        let rows = bytes.chunks(width as usize * 4);
        encode(&mut runs, Way::Runs, width, height, rows).expect("written");
        let chosen = file(width, height, width as usize * 4, &bytes);
        assert!(chosen.len() * 4 < runs.len() * 3, "{} against {}", chosen.len(), runs.len());
    }

    /// A picture shorter than a band is tried whole, and nothing is read past its end.
    #[test]
    fn a_picture_smaller_than_a_band_is_tried_whole() {
        assert_eq!(trial_rows(5), [0, 1, 2, 3, 4]);
        assert_eq!(way_of(500, 5, &page(500, 5)), Way::Matches);
        // A single pixel has no neighbour to be like.
        assert_eq!(way_of(1, 1, &[9, 8, 7, 6]), Way::Runs);
        assert_eq!(decoded(&file(500, 5, 2000, &page(500, 5))).2, page(500, 5));
    }

    #[test]
    fn the_bands_are_spread_from_the_top_to_the_bottom() {
        let whole = 2 * BAND * BANDS;
        assert_eq!(trial_rows(whole).len() as u32, whole);
        for height in [whole + 1, 1200, 9001, u32::MAX] {
            let rows = trial_rows(height);
            assert_eq!(rows.len() as u32, BAND * BANDS, "{height}");
            assert_eq!((rows[0], rows[rows.len() - 1]), (0, height - 1), "{height}");
            assert!(rows.windows(2).all(|two| two[0] < two[1]), "{height}: no row twice");
        }
    }

    #[test]
    fn fewer_bytes_than_the_size_is_an_error() {
        let mut out = Vec::new();
        assert!(write_png(&mut out, 4, 4, 16, &[0; 63]).is_err());
        assert!(write_png(&mut out, 4, 4, 15, &[0; 64]).is_err());
        assert!(write_png_whole(&mut out, 4, 4, &[0; 63]).is_err());
        assert!(out.is_empty());
        assert!(write_png(&mut out, 0, 4, 0, &[]).is_err(), "a picture with no width");
        assert!(write_png_whole(&mut out, 0, 4, &[]).is_err(), "a picture with no width");
    }

    /// A disk with `room` bytes left on it.
    struct Disk {
        room: usize,
    }

    impl Write for Disk {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.room == 0 {
                return Err(std::io::Error::other("no space left"));
            }
            let taken = bytes.len().min(self.room);
            self.room -= taken;
            Ok(taken)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_full_disk_is_an_error_either_way() {
        let (width, height) = (90, 300);
        let stride = width as usize * 4;
        for bytes in [page(width, height), noise(width, height)] {
            let full = || std::fs::File::options().write(true).open("/dev/full");
            let by_rows = |out: &mut dyn Write| write_png(out, width, height, stride, &bytes);
            let at_once = |out: &mut dyn Write| write_png_whole(out, width, height, &bytes);
            for write in [&by_rows as &dyn Fn(&mut dyn Write) -> _, &at_once] {
                assert!(write(&mut full().expect("/dev/full")).is_err());
                let mut written = Vec::new();
                write(&mut written).expect("written");
                let len = written.len();
                // The last few dozen bytes are the ones nothing but the finish writes.
                for room in (0..len).step_by(251).chain(len - 64..len) {
                    assert!(write(&mut Disk { room }).is_err(), "room for {room} of {len} bytes");
                }
                assert!(write(&mut Disk { room: len }).is_ok());
            }
        }
    }
}
