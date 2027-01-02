// SPDX-License-Identifier: GPL-3.0-or-later

//! What holds for every page, now that a line of Arabic is turned round (D220).
//!
//! The model says every line from its left end to its right one. The text capture and live
//! text turn an Arabic one round before anybody reads it, and have to agree on how. What
//! finds a place in the picture by counting characters from the left has to have the line
//! as it was said, and a page with no Arabic on it has to come out as it did before there
//! was any turning.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use octosnap_ocr::live::Page;
use octosnap_ocr::sensitive::{Kind, find};
use octosnap_ocr::{Bounds, Breaks, Word, links, shape};
use proptest::prelude::*;

/// Text from the other models' alphabets, and from the Arabic one what is not Arabic in it:
/// its comma, its per cent sign and the Persian digits. The stroke that makes an Arabic word
/// longer is what the model takes a dash for, and `٤` a bullet beside a number.
fn no_arabic() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        prop::sample::select(vec![
            " ",
            " ",
            ".",
            ",",
            ":",
            ";",
            "?",
            "(",
            ")",
            "[",
            "]",
            "<",
            ">",
            "«",
            "»",
            "-",
            "+",
            "/",
            "@",
            "#",
            "$",
            "%",
            "،",
            "٪",
            "۱۲",
            "ـ",
            " ـ ",
            "7 ٤",
            "Wi-Fi:",
            "50%",
            "(a, b)",
            "日本",
            "한국",
            "Привет",
            "Ελλάδα",
            "हिन्दी",
        ])
        .prop_map(str::to_owned),
        "[a-zA-Z0-9]{1,8}",
        "[^\u{600}-\u{8ff}\u{fb50}-\u{fefc}]{0,4}",
    ];
    prop::collection::vec(piece, 0..8).prop_map(|pieces| pieces.concat())
}

/// Boxes in up to three rows of up to three, none of them over another.
fn page() -> impl Strategy<Value = Vec<Vec<Word>>> {
    prop::collection::vec(prop::collection::vec((no_arabic(), 1..190_i32), 1..4), 1..4).prop_map(
        |rows| {
            let boxes = |(y, row): (i32, Vec<(String, i32)>)| {
                (0..)
                    .zip(row)
                    .map(|(x, (text, width))| {
                        Word::new(text, Bounds::new(200 * x, 40 * y, width, 20), 0.99)
                    })
                    .filter(|word| !word.text.trim().is_empty())
                    .collect()
            };
            (0..).zip(rows).map(boxes).filter(|row: &Vec<Word>| !row.is_empty()).collect()
        },
    )
}

/// What the Arabic model can say of a line: words, names, numbers, and signs anywhere.
fn arabic() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        prop::sample::select(vec![
            " ", " ", " ", " ", "،", ",", ".", ":", "؟", "-", "+", "/", "%", "٪", "$", "#", "@",
            "(", ")", "[", "]", "«", "»", "://", "()", "GB", "ـ", "•", "# ", "// ", ".pdf", "pdf.",
        ])
        .prop_map(str::to_owned),
        "[ابتجدرسمن]{1,6}",
        "[ابتجدرسمن]{1,6}",
        "[\u{64b}-\u{652}]",
        "[٠-٩۰-۹]{1,4}",
        "[0-9]{1,4}",
        "[A-Za-z]{1,6}",
    ];
    prop::collection::vec(piece, 1..12).prop_map(|pieces| pieces.concat())
}

