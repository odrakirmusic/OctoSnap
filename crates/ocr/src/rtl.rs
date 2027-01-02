// SPDX-License-Identifier: GPL-3.0-or-later

//! A line of Arabic put into the order it is read (D220).
//!
//! The model says what it sees from left to right, whatever the script, so a line of
//! Arabic, Persian or Urdu comes out of it backwards: `.حيحص اذه ،معن` where the picture
//! says `نعم، هذا صحيح.`. [`Word::text`](crate::Word::text) stays that way, because
//! [`crate::sensitive`] places what it covers by counting a box's characters from the left.
//! What a person copies, selects or searches for is turned round here first.
//!
//! An app lays such a line out by the Unicode bidirectional algorithm, UAX #9, and this
//! runs it backwards; W2, N0 and the like below are the algorithm's own rules. The line is
//! reversed, and what the algorithm had left running from left to right is put back as it
//! stood: names in Latin letters, addresses and numbers. Whether the line ran from the right
//! at all is for [`crate::direction`] to say, which sees the page it is on.
//!
//! The picture does not always tell. On a line that runs from right to left `16 char` and
//! `char 16` look the same, and of two such texts the likelier is taken. Of 17,546 lines from
//! desktop programs' translations into seven languages, laid out from the right by fribidi,
//! 17,471 come back as they were written, and all but seven of the others look on the screen
//! as what comes back does.

use std::ops::Range;

/// Characters in the order they are read, each with its place counted from the left.
pub(crate) type Characters = Vec<(usize, char)>;

/// What a character is to the algorithm: its class there, of which there are more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// AL.
    Arabic,
    /// L, a letter of any other script. The one alphabet that has the Arabic letters has
    /// Latin and Greek ones beside them.
    Latin,
    /// EN: a European digit, or a Persian one.
    Digit,
    /// AN: a digit as Arabic has them.
    ArabicDigit,
    /// ES.
    Sign,
    /// CS: what can stand between two digits.
    Separator,
    /// ET: what can stand beside a number.
    Terminator,
    /// NSM: a vowel sign, or another mark on a letter.
    Mark,
    /// WS and ON: everything else.
    Neutral,
}

impl Class {
    pub(crate) const fn is_letter(self) -> bool {
        matches!(self, Self::Arabic | Self::Latin)
    }

    /// Arabic digits are, on any line: `٠٧٩-١٢٣` is laid out from right to left, group by
    /// group, even with no letter near it.
    pub(crate) const fn is_arabic(self) -> bool {
        matches!(self, Self::Arabic | Self::ArabicDigit)
    }
}

pub(crate) fn class(c: char) -> Class {
    match c {
        '\u{610}'..='\u{61a}'
        | '\u{64b}'..='\u{65f}'
        | '\u{670}'
        | '\u{6d6}'..='\u{6dc}'
        | '\u{6df}'..='\u{6e4}'
        | '\u{6e7}'
        | '\u{6e8}'
        | '\u{6ea}'..='\u{6ed}' => Class::Mark,
        '0'..='9' | '۰'..='۹' | '¹' | '²' | '³' => Class::Digit,
        '٠'..='٩' => Class::ArabicDigit,
        '+' | '-' | '−' => Class::Sign,
        '.' | ',' | '،' | '٫' | '٬' | ':' | '/' => Class::Separator,
        '#' | '%' | '٪' | '‰' | '°' | '±' | '′' | '″' | '$' | '¢'..='¥' | '₠'..='\u{20cf}' => {
            Class::Terminator
        }
        // The model's alphabet has letters of these blocks and of no other.
        '\u{600}'..='\u{6ff}' | '\u{750}'..='\u{77f}' | '\u{fb50}'..='\u{fdff}' => Class::Arabic,
        c if c.is_alphabetic() => Class::Latin,
        _ => Class::Neutral,
    }
}

/// The class of each character, a mark having its letter's (W1). The model says a mark
/// before the letter it is on, on its left, so it comes after it once the line is turned.
pub(crate) fn classes(text: &[char]) -> Vec<Class> {
    let mut classes: Vec<Class> = text.iter().copied().map(class).collect();
    for at in (0..text.len()).rev() {
        if classes[at] == Class::Mark {
            classes[at] = classes.get(at + 1).copied().unwrap_or(Class::Neutral);
        }
    }
    // `ـ` makes the stroke between two letters longer. Where it touches none it is what the
    // model takes a dash for, and a dash alone is what an empty cell of a table has.
    let mut from = 0;
    for run in text.chunk_by(|a, b| (*a == 'ـ') == (*b == 'ـ')) {
        let to = from + run.len();
        let beside = [from.checked_sub(1).map(|at| classes[at]), classes.get(to).copied()];
        if run[0] == 'ـ' && !beside.contains(&Some(Class::Arabic)) {
            classes[from..to].fill(Class::Neutral);
        }
        from = to;
    }
    classes
}

/// What a right-to-left line shows for a character: brackets and their like face the other
/// way there, and the model says what it sees.
pub(crate) const fn mirrored(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        '≤' => '≥',
        '≥' => '≤',
        c => c,
    }
}

/// The other half of each bracket that has one (BD16).
fn partners(text: &[char]) -> Vec<Option<usize>> {
    let mut partners = vec![None; text.len()];
    let mut open: Vec<usize> = Vec::new();
    for (at, &c) in text.iter().enumerate() {
        if matches!(c, '(' | '[' | '{') {
            open.push(at);
        } else if matches!(c, ')' | ']' | '}')
            && let Some(depth) = open.iter().rposition(|&other| text[other] == mirrored(c))
        {
            partners[at] = Some(open[depth]);
            partners[open[depth]] = Some(at);
            open.truncate(depth);
        }
    }
    partners
}

