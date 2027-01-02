// SPDX-License-Identifier: GPL-3.0-or-later

//! CTC recognition: what the text says.
//!
//! A line of type is scaled to the 48 rows the model was trained on, and goes through it whole
//! or, if it is long, in pieces that overlap. What the model says of it is decoded against the
//! character list PaddleX ships inside the model's `inference.yml`.

use std::ops::Range;

use crate::{Gray, engine::Script};

/// The row count every recognition model here was trained at (`image_shape: [3, 48, 320]`).
pub const ROWS: u32 = 48;
/// The narrowest crop worth scaling up to `ROWS`. Below it there is no glyph left.
const NARROWEST: u32 = 16;
/// The widest: small type right across a scrolling capture of 30,000 pixels, as in a log whose
/// lines do not wrap, asks for some 82,000. It costs what is in it and no more, for a line goes
/// through in pieces. None of 24 pages of long rules had one taken for a line (D212).
const WIDEST: u32 = 144_000;

/// How much of a line goes through the model at once, at most, not counting what a piece shares
/// with the ones beside it. [P]
const PIECE: u32 = 2_208;
/// How far a piece reaches into the ones beside it: four letters or so on either side of the cut.
const SHARED: u32 = 96;
/// How many columns of a line make one step of what the models say of it.
const STEP: u32 = 8;

/// How far the ink of a line spreads from its middle when the box fits it, as a share of the
/// box's height. [P]
const SPREAD: f64 = 0.16;
/// How many times as wide a line is made at most. What asks for more is a row of dashes.
const MOST: f64 = 1.6;
/// How many greys from the background count as ink at the least, for a line to have any.
const FAINT: u8 = 24;

/// How wide the model that reads `script` is given a line, at [`ROWS`] rows.
#[must_use]
pub fn width(line: &Gray, script: Script) -> u32 {
    let ratio = f64::from(line.width()) / f64::from(line.height().max(1));
    let wide = f64::from(ROWS) * ratio * stretch(line, script);
    (wide.round() as u32).clamp(NARROWEST, WIDEST)
}

/// How many times as wide as it is.
///
/// The detector's box is now and then half as tall again as the line in it. The letters are
/// then small at [`ROWS`] rows, and so narrow that the Latin model loses them: the number a
/// line begins with, letters, now and then nearly all of it, and it is sure of itself all the
/// while (D212). A line that lies in such a box is made as much wider. The Arabic model reads
/// every line better so. The others read the letters of their own script as well when they are
/// narrow, and wider ones a little worse.
fn stretch(line: &Gray, script: Script) -> f64 {
    match script {
        Script::Latin => spread(line).map_or(1.0, |spread| (SPREAD / spread).clamp(1.0, MOST)),
        Script::Arabic => 1.5,
        Script::Cyrillic | Script::Cjk | Script::Korean | Script::Devanagari => 1.0,
    }
}

/// How far the ink of a line spreads up and down from its middle: one standard deviation, as a
/// share of the height. `None` is a line with nothing on it.
///
/// Measured in parts twice as wide as the line is tall, each against its own background, and
/// the answer is the middle one's: an icon before the text, or a selection behind half of it,
/// is then a part or two among many. Of two it is the smaller, which is not the icon's.
fn spread(line: &Gray) -> Option<f64> {
    let width = line.width() as usize;
    let part = (2 * line.height() as usize).clamp(1, width.max(1));
    let mut spreads: Vec<f64> = (0..width.div_ceil(part))
        .filter_map(|at| {
            // The last reaches back, to be as wide as the others.
            let end = ((at + 1) * part).min(width);
            spread_in(line, end - part..end)
        })
        .collect();
    let middle = spreads.len().saturating_sub(1) / 2;
    (!spreads.is_empty()).then(|| *spreads.select_nth_unstable_by(middle, f64::total_cmp).1)
}