/// A box's words from the left, each with its share of the box.
fn words_of(word: &Word) -> Vec<(String, Bounds)> {
    let per = f64::from(word.bounds.width) / word.text.chars().count() as f64;
    let chars: Vec<char> = word.text.chars().collect();
    let mut from = 0;
    let mut out = Vec::new();
    for piece in chars.split(|c| c.is_whitespace()) {
        let to = from + piece.len();
        if !piece.is_empty() {
            let left = (f64::from(word.bounds.x) + per * from as f64).round() as i32;
            let right = (f64::from(word.bounds.x) + per * to as f64).round() as i32;
            let bounds = Bounds::new(left, word.bounds.y, (right - left).max(1), 20);
            out.push((piece.iter().collect(), bounds));
        }
        from = to + 1;
    }
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    #[test]
    fn a_page_with_no_arabic_is_read_as_it_was(page in page()) {
        let words: Vec<Word> = page.concat();
        let shaped = shape(words.clone());
        let lines: Vec<&str> =
            shaped.paragraphs.iter().flat_map(|p| &p.lines).map(|l| l.text.as_str()).collect();
        let joined: Vec<String> = page
            .iter()
            .map(|row| row.iter().map(|w| w.text.trim()).collect::<Vec<_>>().join(" "))
            .collect();
        prop_assert_eq!(lines, joined);

        let live = Page::new(&words);
        let placed: Vec<Vec<(String, Bounds)>> = live
            .lines
            .iter()
            .map(|line| line.words.iter().map(|w| (w.text.clone(), w.bounds)).collect())
            .collect();
        let expected: Vec<Vec<(String, Bounds)>> =
            page.iter().map(|row| row.iter().flat_map(words_of).collect()).collect();
        prop_assert_eq!(placed, expected);
    }

    /// Live text has the words of the text capture in the same order, whatever the page, and
    /// each has a place of its own inside of its line: none lies on another.
    #[test]
    fn live_text_reads_a_page_as_a_text_capture_does(
        rows in prop::collection::vec(
            prop::collection::vec((arabic(), 0..60_i32, 40..140_i32), 1..4),
            1..5,
        ),
    ) {
        let boxes = |(y, row): (i32, Vec<(String, i32, i32)>)| -> Vec<Word> {
            (0..)
                .zip(row)
                .map(|(x, (text, from, width))| {
                    Word::new(text, Bounds::new(200 * x + from, 40 * y, width, 20), 0.99)
                })
                .collect()
        };
        let words: Vec<Word> = (0..).zip(rows).flat_map(boxes).collect();
        let live = Page::new(&words);
        let read: Vec<String> = live
            .lines
            .iter()
            .map(|line| line.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "))
            .collect();
        let shaped = shape(words);
        // White space of any width between two words is one space in live text.
        let captured: Vec<String> = shaped
            .paragraphs
            .iter()
            .flat_map(|p| &p.lines)
            .map(|line| line.text.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        prop_assert_eq!(read, captured);

        for line in &live.lines {
            let mut places: Vec<Bounds> = line.words.iter().map(|w| w.bounds).collect();
            places.sort_by_key(Bounds::left);
            prop_assert!(places.iter().all(|b| line.bounds.left() <= b.left()));
            prop_assert!(places.iter().all(|b| b.right() <= line.bounds.right()));
            prop_assert!(places.windows(2).all(|two| two[0].right() <= two[1].left()));
        }
    }
}

/// A link is one in both, though the model left out the space before it.
#[test]
fn a_link_on_a_line_of_arabic_is_the_same_in_live_text_and_a_text_capture() {
    let words = [Word::new("https://example.org/aاوروز", Bounds::new(0, 0, 260, 20), 0.99)];
    let text = shape(words.to_vec()).text(Breaks::Keep);
    assert_eq!(text, "زوروا https://example.org/a");
    let captured: Vec<String> = links(&text).into_iter().map(|link| link.target).collect();
    let live: Vec<String> = Page::new(&words).links.into_iter().map(|link| link.target).collect();
    assert_eq!(
        (captured, live),
        (vec!["https://example.org/a".into()], vec!["https://example.org/a".into()])
    );
}

/// What is covered on a line of Arabic is covered by its place from the left: with a Latin
/// letter in every Arabic one's stead the same places are covered.
#[test]
fn what_is_not_for_sharing_is_covered_where_the_picture_has_it() {
    let covered = |text: &str| find(&[Word::new(text, Bounds::new(100, 10, 320, 20), 0.99)]);
    let latin = |c: char| if ('\u{600}'..='\u{6ff}').contains(&c) { 'x' } else { c };
    for (text, kind) in [
        ("ًاركش .anna@example.org :انلسار", Kind::Email),
        ("نآلا +41 22 555 12 34 ىلع لصتا", Kind::Phone),
        ("مداخلا 192.168.1.20 بيجتسي ال", Kind::Ip),
    ] {
        let found = covered(text);
        assert_eq!(found, covered(&text.chars().map(latin).collect::<String>()), "{text}");
        assert_eq!(found.iter().map(|f| f.kind).collect::<Vec<_>>(), [kind], "{text}");
    }
    // The address, and the full stop that stands against it, are characters 7 to 23 of 31.
    // Half a character more is covered on either side.
    let bounds = covered("ًاركش .anna@example.org :انلسار")[0].bounds;
    assert_eq!((bounds.left(), bounds.right()), (156, 343));
}