/// A text that runs from right to left, in the order it is read.
pub(crate) fn right_to_left(text: &[char]) -> Characters {
    let mut classes = classes(text);
    telephone_numbers(text, &mut classes);
    latin(text, &mut classes);
    numbers(text, &mut classes);
    // What is a letter or a digit now ran from left to right, and goes back in one piece
    // with those it touches (L2).
    let kept = |class: &&Class| matches!(class, Class::Latin | Class::Digit | Class::ArabicDigit);
    let mut read = Vec::with_capacity(text.len());
    let mut end = text.len();
    while end > 0 {
        let start = end - classes[..end].iter().rev().take_while(kept).count();
        read.extend((start..end).map(|at| (at, text[at])));
        end = start;
        if end > 0 {
            end -= 1;
            read.push((end, mirrored(text[end])));
        }
    }
    read
}

/// A text that runs from left to right, in the order it is read: what lies between two
/// Latin letters is turned from the first Arabic one in it to the last.
///
/// At an end of the text a number goes with it. `50.1 رادصإلا` is how such a line shows both
/// `الإصدار 50.1` and `50.1 الإصدار`, and the first is what was written 103 times of 168 in
/// the translations of desktop programs, and 88 of 112 in prose. A number on the right of
/// the Arabic is its first word: a wrapped line can begin with one.
pub(crate) fn left_to_right(text: &[char]) -> Characters {
    let mut classes = classes(text);
    let partners = partners(text);
    // Brackets with a Latin letter in them run as the line does, and so do those that stand
    // against one, as in `print("ابحرم")` (N0).
    for (at, other) in partners.iter().enumerate() {
        if let Some(other) = other.filter(|&other| other > at)
            && (classes[at..other].contains(&Class::Latin)
                || at > 0 && classes[at - 1] == Class::Latin)
        {
            classes[at] = Class::Latin;
            classes[other] = Class::Latin;
        }
    }
    let mut read = Vec::with_capacity(text.len());
    let mut from = 0;
    while from < text.len() {
        let to = (from..text.len()).find(|&at| classes[at] == Class::Latin).unwrap_or(text.len());
        let arabic = |at: &usize| classes[*at].is_arabic();
        if let (Some(first), Some(last)) = ((from..to).find(arabic), (from..to).rfind(arabic)) {
            let part = with_brackets(first..last + 1, from..to, &partners);
            let start = if from == 0 { first_number(text, part.start) } else { part.start };
            let end = if to == text.len() { last_number(text, part.end) } else { part.end };
            read.extend((from..start).map(|at| (at, text[at])));
            let turned = right_to_left(&text[start..end]);
            read.extend(turned.into_iter().map(|(at, c)| (start + at, c)));
            from = end;
        }
        // Up to the Latin letter and with it, for the next part to begin after it.
        let next = text.len().min(to + 1);
        read.extend((from..next).map(|at| (at, text[at])));
        from = next;
    }
    read
}

/// Whether an Arabic text goes on with a number behind this, its space or a digit of it: the
/// model leaves out spaces, and `واجب1` has none.
fn beside(c: char) -> bool {
    c.is_whitespace() || c.is_numeric()
}

/// Where an Arabic text begins that a line from the left begins with, when the number that
/// stands before `start` is its last word. Not a list's own number: `1. ةمئاقلا`.
fn first_number(text: &[char], start: usize) -> usize {
    let digits = text[..start].iter().take_while(|c| c.is_numeric()).count();
    let item = matches!(text[digits..], ['.' | ')' | '-', ' ', ..]) && (1..=3).contains(&digits);
    let from = if item { digits + 2 } else { 0 };
    if start <= from || !beside(text[start - 1]) {
        return start;
    }
    let bracket = |at: usize| text[at] == '(' && text[at..start].contains(&')');
    let begins = |at: &usize| text[*at].is_numeric() || bracket(*at);
    (from..start)
        .find(begins)
        .filter(|&at| text[at..start].iter().any(|c| c.is_numeric()))
        .unwrap_or(start)
}

/// Where an Arabic text ends that a line from the left ends with, when the number that
/// stands after `end` is its first word.
fn last_number(text: &[char], end: usize) -> usize {
    if !text.get(end).is_some_and(|c| beside(*c)) {
        return end;
    }
    (end..text.len()).rfind(|&at| text[at].is_numeric()).map_or(end, |last| last + 1)
}

/// A part of a text with the brackets beside it, inside of `within`, whose other half is in
/// it.
fn with_brackets(
    part: Range<usize>,
    within: Range<usize>,
    partners: &[Option<usize>],
) -> Range<usize> {
    let of_it = |at: &usize| partners[*at].is_some_and(|other| part.contains(&other));
    let start = (within.start..part.start).find(of_it).unwrap_or(part.start);
    let end = (part.end..within.end).rfind(of_it).map_or(part.end, |last| last + 1);
    start..end
}

/// What the name of a file ends in.
const EXTENSIONS: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "csv",
    "md", "html", "htm", "xml", "json", "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "heic",
    "mp3", "mp4", "m4a", "wav", "ogg", "flac", "mkv", "avi", "mov", "webm", "zip", "rar", "7z",
    "gz", "iso", "apk", "exe", "epub", "srt",
];