/// The same, of the ink in some of its columns.
fn spread_in(line: &Gray, columns: Range<usize>) -> Option<f64> {
    let rows = || {
        let rows = line.pixels().chunks_exact(line.width() as usize);
        rows.filter_map(|row| row.get(columns.clone())).enumerate()
    };
    // The background is the commonest grey, and ink is what is more than a quarter as far from
    // it as the farthest pixel. It counts by how far that is.
    let mut greys = [0u32; 256];
    for pixel in rows().flat_map(|(_, row)| row) {
        greys[usize::from(*pixel)] += 1;
    }
    let (ground, _) = greys.iter().enumerate().max_by_key(|(_, many)| **many)?;
    let off = |pixel: &u8| pixel.abs_diff(ground as u8);
    let farthest = rows().flat_map(|(_, row)| row).map(off).max()?;
    // A rule over or under the text, and the outline of a box it is in, are not letters. With
    // them the ink would reach from the top to the bottom, and the line be left as it is: one
    // in a thin box lost the number it begins with more often than any other (D212).
    let ruled = |row: &[u8]| {
        10 * row.iter().filter(|pixel| off(pixel) > farthest / 4).count() >= 9 * row.len()
    };
    let letters: Vec<(usize, &[u8])> = rows().filter(|(_, row)| !ruled(row)).collect();
    let farthest = letters.iter().flat_map(|(_, row)| *row).map(off).max()?;
    if farthest < FAINT {
        return None;
    }
    let (mut ink, mut moment, mut square) = (0.0, 0.0, 0.0);
    for (at, row) in letters {
        let here = row.iter().map(off).filter(|off| *off > farthest / 4).map(f64::from);
        let (here, at) = (here.sum::<f64>(), at as f64);
        ink += here;
        moment += here * at;
        square += here * at * at;
    }
    let middle = moment / ink;
    Some((square / ink - middle * middle).max(0.0).sqrt() / f64::from(line.height()))
}

/// The columns in which a line `width` wide goes through the model, a piece at a time.
///
/// What a run of the model needs grows with the width it is given, and so did a read's memory
/// with its longest line. So there was a limit, and a longer line was pressed into it: at 3,200
/// the lines across a screen of 2560 pixels lost most of their letters, and at 4,800 those of
/// small type across one of 3840 lost every one (D212). In pieces a line is as wide as it needs
/// to be, no run is larger than any other, and several lanes can read one line.
#[must_use]
pub fn pieces(width: u32) -> Vec<Range<u32>> {
    let many = width.div_ceil(PIECE).max(1);
    // On a step, so that two pieces have their steps in the same places.
    let cut = |at: u32| if at == many { width } else { width * at / many / STEP * STEP };
    (0..many).map(|at| cut(at).saturating_sub(SHARED)..(cut(at + 1) + SHARED).min(width)).collect()
}

/// A line, how wide the model is to see it, and which columns of that go through this time.
#[derive(Debug, Clone)]
pub struct Part<'a> {
    pub line: &'a Gray,
    pub width: u32,
    pub columns: Range<u32>,
}

/// Parts of lines as the model wants them: NCHW, three channels of the same grey, scaled to
/// [-1, 1]. All are as wide as the widest, which is the first half of the answer.
#[must_use]
pub fn tensor(parts: &[Part]) -> (usize, Vec<f32>) {
    let wide = parts.iter().map(|part| part.columns.len()).max().unwrap_or(0);
    let plane = ROWS as usize * wide;
    // Zero is mid-grey once scaled, which is what PaddleOCR pads with.
    let mut values = vec![0.0f32; parts.len() * 3 * plane];
    for (slot, part) in values.chunks_exact_mut((3 * plane).max(1)).zip(parts) {
        let scaled = part.line.resized_columns(part.width, ROWS, part.columns.clone());
        let (first, others) = slot.split_at_mut(plane);
        let rows = scaled.pixels().chunks_exact(scaled.width().max(1) as usize);
        for (to, from) in first.chunks_exact_mut(wide.max(1)).zip(rows) {
            for (to, from) in to.iter_mut().zip(from) {
                *to = f32::from(*from) / 127.5 - 1.0;
            }
        }
        for other in others.chunks_exact_mut(plane.max(1)) {
            other.copy_from_slice(first);
        }
    }
    (wide, values)
}

/// What the model says of one step of a line: its likeliest class, and how likely that is.
pub type Step = (usize, f32);

/// The likeliest class at every step of what the model said of a part `wide` columns wide, and
/// nothing of the padding beside it.
#[must_use]
pub fn likeliest(logits: &[f32], classes: usize, wide: u32) -> Vec<Step> {
    let steps = logits.chunks_exact(classes.max(1)).take(wide.div_ceil(STEP) as usize);
    let best = |row: &[f32]| {
        let best = |best: Step, now: Step| if now.1 > best.1 { now } else { best };
        row.iter().copied().enumerate().fold((0, f32::NEG_INFINITY), best)
    };
    steps.map(best).collect()
}