/// How long the word is that a text begins with, if it is what the name of a file ends in.
pub(crate) fn extension(text: &[char]) -> Option<usize> {
    let word: String = text.iter().take_while(|c| c.is_ascii_alphanumeric()).collect();
    EXTENSIONS.contains(&word.to_ascii_lowercase().as_str()).then_some(word.len())
}

/// The same for one with its full stop and the end of the name behind it, as a line from the
/// right shows `محاضرة 3.pdf`: `pdf.3 ةرضاحم`. The number and the extension look like one
/// name there, and are two.
pub(crate) fn extension_first(text: &[char]) -> Option<usize> {
    extension(text).filter(|&end| matches!(text[end..], ['.', c, ..] if !c.is_whitespace()))
}

/// Finds what ran from left to right for its Latin letters, and makes all of it Latin: in
/// each stretch with nothing Arabic in it, from the first letter or digit to the last, with
/// what stands between them (W7, N1).
fn latin(text: &[char], classes: &mut [Class]) {
    let partners = partners(text);
    let breaks = breaks(text, classes, &partners);
    let mut from = 0;
    while from < text.len() {
        let to = (from..text.len()).find(|&at| breaks[at]).unwrap_or(text.len());
        let solid = |at: &usize| matches!(classes[*at], Class::Latin | Class::Digit);
        if classes[from..to].contains(&Class::Latin)
            && let (Some(first), Some(last)) = ((from..to).find(solid), (from..to).rfind(solid))
        {
            let end = unit(text, classes, first..last + 1)
                .or_else(|| {
                    let end = first + extension_first(&text[first..=last])?;
                    (!classes[end..=last].contains(&Class::Latin)).then_some(end)
                })
                .unwrap_or(last + 1);
            let name = with_signs(text, classes, first..end);
            classes[with_brackets(name, from..to, &partners)].fill(Class::Latin);
        }
        from = to + 1;
    }
}

/// Where a stretch that ran from left to right cannot go on.
fn breaks(text: &[char], classes: &[Class], partners: &[Option<usize>]) -> Vec<bool> {
    let mut breaks: Vec<bool> = classes.iter().map(|class| class.is_arabic()).collect();
    // Whether the stretch has a Latin letter so far.
    let mut latin = false;
    for at in 0..text.len() {
        // A comma against what is on its right follows that, and what is on its left comes
        // after both: `HTTP ،UDP` is `UDP، HTTP`. So does what stands against a number that
        // the line or its Latin part begins with: `Firefox .1` is `1. Firefox`. Only at the
        // line's beginning for a dash, or `kill -9` would be `9- kill`.
        let digits = text[at + 1..].iter().take_while(|c| c.is_numeric()).count();
        let mut beyond = at + 1 + digits;
        let follows = match text[at] {
            ',' | '،' => text.get(at + 1).is_some_and(|c| !c.is_whitespace()),
            '-' | '(' => digits > 0 && beyond == text.len(),
            '.' | ':' => {
                beyond += text[beyond..].iter().take_while(|c| !c.is_alphanumeric()).count();
                digits > 0 && breaks.get(beyond).is_none_or(|broken| *broken)
            }
            _ => false,
        };
        breaks[at] |= follows && at > 0 && text[at - 1].is_whitespace();
        // Brackets run as what they hold does if that is Arabic. If it is Latin they run
        // as it does only after another Latin letter (N0).
        if let Some(other) = partners[at].filter(|&other| other > at) {
            let held = &classes[at + 1..other];
            let foreign = held.iter().any(|class| matches!(class, Class::Latin | Class::Digit));
            if held.iter().any(|class| class.is_arabic()) || foreign && !latin {
                breaks[at] = true;
                breaks[other] = true;
            }
        }
        latin = !breaks[at] && (latin || classes[at] == Class::Latin);
    }
    breaks
}

/// What a number is followed by on a screen, in small letters.
const UNITS: &[&str] = &[
    "kb", "mb", "gb", "tb", "kib", "mib", "gib", "tib", "kb/s", "mb/s", "gb/s", "kbps", "mbps",
    "gbps", "hz", "khz", "mhz", "ghz", "ms", "min", "am", "pm", "fps", "px", "dpi", "mm", "cm",
    "km", "kg", "db", "mah", "c°", "f°",
];