/// What the model said of a whole line, from what it said of its pieces: each with the column
/// it starts at, from left to right.
///
/// Where two of them overlap, both have seen the same letters, and either is bad at the ones by
/// its own end, where it does not see what follows. So the one is left and the other taken up
/// about the middle: at the nearest step at which both say that nothing is there, with the same
/// character next to it on either side. The two can be a step or two apart on where a character
/// is, a space most of all, and it is then neither lost nor doubled.
#[must_use]
pub fn join(pieces: Vec<(u32, Vec<Step>)>) -> Vec<Step> {
    let mut whole: Vec<Step> = Vec::new();
    for (column, next) in pieces {
        let from = (column / STEP) as usize;
        // Not so unless the piece before this one could not be read.
        if whole.len() < from {
            whole.resize(from, (0, 0.0));
        }
        let both = (whole.len() - from).min(next.len());
        let seam = seam(&whole[from..from + both], &next[..both]);
        whole.truncate(from + seam);
        whole.extend_from_slice(&next[seam..]);
    }
    whole
}

/// How far into what two pieces share the one is left for the other.
fn seam(left: &[Step], right: &[Step]) -> usize {
    let middle = left.len() / 2;
    let mut near: Vec<usize> = (0..left.len()).collect();
    near.sort_by_key(|at| at.abs_diff(middle));
    let empty = |at: &usize| left[*at].0 == 0 && right[*at].0 == 0;
    let sides = |of: &[Step], at: usize| {
        let class = |step: &Step| (step.0 != 0).then_some(step.0);
        (of[..at].iter().rev().find_map(class), of[at..].iter().find_map(class))
    };
    let agreed = |at: &usize| empty(at) && sides(left, *at) == sides(right, *at);
    near.iter()
        .find(|at| agreed(at))
        .or_else(|| near.iter().find(|at| empty(at)))
        .map_or(middle, |at| *at)
}

/// What a line says, step by step, as text, and how sure the model was.
///
/// Greedy CTC, which is what PaddleOCR's own `CTCLabelDecode` does: take the likeliest
/// class at every step, drop the blank, and collapse a class that repeats at adjacent
/// steps. The confidence is the mean of the probabilities of the steps that survived --
/// the ones that actually produced a character.
#[must_use]
pub fn text(steps: &[Step], characters: &[String]) -> (String, f32) {
    let mut text = String::new();
    let mut sure = 0.0f32;
    let mut kept = 0usize;
    let mut previous = usize::MAX;
    for &(class, probability) in steps {
        if class != 0
            && class != previous
            && let Some(character) = characters.get(class)
        {
            text.push_str(character);
            sure += probability;
            kept += 1;
        }
        previous = class;
    }
    (text, if kept == 0 { 0.0 } else { sure / kept as f32 })
}

/// The class list for a model, read out of the `inference.yml` beside it.
///
/// PaddleX writes the recogniser's alphabet into the model's own metadata as a
/// `character_dict:` block of YAML scalars. Parsed by hand and not by a YAML crate,
/// because this is the only YAML this application will ever read and the shape of it is
/// fixed by the exporter: one `  - item` a line, single-quoted where the item would not
/// survive unquoted, with `''` for a quote.
///
/// Class 0 is CTC's blank. `classes` is the width of the model's own output, and the
/// difference between it and the dictionary is how the space is detected: PaddleOCR
/// appends one when the model was trained with `use_space_char`, and the metadata does not
/// say whether it was.
#[must_use]
pub fn characters(yml: &str, classes: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut inside = false;
    for line in yml.lines() {
        if line.trim_end() == "  character_dict:" {
            inside = true;
            continue;
        }
        if !inside {
            continue;
        }
        let Some(item) = line.strip_prefix("  - ") else { break };
        out.push(unquote(item));
    }
    // Zero is a model whose output does not say its width (a dynamic dimension), not one
    // with no classes: the dictionary is then taken as it stands, rather than cut down to
    // the blank and every line read as nothing.
    if classes == 0 {
        return out;
    }
    while out.len() < classes {
        out.push(" ".to_string());
    }
    out.truncate(classes);
    out
}

fn unquote(item: &str) -> String {
    let item = item.trim_end_matches(['\r', '\n']);
    match item.strip_prefix('\'').and_then(|rest| rest.strip_suffix('\'')) {
        Some(inner) => inner.replace("''", "'"),
        None => item.to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const YML: &str = concat!(
        "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n",
        "  - '0'\n  - a\n  - ''''\n  - \u{2660}\nGlobal:\n  x: 1\n"
    );

    fn probabilities(rows: &[&[f32]]) -> (Vec<f32>, usize) {
        (rows.concat(), rows.first().map_or(0, |row| row.len()))
    }

    #[test]
    fn the_alphabet_comes_out_of_the_models_own_metadata() {
        // Blank, then the four entries: the quoted digit, the bare letter, the escaped
        // quote and a character no exporter would leave unquoted by accident.
        let characters = characters(YML, 5);
        assert_eq!(characters, vec!["", "0", "a", "'", "\u{2660}"]);
    }

    #[test]
    fn a_model_with_one_class_more_than_its_dictionary_was_trained_with_a_space() {
        assert_eq!(characters(YML, 6).last().map(String::as_str), Some(" "));
        // And one that was not gets no space bolted on.
        assert_eq!(characters(YML, 5).len(), 5);
    }

    /// `classes` is 0 when the model's output width is dynamic, which says nothing about
    /// the alphabet.
    #[test]
    fn a_model_that_does_not_say_its_width_keeps_the_whole_dictionary() {
        assert_eq!(characters(YML, 0), vec!["", "0", "a", "'", "\u{2660}"]);
    }

    #[test]
    fn ctc_drops_the_blank_and_collapses_what_repeats() {
        let characters = characters(YML, 5);
        // blank, 0, 0, blank, 0, a, a  ->  "00a"
        let (logits, classes) = probabilities(&[
            &[0.9, 0.1, 0.0, 0.0, 0.0],
            &[0.1, 0.9, 0.0, 0.0, 0.0],
            &[0.1, 0.8, 0.0, 0.0, 0.0],
            &[0.7, 0.3, 0.0, 0.0, 0.0],
            &[0.2, 0.8, 0.0, 0.0, 0.0],
            &[0.0, 0.1, 0.9, 0.0, 0.0],
            &[0.0, 0.1, 0.7, 0.0, 0.0],
        ]);
        let said = likeliest(&logits, classes, 7 * STEP);
        let (text, sure) = text(&said, &characters);
        assert_eq!(text, "00a");
        // The mean of the three steps that produced a character: 0.9, 0.8, 0.9.
        assert!((sure - 0.866_666_7).abs() < 1e-5, "{sure}");
    }

    #[test]
    fn a_line_of_nothing_but_blanks_is_an_empty_string_and_no_confidence() {
        let characters = characters(YML, 5);
        let (logits, classes) =
            probabilities(&[&[1.0, 0.0, 0.0, 0.0, 0.0], &[1.0, 0.0, 0.0, 0.0, 0.0]]);
        let said = likeliest(&logits, classes, 2 * STEP);
        assert_eq!(text(&said, &characters), (String::new(), 0.0));
    }

    #[test]
    fn a_line_is_scaled_to_the_rows_the_model_was_trained_on() {
        let line = Gray::new(200, 25, vec![128; 5000]).expect("a line");
        let width = width(&line, Script::Latin);
        assert_eq!(width, 384, "200/25 = 8, and 8 x 48 rows");
        let (wide, values) = tensor(&[Part { line: &line, width, columns: 0..width }]);
        assert_eq!((wide, values.len()), (384, 3 * 384 * ROWS as usize));
        // 128 is the middle of the range, so it is the middle of [-1, 1].
        assert!(values.iter().all(|v| v.abs() < 0.01), "{:?}", &values[..4]);
    }

    /// A line whose every pixel says which column it is in, already at the model's rows.
    fn ruler(width: u32) -> Gray {
        let row: Vec<u8> = (0..width).map(|x| x as u8).collect();
        Gray::new(width, ROWS, row.repeat(ROWS as usize)).expect("a line")
    }

    #[test]
    fn parts_go_in_side_by_side_each_in_its_place_and_padded_to_the_widest() {
        let (short, long) = (ruler(20), ruler(200));
        let parts = [
            Part { line: &short, width: 20, columns: 0..20 },
            Part { line: &long, width: 200, columns: 60..150 },
        ];
        let (wide, values) = tensor(&parts);
        assert_eq!((wide, values.len()), (90, 2 * 3 * ROWS as usize * 90));
        let grey = |x: usize| x as f32 / 127.5 - 1.0;
        let rows = values.as_chunks::<90>().0;
        let (first, second) = rows.split_at(3 * ROWS as usize);
        for row in first {
            assert!((0..20).all(|x| (row[x] - grey(x)).abs() < 1e-6));
            assert!(row[20..].iter().all(|v| *v == 0.0), "mid-grey beside it");
        }
        for row in second {
            assert!((0..90).all(|x| (row[x] - grey(60 + x)).abs() < 1e-6));
        }
    }

    #[test]
    fn a_long_line_goes_in_pieces_that_overlap_and_a_short_one_whole() {
        assert_eq!(pieces(NARROWEST), vec![0..NARROWEST]);
        assert_eq!(pieces(PIECE), vec![0..PIECE]);
        for width in [PIECE + 1, 3 * PIECE - 5, 9_131, WIDEST] {
            let pieces = pieces(width);
            assert_eq!((pieces[0].start, pieces[pieces.len() - 1].end), (0, width));
            for pair in pieces.windows(2) {
                assert_eq!(pair[0].end - pair[1].start, 2 * SHARED, "{width}: {pair:?}");
            }
            for piece in &pieces {
                assert_eq!(piece.start % STEP, 0, "on a step");
                assert!(piece.len() as u32 <= PIECE + 2 * SHARED + STEP, "{width}: {piece:?}");
            }
        }
    }

    /// Steps from a drawing of them: a dot is the blank, anything else the class it is in
    /// `letters`, counted from one.
    fn steps(drawn: &str) -> Vec<Step> {
        let class = |c| "abcdefg_".find(c).map_or(0, |at| at + 1);
        drawn.chars().map(|c| (class(c), 0.9)).collect()
    }

    fn joined(first: &str, from: usize, second: &str) -> String {
        let letters: Vec<String> = " abcdefg_".chars().map(String::from).collect();
        let column = from as u32 * STEP;
        text(&join(vec![(0, steps(first)), (column, steps(second))]), &letters).0
    }

    #[test]
    fn two_pieces_of_a_line_are_joined_where_they_agree() {
        // The first does not see how `e` ends, and the second how `b` begins.
        assert_eq!(joined("a..b..c..d..f", 3, "g..c..d..e.."), "abcde");
        // A letter written twice stays so, and one read a step later by the second is one.
        assert_eq!(joined("a..b.b.c..d", 3, "b.b..c.d..e"), "abbcde");
    }

    /// The space between two words is where the two readings differ most.
    #[test]
    fn a_space_the_two_pieces_put_in_different_places_is_there_once() {
        assert_eq!(joined("a.b.._....c.d", 2, "b......_..c.d.e"), "ab_cde");
        assert_eq!(joined("a.b......_c.d", 2, "b.._.....c.d.e"), "ab_cde");
    }

    #[test]
    fn pieces_that_do_not_agree_or_do_not_meet_are_joined_all_the_same() {
        // Nothing the same on both sides of any step: about the middle, where both are blank.
        assert_eq!(joined("a..b..c.", 2, ".d..e..f"), "abef");
        // No blank in common at all: the middle.
        assert_eq!(joined("abcd", 0, "efga"), "abga");
        // The piece between them could not be read.
        assert_eq!(joined("a.b", 9, "c.d"), "abcd");
        assert_eq!(join(Vec::new()), Vec::<Step>::new());
    }

    #[test]
    fn a_crop_too_thin_to_hold_a_glyph_is_still_given_a_width() {
        let hair = Gray::new(1, 40, vec![0; 40]).expect("a hair");
        assert_eq!(width(&hair, Script::Latin), NARROWEST);
    }

    /// Letters of a sort, 14 rows tall and in the middle of a box as tall as asked for: bars
    /// four pixels wide with four between them.
    fn letters(width: u32, height: u32) -> Gray {
        let top = (height - 14) / 2;
        let pixels = (0..height).flat_map(|y| {
            (0..width)
                .map(move |x| if (top..top + 14).contains(&y) && x % 8 < 4 { 30 } else { 240 })
        });
        Gray::new(width, height, pixels.collect()).expect("a line")
    }

    /// `line` with something else on it: every pixel for which `there` is so is `grey`.
    fn with(line: &Gray, grey: u8, there: impl Fn(u32, u32) -> bool) -> Gray {
        let mut pixels = line.pixels().to_vec();
        for (pixel, at) in pixels.iter_mut().zip(0u32..) {
            if there(at % line.width(), at / line.width()) && *pixel == 240 {
                *pixel = grey;
            }
        }
        Gray::new(line.width(), line.height(), pixels).expect("a line")
    }

    /// The same letters in a box that is too tall are as wide in the end as in one that fits,
    /// for the model that loses narrow ones (D212).
    #[test]
    fn a_line_in_a_box_too_tall_for_it_is_made_wider() {
        let (fits, tall) = (letters(400, 24), letters(400, 33));
        assert_eq!(width(&fits, Script::Latin), 800, "400 x 24 at 48 rows, as it is");
        let wide = width(&tall, Script::Latin);
        assert!((750..=800).contains(&wide), "{wide}, where the box alone would have it 582");
        assert_eq!(width(&tall.inverted(), Script::Latin), wide, "light on dark is the same");
        for script in [Script::Cyrillic, Script::Cjk, Script::Korean, Script::Devanagari] {
            assert_eq!(width(&tall, script), 582, "{script:?} reads it as it is");
        }
        assert_eq!(width(&fits, Script::Arabic), 1200);
    }

    #[test]
    fn what_is_beside_or_behind_a_part_of_a_line_does_not_change_its_width() {
        let tall = letters(400, 33);
        let wide = width(&tall, Script::Latin);
        let icon = with(&tall, 90, |x, _| x < 30);
        assert_eq!(width(&icon, Script::Latin), wide);
        let selected = with(&tall, 180, |x, y| (120..260).contains(&x) && (4..29).contains(&y));
        assert_eq!(width(&selected, Script::Latin), wide);
    }

    /// A label is a part or two in all, and an icon beside it is one of them.
    #[test]
    fn an_icon_beside_a_short_label_does_not_change_its_width() {
        let label = letters(120, 33);
        let wide = width(&label, Script::Latin);
        assert!((225..=240).contains(&wide), "{wide}, where the box alone would have it 175");
        let icon = with(&label, 90, |x, y| x < 30 && (2..31).contains(&y));
        assert_eq!(width(&icon, Script::Latin), wide);
    }

    #[test]
    fn a_rule_or_a_thin_box_round_a_line_does_not_change_its_width() {
        let tall = letters(400, 33);
        let wide = width(&tall, Script::Latin);
        for grey in [30, 120, 200] {
            let ruled = with(&tall, grey, |_, y| y == 1 || y == 31);
            assert_eq!(width(&ruled, Script::Latin), wide, "rules of {grey}");
            let boxed = with(&tall, grey, |x, y| [1, 31].contains(&y) || [1, 398].contains(&x));
            assert_eq!(width(&boxed, Script::Latin), wide, "a box of {grey}");
        }
        // What is over and under a selection is ink right across too.
        let selected = with(&tall, 180, |_, y| (4..29).contains(&y));
        assert_eq!(width(&selected, Script::Latin), wide);
        // And a rule with nothing by it has no letters to measure.
        let blank = Gray::new(400, 33, vec![240; 13_200]).expect("a line");
        assert_eq!(width(&with(&blank, 30, |_, y| y == 5), Script::Latin), 582);
    }

    #[test]
    fn a_line_with_nothing_to_measure_keeps_its_width_and_both_ways_have_a_limit() {
        let blank = Gray::new(400, 24, vec![240; 9600]).expect("a line");
        let marks = |off: u8| with(&blank, 240 - off, |x, y| y == 12 && x % 9 == 0);
        assert_eq!(width(&marks(FAINT - 1), Script::Latin), 800, "too faint");
        assert_eq!(width(&marks(FAINT), Script::Latin), 1280, "just not");
        let dashes = with(&blank, 30, |x, y| y == 12 && x % 20 < 12);
        assert_eq!(width(&dashes, Script::Latin), 1280, "1.6 times as wide and no more");
        // And nothing is wider than the longest line there is.
        assert_eq!(width(&letters(4000, 24), Script::Latin), 8000);
        assert_eq!(width(&letters(80_000, 24), Script::Latin), WIDEST);
    }
}