/// Where a name ends that starts with a unit and whose last word is a number, which is not
/// part of it then: `GB DDR5 16` is `16 GB DDR5`.
fn unit(text: &[char], classes: &[Class], name: Range<usize>) -> Option<usize> {
    let word: String = text[name.clone()]
        .iter()
        .take_while(|c| !c.is_whitespace() && !c.is_numeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if !UNITS.contains(&word.as_str()) {
        return None;
    }
    let gap = |c: &char| matches!(c, ' ' | '°');
    let number = name.clone().rfind(|&at| gap(&text[at]))? + 1;
    let end = name.clone().take_while(|&at| at < number).filter(|&at| !gap(&text[at])).last()? + 1;
    (!classes[number..name.end].contains(&Class::Latin)).then_some(end)
}

/// Whether the first name in a text starts with a unit and ends in a number.
pub(crate) fn unit_first(text: &[char], classes: &[Class]) -> bool {
    let to = classes.iter().position(|class| class.is_arabic()).unwrap_or(text.len());
    let solid = |at: &usize| matches!(classes[*at], Class::Latin | Class::Digit);
    let name = (0..to).find(solid).zip((0..to).rfind(solid));
    name.is_some_and(|(first, last)| unit(text, classes, first..last + 1).is_some())
}

/// A name with the signs beside it that are part of it.
///
/// An app that sets a name apart from its line, as pages do with `<bdi>` and `dir="ltr"`,
/// shows them where they belong. One that does not shows them at the name's other end,
/// where they are read in their turn. The sign itself tells the two apart, because nothing
/// is called `octosnap@`, `help--` or `()main`.
fn with_signs(text: &[char], classes: &[Class], name: Range<usize>) -> Range<usize> {
    let word = &text[name.clone()];
    let before = match &text[..name.start] {
        [.., '-', '-'] | [.., '~', '/'] | [.., ' ', '.', '/'] => 2,
        // `/etc/fstab`, and neither `/example.org` nor `/https:`, which end with theirs. A
        // full stop before it at the line's left end is the sentence's.
        ['/'] | ['.', '/'] | [.., ' ' | '(', '/']
            if word
                .iter()
                .find(|c| !c.is_alphanumeric() && !matches!(c, '_' | '-'))
                .is_none_or(|c| matches!(c, '/' | ' ')) =>
        {
            1
        }
        // A name of one letter leaves it: `C#` shows as `#C`.
        [.., '#' | '@'] if word.get(1).is_some_and(|c| c.is_alphanumeric()) => 1,
        [.., '$' | '€' | '£' | '+' | '-' | '−'] if classes[name.start] == Class::Digit => 1,
        _ => 0,
    };
    let last = word.rsplit(|c| c.is_whitespace()).next().unwrap_or_default();
    let after = match &text[name.end..] {
        ['(', ')', ..] | ['+', '+', ..] => 2,
        ['+', ..] => 1,
        ['#', ..] if last.len() == 1 => 1,
        ['/', ..] if last.windows(3).any(|three| three == [':', '/', '/']) => 1,
        // W5.
        [c, ..]
            if class(*c) == Class::Terminator && last.last().is_some_and(|c| c.is_numeric()) =>
        {
            1
        }
        _ => 0,
    };
    name.start - before..name.end + after
}

/// Keeps a telephone number that stands from left to right as it stands.
///
/// After an Arabic letter the algorithm lays `079-123-4567` out as `4567-123-079`. That is
/// what an app shows that does nothing about it, and [`numbers`] turns it round. Many a page
/// does something about it, and sets its numbers apart from left to right. Such a number
/// has its `+`, or the zero it is dialled with, at its left end.
fn telephone_numbers(text: &[char], classes: &mut [Class]) {
    let partners = partners(text);
    let digit = |at: &usize| text[*at].is_numeric();
    let zero = |at: usize| matches!(text[at], '0' | '٠' | '۰');
    let bracket = |at: usize| matches!(text[at], '(' | ')');
    let mut from = 0;
    while let Some(first) = (from..text.len()).find(digit) {
        // Groups of digits with one character between them, or with a bracket and another.
        let (mut group, mut last) = (first, first);
        while let Some(next) = (last + 1..text.len().min(last + 4)).find(digit)
            && (next < last + 3 || bracket(last + 1) || bracket(last + 2))
        {
            if next > last + 1 {
                group = next;
            }
            last = next;
        }
        from = last + 1;
        let number = &text[first..from];
        let plus = first > 0 && text[first - 1] == '+';
        // The time and the date of a file's name are fourteen digits: `05-45-10 31-12-2026`.
        let groups: Vec<usize> = number.split(|c| !c.is_numeric()).map(<[char]>::len).collect();
        let date = groups.windows(3).any(|three| matches!(three, [2, 2, 4] | [4, 2, 2]));
        // Nine digits at least, because a date has eight.
        if !date
            && (plus || zero(first) && !zero(group))
            && (9..=15).contains(&number.iter().filter(|c| c.is_numeric()).count())
            && number.iter().all(|c| c.is_numeric() || matches!(c, ' ' | '-' | '.' | '(' | ')'))
        {
            let number = with_brackets(first - usize::from(plus)..from, 0..from, &partners);
            classes[number].fill(Class::Digit);
        }
    }
}

/// Finds what is laid out as one number, and makes all of it digits.
fn numbers(text: &[char], classes: &mut [Class]) {
    // The model takes most Persian digits for the Arabic ones, which look like them. The
    // sign on its right tells that `٥٠٪` is Persian: an Arabic number has it on its left.
    for at in 1..text.len() {
        if matches!(text[at], '%' | '٪') && classes[at - 1] == Class::ArabicDigit {
            classes[at] = Class::ArabicDigit;
        }
    }
    // W2, as the line is read: after an Arabic letter any digit is laid out as an Arabic one.
    let mut arabic = false;
    for class in classes.iter_mut().rev() {
        match class {
            Class::Arabic => arabic = true,
            Class::Latin => arabic = false,
            Class::Digit if arabic => *class = Class::ArabicDigit,
            _ => {}
        }
    }
    // W4. A plus or a minus holds two European numbers together and no Arabic ones.
    for at in 1..text.len().saturating_sub(1) {
        let (left, right) = (classes[at - 1], classes[at + 1]);
        let holds = match classes[at] {
            Class::Separator => matches!(left, Class::Digit | Class::ArabicDigit),
            Class::Sign => left == Class::Digit,
            _ => false,
        };
        if holds && left == right {
            classes[at] = left;
        }
    }
    // W5, on either side of a European number.
    for at in 1..text.len() {
        if classes[at] == Class::Terminator && classes[at - 1] == Class::Digit {
            classes[at] = Class::Digit;
        }
    }
    for at in (1..text.len()).rev() {
        if classes[at - 1] == Class::Terminator && classes[at] == Class::Digit {
            classes[at - 1] = Class::Digit;
        }
    }
}

/// The words of a text that was turned: what white space separates in the order it is read,
/// and what the model left the space out of.
///
/// It leaves out the one between Arabic and a name in Latin letters now and then, as after
/// `زوروا` in `www.example.orgاوروز`, and an address that hangs on a word is no link. The two
/// touch when they are read and stand apart in the picture, which nothing that was written as
/// one word does but a name with a prefix: `وLinux`, `الـPDF`. Only a name of three characters
/// or more is parted, because the model takes some `ا` for an `l` and would have `نجاح` cut at
/// it. On 208 pages that mended 15 rows and spoiled 9, and parting at any letter 42 and 47.
pub(crate) fn words(read: &[(usize, char)]) -> Vec<Characters> {
    let name = |c: &&(usize, char)| c.1.is_alphanumeric() && class(c.1) != Class::Arabic;
    let mut words = Vec::new();
    for piece in read.split(|(_, c)| c.is_whitespace()).filter(|piece| !piece.is_empty()) {
        let mut from = 0;
        for at in 1..piece.len() {
            let (before, after) = piece.split_at(at);
            let ((left, a), (right, b)) = (before[at - 1], after[0]);
            let apart = left.abs_diff(right) > 1 && a.is_alphanumeric() && b.is_alphanumeric();
            let prefix = a == 'ـ' || at - from == 1 && class(a) == Class::Arabic;
            let long = before.iter().rev().take_while(name).count() > 2
                || after.iter().take_while(name).count() > 2;
            if apart && long && !prefix {
                words.push(piece[from..at].to_vec());
                from = at;
            }
        }
        words.push(piece[from..].to_vec());
    }
    words
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// What the screen shows of a line that runs from right to left, from its left end to
    /// its right one, and what was written: fribidi, which lays the lines out in GTK, made
    /// the one of the other.
    const FROM_THE_RIGHT: &[(&str, &str)] = &[
        // Words and stops.
        (".حيحص اذه ،معن", "نعم، هذا صحيح."),
        ("؟ةعباتملا ديرت له", "هل تريد المتابعة؟"),
        ("؟تسا تسرد نیا ایآ", "آیا این درست است؟"),
        ("۔ےہ تسرد ہی ،ںاہ", "ہاں، یہ درست ہے۔"),
        // Names in Latin letters, with what belongs to them.
        ("Firefox وأ Google Chrome حفصتم مدختسا", "استخدم متصفح Google Chrome أو Firefox"),
        (".ةشاشلا طاقتلال قيبطت وه OctoSnap", "OctoSnap هو تطبيق لالتقاط الشاشة."),
        (".حاجنب Ubuntu 26.04 LTS تيبثت مت", "تم تثبيت Ubuntu 26.04 LTS بنجاح."),
        (".support@example.com :انلسار", "راسلنا: support@example.com."),
        ("ديزملل /https://example.org/docs عقوملا رز", "زر الموقع https://example.org/docs/ للمزيد"),
        ("دوجوم ريغ usr/share/locale/ راسملا", "المسار /usr/share/locale غير موجود"),
        ("قصلل Ctrl+Shift+V ىلع طغضا", "اضغط على Ctrl+Shift+V للصق"),
        ("#C ةغل نم عرسأ ++C ةغل", "لغة C++ أسرع من لغة C#"),
        (
            "https://example.org/?q=1&lang=ar#top :طبارلا",
            "الرابط: https://example.org/?q=1&lang=ar#top",
        ),
        ("PDF, PNG, JPEG :غيصلا", "الصيغ: PDF, PNG, JPEG"),
        // Brackets, whose shapes a right-to-left line mirrors.
        ("ملاعلاب «ابحرم»", "«مرحبا» بالعالم"),
        ("ًالوأ :اذه أرقا [ةظحالم]", "[ملاحظة] اقرأ هذا: أولاً"),
        ("(رثكأ وأ) 20 ىلإ 10 نم", "من 10 إلى 20 (أو أكثر)"),
        ("نآلا حاتم GNOME نم (2026) رادصإلا", "الإصدار (2026) من GNOME متاح الآن"),
        ("زهاج Mozilla Firefox 128.0 (64-bit) حفصتم", "متصفح Mozilla Firefox 128.0 (64-bit) جاهز"),
        (".درادن دوجو (report.pdf) هدنورپ نیا", "این پرونده (report.pdf) وجود ندارد."),
        ("(EAL2) 2 مييقتلا ىوتسم", "مستوى التقييم 2 (EAL2)"),
        ("حوتفم SSH (22 مقر) ذفنملا", "المنفذ (رقم 22) SSH مفتوح"),
        ("فقوتف x < 10 ناك اذإ", "إذا كان x < 10 فتوقف"),
        ("20 < وأ 10 > ةميقلا", "القيمة < 10 أو > 20"),
        ("20 ≤ وأ 10 ≥ ةميقلا", "القيمة ≤ 10 أو ≥ 20"),
        ("طقف {ب ،أ} ميقلا", "القيم {أ، ب} فقط"),
        ("ريصق ‹سابتقا›", "‹اقتباس› قصير"),
        // Numbers, their signs and what they count.
        ("رالود 1,250.00 :رعسلا", "السعر: 1,250.00 دولار"),
        ("طقف 50$ رعسلا", "السعر $50 فقط"),
        ("طقف $50", "$50 فقط"),
        ("مويلا مصخ 50%", "50% خصم اليوم"),
        ("!%70 ىتح رّفو", "وفّر حتى 70%!"),
        ("ةليللا °5- ةرارحلا ةجرد", "درجة الحرارة -5° الليلة"),
        ("1− ىلإ 5− نم", "من −5 إلى −1"),
        ("31/12/2026 خيرات", "تاريخ 31/12/2026"),
        ("01-12-2026 خيراتب", "بتاريخ 2026-12-01"),
        ("08:05 01-12-2026 خيراتلا", "التاريخ 2026-12-01 08:05"),
        ("17:30-09:00 نم", "من 09:00-17:30"),
        ("ةحفص 10−12", "10−12 صفحة"),
        ("ةحاتم 2026-12-31 (GNOME) ةخسن", "نسخة (GNOME) 2026-12-31 متاحة"),
        ("يئاهنلا دعوملا وه 2026-12-31", "2026-12-31 هو الموعد النهائي"),
        ("ةدوجوم ريغ ةحفصلا :404 أطخ", "خطأ 404: الصفحة غير موجودة"),
        ("نآلا CPU 50% مادختسا", "استخدام CPU 50% الآن"),
        ("GB 512 نم GB 120 ةحاسملا", "المساحة 120 GB من 512 GB"),
        ("GB / 8 GB 3 مدختسملا", "المستخدم 3 GB / 8 GB"),
        ("مويلا C°25 ةرارحلا ةجرد", "درجة الحرارة 25°C اليوم"),
        ("GHz 2.4 ددرتلا", "التردد 2.4 GHz"),
        ("GB DDR5 16 ةركاذلا", "الذاكرة 16 GB DDR5"),
        // Names of files, whose number and extension look like one name.
        ("pdf.3 ةرضاحم", "محاضرة 3.pdf"),
        ("docx.1بجاو", "واجب1.docx"),
        ("pdf.(1) فلم", "ملف (1).pdf"),
        ("png.12-45-10 31-12-2026 نم ةشاش ةطقل", "لقطة شاشة من 2026-12-31 10-45-12.png"),
        ("نآلا report.pdf حتفا", "افتح report.pdf الآن"),
        ("ةديدجلا v2.0.tar.gz ةخسن", "نسخة v2.0.tar.gz الجديدة"),
        // Persian digits run as European ones do, and Arabic ones from the right at a minus.
        ("رتمک ٪۵۰ تمیق", "قیمت ۵۰٪ کمتر"),
        ("فیفخت ۵۰٪", "۵۰٪ تخفیف"),
        ("۱۴۰۵/۱۰/۱۰ خیرات", "تاریخ ۱۴۰۵/۱۰/۱۰"),
        ("طقف ٪٥٠ رعسلا", "السعر ٥٠٪ فقط"),
        ("رالود ٣٫٥ رعسلا", "السعر ٣٫٥ دولار"),
        ("٤٥٦٧-١٢٣-٠٧٩ فتاهلا", "الهاتف ٠٧٩-١٢٣-٤٥٦٧"),
        ("٣١-١٢-٢٠٢٦", "٢٠٢٦-١٢-٣١"),
        ("حاتم ١٠ Windows ماظن", "نظام Windows ١٠ متاح"),
        // Telephone numbers, turned round by an app that does nothing about them.
        ("4567-123-079 فتاهلا مقر", "رقم الهاتف 079-123-4567"),
        ("0456-123-079 فتاهلا مقر", "رقم الهاتف 079-123-0456"),
        ("34 12 555 22 41+ :فتاه", "هاتف: +41 22 555 12 34"),
        ("يمقر وه 079-123-4567", "079-123-4567 هو رقمي"),
        // Neither is one, for all the digits and the zero on the left.
        ("05-45-10 ةعاسلا", "الساعة 10-45-05"),
        ("05-45-10 31-12-2026 نم ةطقل", "لقطة من 2026-12-31 10-45-05"),
        ("۱۲۳۴۵۶۷۸-۰۲۱ :نفلت", "تلفن: ۰۲۱-۱۲۳۴۵۶۷۸"),
        // Numbered items.
        ("قيبطتلا حتفا .1", "1. افتح التطبيق"),
        ("عيرس حفصتم Firefox .1", "1. Firefox متصفح سريع"),
        ("Google نم حفصتم Chrome -2", "2- Chrome متصفح من Google"),
        ("رح ليغشت ماظن Linux (3", "3) Linux نظام تشغيل حر"),
        ("Linux :1 ةوطخلا", "الخطوة 1: Linux"),
        ("ةيلمعلا ءاهنإل kill -9 1234 مدختسا", "استخدم kill -9 1234 لإنهاء العملية"),
        // A mark follows the letter it is on.
        ("ٌلوُسَر ٌدَّمَحُم", "مُحَمَّدٌ رَسُولٌ"),
        (".معن ؟اًّقح", "حقًّا؟ نعم."),
        // A stroke in a word, and one alone, which is a dash the model took for it.
        ("ديدج ـ باـتك", "كتـاب ـ جديد"),
        // A letter of another language that is written with these.
        ("12-10 ݣ فرح", "حرف ݣ 10-12"),
        // A list of names runs from the left by itself.
        ("طقف JPEG و PDF، PNG", "PDF، PNG و JPEG فقط"),
    ];

    /// The same with the name or the number set apart from its line (`<bdi>`, `dir="ltr"`).
    const SET_APART: &[(&str, &str)] = &[
        ("+962 79 123 4567 :فتاهلا", "الهاتف: +962 79 123 4567"),
        ("زجحلل 079 123 4567 فتاه", "هاتف 079 123 4567 للحجز"),
        ("(+962) 79-123-4567 :فتاهلا", "الهاتف: (+962) 79-123-4567"),
        ("+962791234567 :فتاهلا", "الهاتف: +962791234567"),
        ("۰۲۱-۱۲۳۴۵۶۷۸ :نفلت", "تلفن: ۰۲۱-۱۲۳۴۵۶۷۸"),
        ("عقوملا ىلع @octosnap انعبات", "تابعنا @octosnap على الموقع"),
        ("جئار #OpenSource مسولا", "الوسم #OpenSource رائج"),
        ("بولطم --no-sandbox رايخلا", "الخيار --no-sandbox مطلوب"),
        ("طقف $5 USD رعسلا", "السعر $5 USD فقط"),
        ("اًبيرقت 3.5 GB مجحلا", "الحجم 3.5 GB تقريبًا"),
        ("ةعيرس C++ ةغل", "لغة C++ سريعة"),
        ("نآلا Disney+ يف كرتشا", "اشترك في Disney+ الآن"),
        ("ةلهس C# ةغل", "لغة C# سهلة"),
        ("لمعت main() ةلادلا", "الدالة main() تعمل"),
        ("دوجوم /home/anna/Documents راسملا", "المسار /home/anna/Documents موجود"),
        ("دوجوم ~/Pictures راسملا", "المسار ~/Pictures موجود"),
        ("ديفم ./run.sh رمألا", "الأمر ./run.sh مفيد"),
        ("حاتم https://example.org/ عقوملا", "الموقع https://example.org/ متاح"),
        ("كيلإ Anna K. (anna@example.org) نم", "من Anna K. (anna@example.org) إليك"),
        ("JPEG ،PNG ،PDF :غيصلا", "الصيغ: PDF، PNG، JPEG"),
    ];

    /// The same on a line that runs from left to right.
    const FROM_THE_LEFT: &[(&str, &str)] = &[
        ("Name: دمحأ دمحم", "Name: محمد أحمد"),
        ("Error 404: ةدوجوم ريغ ةحفصلا", "Error 404: الصفحة غير موجودة"),
        ("Open لوألا فلملا now", "Open الملف الأول now"),
        ("The word (مالس) means peace.", "The word (سلام) means peace."),
        ("Title: «ءايزيفلا باتك»", "Title: «كتاب الفيزياء»"),
        ("Total: ١٢٣-٠٧٩ units", "Total: ٠٧٩-١٢٣ units"),
        ("Open فلم (ةخسن beta) now", "Open ملف (نسخة beta) now"),
        ("Meet (ميلس وبأ) دمحم today", "Meet محمد (أبو سليم) today"),
        ("Thanks: ًاركش, all", "Thanks: شكراً, all"),
        ("حيحص اذه ،معن.", "نعم، هذا صحيح."),
        ("ةغل ربتعت Python تاغللا لهسأ نم.", "تعتبر لغة Python من أسهل اللغات."),
        ("3 ةرضاحم.pdf", "محاضرة 3.pdf"),
        ("12-45-10 31-12-2026 نم ةشاش ةطقل.png", "لقطة شاشة من 2026-12-31 10-45-12.png"),
        // A number at an end of the line goes with the Arabic beside it, unless it is a list's.
        ("50.1 رادصإلا", "الإصدار 50.1"),
        ("(3) مييقتلا ىوتسم", "مستوى التقييم (3)"),
        ("1. 3 فلملا حتفا", "1. افتح الملف 3"),
        // The second line of `صدر في عام 2026 الإصدار الجديد`.
        ("ديدجلا رادصإلا 2026", "2026 الإصدار الجديد"),
        // Brackets that stand against a Latin letter are the line's own.
        (r#"print("ىهتنا") # ةياهنلا ةلاسر"#, r#"print("انتهى") # رسالة النهاية"#),
        (r#"printf("ددعلا: %d", n); // جتانلا"#, r#"printf("العدد: %d", n); // الناتج"#),
    ];

    fn chars(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    fn joined(read: &Characters) -> String {
        read.iter().map(|(_, c)| c).collect()
    }

    #[test]
    fn a_line_from_the_right_is_read_as_it_was_written() {
        for (seen, written) in FROM_THE_RIGHT {
            assert_eq!(joined(&right_to_left(&chars(seen))), *written, "{seen}");
        }
    }

    /// A sign that is part of a name, a telephone number and an address are copied as they
    /// stand where an app shows them the right way round.
    #[test]
    fn what_is_set_apart_from_its_line_keeps_its_signs_and_its_order() {
        for (seen, written) in SET_APART {
            assert_eq!(joined(&right_to_left(&chars(seen))), *written, "{seen}");
        }
    }

    #[test]
    fn a_line_from_the_left_has_only_its_arabic_turned() {
        for (seen, written) in FROM_THE_LEFT {
            assert_eq!(joined(&left_to_right(&chars(seen))), *written, "{seen}");
        }
    }

    /// The first of each pair would look the same. A number is taken to follow the name it
    /// is beside, and to stand before its unit.
    #[test]
    fn of_two_lines_that_look_the_same_the_likelier_is_taken() {
        for (seen, other, taken) in [
            ("حاتم Windows 11", "11 Windows متاح", "Windows 11 متاح"),
            ("حاتم GB 3", "GB 3 متاح", "3 GB متاح"),
            ("نم RTSP (TCP)", "(TCP) RTSP من", "RTSP (TCP) من"),
        ] {
            let read = joined(&right_to_left(&chars(seen)));
            assert_eq!(read, taken);
            assert_ne!(read, other);
        }
    }

    /// The model says most Persian digits as the Arabic ones they look like. What stands
    /// on their right, or the zero at their left end, tells that they are not.
    #[test]
    fn persian_numbers_are_known_by_what_is_beside_them() {
        for (seen, written) in [
            ("٥٠٪", "٥٠٪"),
            ("٪٥٠", "٥٠٪"),
            ("٠٢١-١٢٣٤٥٦٧٨", "٠٢١-١٢٣٤٥٦٧٨"),
            ("٤٥٦٧-١٢٣-٠٧٩", "٠٧٩-١٢٣-٤٥٦٧"),
        ] {
            assert_eq!(joined(&right_to_left(&chars(seen))), written, "{seen}");
        }
    }

    /// A bracket inside a pair whose other half is outside of it has none (BD16).
    #[test]
    fn brackets_are_pairs_only_one_inside_the_other() {
        let pairs = |text: &str| -> Vec<(usize, usize)> {
            let partners = partners(&chars(text)).into_iter().enumerate();
            partners.filter_map(|(at, other)| other.filter(|o| *o > at).map(|o| (at, o))).collect()
        };
        assert_eq!(pairs("a (b [c] d) e"), [(2, 10), (5, 7)]);
        assert_eq!(pairs("a (b [c) d] e"), [(2, 7)]);
        assert_eq!(pairs(")a( (b"), []);
    }

    /// The model takes a dash for the stroke that makes a word longer.
    #[test]
    fn a_stroke_is_a_letter_only_beside_one() {
        assert_eq!(classes(&chars("ـ")), [Class::Neutral]);
        assert_eq!(
            classes(&chars("5ـ ـــ")),
            [
                Class::Digit,
                Class::Neutral,
                Class::Neutral,
                Class::Neutral,
                Class::Neutral,
                Class::Neutral
            ]
        );
        assert_eq!(classes(&chars("باــتك")), [Class::Arabic; 6]);
        assert_eq!(classes(&chars("ﷲݣﭙ")), [Class::Arabic; 3]);
    }

    /// The model leaves out the space between Arabic and a name now and then.
    #[test]
    fn a_name_that_touches_a_word_is_a_word_of_its_own() {
        let parted = |seen: &str| -> Vec<String> {
            words(&right_to_left(&chars(seen))).iter().map(joined).collect()
        };
        assert_eq!(parted("www.example.orgاوروز"), ["زوروا", "www.example.org"]);
        assert_eq!(parted("ةديدجGNOMEةهجاو"), ["واجهة", "GNOME", "جديدة"]);
        // What is written as one word: a prefix, and the end of a file's name.
        assert_eq!(parted("Linuxو PDFـلا"), ["الـPDF", "وLinux"]);
        assert_eq!(parted("pdf.فلم"), ["ملف.pdf"]);
        // An `ا` that the model took for an `l`, on either line.
        assert_eq!(parted("حlجن"), ["نجlح"]);
        assert_eq!(words(&left_to_right(&chars("حlجن"))).len(), 1);
        // From the left they stand side by side, and are one word as they always were.
        let read = left_to_right(&chars("Zoomعامتجا"));
        assert_eq!(words(&read).len(), 2);
        assert_eq!(words(&chars("a  b").into_iter().enumerate().collect::<Characters>()).len(), 2);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        /// Whatever the model says, each of its characters is read once.
        #[test]
        fn every_character_is_read_once(
            pieces in prop::collection::vec(prop_oneof![
                prop::sample::select(vec![
                    " ", " ", " ", "،", ",", ".", ":", "-", "+", "/", "%", "٪", "$", "#", "@",
                    "(", ")", "[", "]", "«", "»", "<", "::", "--", "~/", "()", "://", "°",
                    "ـ", ".pdf", "pdf.", "GB ",
                ]).prop_map(str::to_owned),
                "[ابتجدرسمن]{1,6}",
                "[\u{64b}-\u{652}]",
                "[٠-٩]{1,4}",
                "[۰-۹]{1,4}",
                "[0-9]{1,4}",
                "[A-Za-z]{1,6}",
                ".",
            ], 0..16),
        ) {
            let text = chars(&pieces.concat());
            for read in [right_to_left(&text), left_to_right(&text)] {
                // White space parts the words, and is in none of them.
                let parted: Characters = words(&read).concat();
                let solid = read.iter().copied().filter(|(_, c)| !c.is_whitespace());
                prop_assert_eq!(parted, solid.collect::<Characters>());

                let mut read = read;
                read.sort_unstable();
                prop_assert_eq!(read.len(), text.len());
                for ((at, c), (place, said)) in read.into_iter().zip(text.iter().enumerate()) {
                    prop_assert_eq!(at, place);
                    prop_assert!(c == *said || c == mirrored(*said), "{} for {}", c, said);
                }
            }
        }
    }
}
