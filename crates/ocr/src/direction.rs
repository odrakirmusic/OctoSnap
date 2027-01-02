// SPDX-License-Identifier: GPL-3.0-or-later

//! Which way the lines of a page run, and which of a row's boxes is read first (D220).
//!
//! A sentence in Arabic does not always run from right to left. An app in Arabic lays its
//! lines out from the right. A code editor, a terminal and a web page that says nothing
//! about it lay the same sentence out from the left: its full stop is on the right then, and
//! what stands on either side of a Latin name has changed places. The two have to be put
//! back differently, and the picture is all there is to tell them apart by.
//!
//! In which order the boxes of a row are read is another question. A list of files in
//! English has the names of Arabic files in its first column, on the left, and each of them
//! runs from the right.
//!
//! Both are asked of the surest thing first: of the line or the row itself, then of what the
//! rest of the page shows, and only then of the letters, by which a page is in Arabic or is
//! not. An answer is a number here, above zero for from the left, below it for from the
//! right, and zero for none.
//!
//! On 1,980 pages drawn as apps, web pages, editors, chats and tables lay them out, 97.7 %
//! of the 14,954 rows with Arabic in them come back as they were written. Captured one row
//! at a time, with no page to ask, 91.9 % do. Going by little more than the letters, 66.7 %
//! of the pages' rows did. The pages were drawn once the rules were settled.

use crate::rtl::{self, Characters, Class};
use crate::{Bounds, Word};

/// A row's boxes in the order they are read, and the words of each in that order.
pub(crate) type Reading<'a> = Vec<(&'a Word, Vec<Characters>)>;

/// How the rows of a page are read, each given as its boxes from left to right. `None` for
/// a row that is read as it stands, as every row of a page without Arabic is.
///
/// A row with nothing Arabic in it is turned for one reason: it stands in the columns of a
/// row that is. The numbers of a table would be under the wrong names otherwise.
pub(crate) fn read<'a>(rows: &[Vec<&'a Word>]) -> Vec<Option<Reading<'a>>> {
    let rows: Vec<Vec<Line<'a>>> =
        rows.iter().map(|row| row.iter().map(|word| Line::of(word)).collect()).collect();
    let page = Page::of(&rows);
    let arabic = |row: &[Line]| row.iter().any(Line::is_arabic);
    let headers: Vec<&Vec<Line>> = rows
        .iter()
        .filter(|row| row.len() > 1 && arabic(row) && page.starts_at_the_right(row))
        .collect();
    let read = |row: &Vec<Line<'a>>| {
        let arabic = arabic(row);
        let turned = if arabic {
            page.starts_at_the_right(row)
        } else {
            headers.iter().any(|header| share_columns(row, header))
        };
        if !arabic && !turned {
            return None;
        }
        let mut boxes: Reading =
            row.iter().map(|line| (line.word, line.read(&page, turned))).collect();
        if turned {
            boxes.reverse();
        }
        Some(boxes)
    };
    rows.iter().map(read).collect()
}

/// Whether two boxes of a row at least stand under those of another, both by the same edge
/// or both by their middle.
///
/// By the same one, because the first box of any row can be at the left margin and the last
/// at the right one, as both are in justified text.
fn share_columns(row: &[Line], other: &[Line]) -> bool {
    let near = row.first().map_or(0, |line| near(line.word.bounds));
    let under = |place: fn(&Bounds) -> i32, near: i32| {
        let stands = |line: &&Line| {
            let at = place(&line.word.bounds);
            other.iter().any(|header| (place(&header.word.bounds) - at).abs() <= near)
        };
        row.iter().filter(stands).count() > 1
    };
    // The last is twice the middle, and may be twice as far off.
    under(Bounds::left, near)
        || under(Bounds::right, near)
        || under(|bounds| bounds.left() + bounds.right(), 2 * near)
}

/// How far apart two edges can be that were drawn as one: a quarter of the type's height.
/// [P]
///
/// The detector does not find an edge to the pixel. Of 5,000 edges in 208 pages it put half
/// within a twelfth of the height of where they were, and 19 of 20 within a fifth.
const fn near(bounds: Bounds) -> i32 {
    bounds.height / 4
}

/// The first of some answers that is one.
fn first_of<const N: usize>(answers: [i32; N]) -> i32 {
    answers.into_iter().find(|answer| *answer != 0).unwrap_or(0)
}

/// One box: its text from the left end, without white space around it, and what each of its
/// characters is.
struct Line<'a> {
    word: &'a Word,
    /// How many characters of the box are before the text.
    before: usize,
    text: Vec<char>,
    classes: Vec<Class>,
}

impl<'a> Line<'a> {
    fn of(word: &'a Word) -> Self {
        let before = word.text.chars().take_while(|c| c.is_whitespace()).count();
        let text: Vec<char> = word.text.trim().chars().collect();
        let classes = rtl::classes(&text);
        Self { word, before, text, classes }
    }

    fn count(&self, class: Class) -> usize {
        self.classes.iter().filter(|c| **c == class).count()
    }

    /// How many Latin letters it has outside of addresses and paths, which are in those letters
    /// on a page in any language: `زوروا https://example.org/docs` is a line in Arabic.
    fn latin(&self) -> usize {
        self.word
            .text
            .split_whitespace()
            .filter(|word| !word.contains(['/', '@']) && !word.contains("www."))
            .flat_map(str::chars)
            .filter(|c| rtl::class(*c) == Class::Latin)
            .count()
    }

    fn letters(&self) -> impl DoubleEndedIterator<Item = Class> {
        self.classes.iter().copied().filter(|class| class.is_letter())
    }

    /// Its first letter and its last, from the left end.
    fn ends(&self) -> Option<(Class, Class)> {
        self.letters().next().zip(self.letters().next_back())
    }

    /// Whether it has something Arabic in it. An Arabic digit among others is a mistake: the
    /// model says some bullets are a `٤`.
    fn is_arabic(&self) -> bool {
        self.count(Class::Arabic) > 0
            || self.count(Class::ArabicDigit) > 0 && self.count(Class::Digit) == 0
    }

    /// Whether it is a number, with no more than its unit beside it, or a sign that stands in
    /// for one. [P]
    fn is_figure(&self) -> bool {
        let letters = self.letters().count();
        letters == 0 || letters <= 3 && self.text.iter().any(|c| c.is_numeric())
    }

    fn is_label(&self) -> bool {
        self.text.first() == Some(&':') || self.text.last() == Some(&':')
    }

    /// Whether something is true of the text read from the left, less whether it is true of
    /// it read from the right.
    fn either_way(&self, is: fn(&[char], &[Class]) -> bool) -> i32 {
        let text: Vec<char> = self.text.iter().rev().map(|c| rtl::mirrored(*c)).collect();
        let classes: Vec<Class> = self.classes.iter().rev().copied().collect();
        i32::from(is(&self.text, &self.classes)) - i32::from(is(&text, &classes))
    }

    /// What the text has in it that only one direction can have put there.
    fn signs(&self) -> i32 {
        self.either_way(is_item) + self.either_way(is_code) + self.file_names()
    }

    /// How many of the stops say that the text runs from left to right, less those that say
    /// it runs the other way.
    ///
    /// A stop stands against the word it follows and has a space on its other side, or
    /// nothing: the one in `Wi-Fi: لصتم` follows the word on its left, and the one in
    /// `لصتم :Wi-Fi` the word on its right. One among Latin words stands the same way on
    /// either line, so only those at an end of the text or between the two scripts are asked.
    fn stops(&self) -> i32 {
        let quote = |c: &&char| "\"'“”«»()[]".contains(**c);
        let free = |c: Option<&char>| c.is_none_or(|c| c.is_whitespace());
        let letter = |class: &&Class| class.is_letter();
        let mut stops = 0;
        for (at, c) in self.text.iter().enumerate() {
            let left = free(self.text[..at].iter().rev().find(|c| !quote(c)));
            let right = free(self.text[at + 1..].iter().find(|c| !quote(c)));
            let beside =
                (self.classes[..at].iter().rfind(letter), self.classes[at..].iter().find(letter));
            if ".,،:;!?…".contains(*c) && left != right && beside.0 != beside.1 {
                stops += if right { 1 } else { -1 };
            }
        }
        stops
    }

    /// How many names of files stand as a line from the left has them, less those that stand
    /// as one from the right does.
    ///
    /// Of `محاضرة 3.pdf` the end stands on the right of the name on the one, `ةرضاحم.pdf`,
    /// and on its left with the number on the other, `pdf.3 ةرضاحم`.
    fn file_names(&self) -> i32 {
        let mut names = 0;
        for at in 0..self.text.len() {
            if at > 0 && self.text[at - 1].is_alphanumeric() {
                continue;
            }
            let text = &self.text[at..];
            if at > 1 && self.text[at - 1] == '.' && self.classes[at - 2] == Class::Arabic {
                names += i32::from(rtl::extension(text).is_some());
            } else if let Some(end) = rtl::extension_first(text) {
                // Its number, and then its name.
                let mut rest = self.classes[at + end..].iter();
                let name = rest.find(|class| class.is_letter() || **class == Class::ArabicDigit);
                names -= i32::from(name.is_some_and(|class| class.is_arabic()));
            }
        }
        names
    }

    /// Whether a box with nothing Arabic in it was laid out from the right all the same, on a
    /// row that is read from there.
    ///
    /// A value in Latin letters stands as it is read if the app set it apart, and many a one
    /// does either way. That it was not set apart shows in an order nobody writes: `GiB 16.0`,
    /// `++C` and `:Name`. A value without a letter runs as its page does, so `20 - 10` is
    /// `10 - 20` there, and `4567 123 79 962+` a telephone number. A sign on the left of one
    /// shows that it was set apart.
    fn was_turned(&self) -> bool {
        if self.letters().next().is_none() {
            return !matches!(self.text[..], ['+' | '-' | '−', c, ..] if c.is_numeric());
        }
        matches!(self.text[..], [':', c, ..] | ['+', '+', c, ..] if c.is_alphabetic())
            || rtl::unit_first(&self.text, &self.classes)
    }

    /// Its words, in the order they are read.
    fn read(&self, page: &Page, turned: bool) -> Vec<Characters> {
        let mut read = if self.is_arabic() {
            if page.runs_from_the_right(self) {
                rtl::right_to_left(&self.text)
            } else {
                rtl::left_to_right(&self.text)
            }
        } else if turned && self.was_turned() {
            rtl::right_to_left(&self.text)
        } else {
            self.text.iter().copied().enumerate().collect()
        };
        for (at, _) in &mut read {
            *at += self.before;
        }
        rtl::words(&read)
    }
}

/// Whether a text begins as an item of a list does: `1- `, `2) `, `• `.
fn is_item(text: &[char], _: &[Class]) -> bool {
    let digits = text.iter().take_while(|c| c.is_numeric()).count();
    match text[digits..] {
        [')' | '-', ' ', ..] => digits > 0 || text[0] == '-',
        ['•' | '·' | '–' | '—', ' ', ..] => digits == 0,
        _ => false,
    }
}

/// Whether a text is code: a comment, by itself or behind something, a text that is handed
/// to a function, or an element of a page with its end.
///
/// An editor lays code out from the left, whatever its comments are in. Read from the right,
/// a comment in Arabic would come before its code, with the sign it starts with behind it.
fn is_code(text: &[char], classes: &[Class]) -> bool {
    // The model leaves out the space on one side of a comment's sign or the other: 17 times of
    // 57 that it read behind code.
    let begins = |behind: &[char]| {
        behind.first().is_some_and(|c| *c == ' ' || rtl::class(*c) == Class::Arabic)
    };
    match text {
        ['/', '/', ..] | ['<', '!', ..] => return true,
        ['#', behind @ ..] | ['-', '-', behind @ ..] if begins(behind) => return true,
        _ => {}
    }
    (1..text.len()).any(|at| {
        let (before, after) = classes.split_at(at);
        // Behind code, and with something Arabic in it.
        let comment = || {
            let code = before.contains(&Class::Latin)
                || !before.contains(&Class::Arabic)
                    && text[..at].iter().any(|c| ";{}()[]".contains(*c));
            code && after.contains(&Class::Arabic)
        };
        match text[at..] {
            // It can stand against what code ends with, and not against `]`: a line from the
            // right shows the name of an option as `files[=file]--`.
            ['#', ref behind @ ..] | ['-', '-', ref behind @ ..] => {
                " ;,)".contains(text[at - 1]) && begins(behind) && comment()
            }
            // Not an address.
            ['/', '/', ..] => text[at - 1] != ':' && comment(),
            ['(' | '[', ..] => {
                let mut held = text[at + 1..].iter().zip(&after[1..]);
                let first = held.find(|(c, _)| !" \"'“”`".contains(**c));
                before[at - 1] == Class::Latin && first.is_some_and(|(_, c)| *c == Class::Arabic)
            }
            // `</b>`, which a line from the right takes apart: `<b/>`.
            ['<', '/', ref tag @ ..] => {
                let name = tag.iter().take_while(|c| c.is_ascii_alphanumeric()).count();
                name > 0 && tag.get(name) == Some(&'>')
            }
            _ => false,
        }
    })
}

/// What the rows of a page show about each other.
struct Page {
    /// How many Arabic letters it has, and how many others that count.
    arabic: usize,
    latin: usize,
    /// Where the boxes with a letter in them begin on the left, in order, and where they end on
    /// the right.
    left: Vec<i32>,
    right: Vec<i32>,
    /// What the lines say that would not look the same either way.
    says: i32,
    /// Which edge the lines share that begin and end in Arabic.
    leans: i32,
    /// Which end of a row its name is at.
    names: i32,
}

impl Page {
    fn of(rows: &[Vec<Line>]) -> Self {
        let lines = || rows.iter().flatten();
        let edges = |edge: fn(&Bounds) -> i32| {
            let lettered = lines().filter(|line| line.ends().is_some());
            let mut edges: Vec<i32> = lettered.map(|line| edge(&line.word.bounds)).collect();
            edges.sort_unstable();
            edges
        };
        let mut page = Self {
            arabic: lines().map(|line| line.count(Class::Arabic)).sum(),
            latin: lines().map(Line::latin).sum(),
            left: edges(Bounds::left),
            right: edges(Bounds::right),
            says: 0,
            leans: 0,
            names: 0,
        };
        if page.arabic > 0 {
            page.names = names(rows);
            let in_arabic = |line: &&Line| line.ends() == Some((Class::Arabic, Class::Arabic));
            page.says = lines().map(|line| page.shows(line)).sum();
            page.leans = lines().filter(in_arabic).map(|line| page.edge(line)).sum();
        }
        page
    }

    /// Which edge of a line more of the others share.
    fn edge(&self, line: &Line) -> i32 {
        let (bounds, near) = (line.word.bounds, near(line.word.bounds));
        let share = |edges: &[i32], at: i32| {
            edges.partition_point(|edge| *edge <= at + near)
                - edges.partition_point(|edge| *edge < at - near)
        };
        let left = share(&self.left, bounds.left());
        let right = share(&self.right, bounds.right());
        i32::from(left > right) - i32::from(left < right)
    }

    /// What a line says of the page.
    ///
    /// Only one with an Arabic letter at its left end says anything. An app that asks each
    /// line for its direction goes by the first letter, so one with a Latin letter there may
    /// run from the left by itself. With an Arabic one there and a Latin one at the other end
    /// it runs from the left if that is the edge it stands on: of 1,000 lines that such an app
    /// laid out, none looks like that.
    fn shows(&self, line: &Line) -> i32 {
        match line.ends() {
            Some((Class::Arabic, Class::Latin)) => first_of([line.stops(), self.edge(line)]),
            Some((Class::Arabic, _)) => line.stops(),
            _ => 0,
        }
        .signum()
    }

    /// Whether the page is in Arabic by its letters. [P]
    ///
    /// Three to one, because an app in Arabic is full of Latin letters all the same, in the
    /// names of files and of other apps, and one in English has next to no Arabic ones.
    const fn is_in_arabic(&self) -> bool {
        self.arabic > 0 && self.latin <= 3 * self.arabic
    }

    /// Whether the first of a row's boxes is the one furthest to the right.
    ///
    /// Never on a page that is not in Arabic, where one letter that was misread would turn a
    /// row. On one that is, a label comes before its value, and a comment behind its code.
    fn starts_at_the_right(&self, row: &[Line]) -> bool {
        let label = |line: Option<&Line>| i32::from(line.is_some_and(Line::is_label));
        let labels = label(row.first()) - label(row.last());
        let code = row.iter().map(|line| line.either_way(is_code)).sum();
        self.is_in_arabic() && first_of([labels, code, self.names]) <= 0
    }

    /// Whether a text with something Arabic in it runs from right to left.
    fn runs_from_the_right(&self, line: &Line) -> bool {
        // A number is all that is Arabic in a text with only Latin letters, and turns nothing
        // but itself.
        let Some(ends) = line.ends() else { return true };
        if line.count(Class::Arabic) == 0 {
            return false;
        }
        let own = line.signs() + line.stops();
        if own != 0 {
            return own < 0;
        }
        if self.says > 0 {
            return false;
        }
        if ends == (Class::Arabic, Class::Arabic) {
            return true;
        }
        // On the left edge, where the others stand on the right one: an app that asks each
        // line for its direction found a Latin letter first.
        if self.edge(line) > 0 && self.leans < 0 {
            return false;
        }
        self.says < 0 || self.is_in_arabic()
    }
}

/// Which end of the rows their names are at: the names of a table's rows, or the labels of a
/// list of settings.
fn names(rows: &[Vec<Line>]) -> i32 {
    let ends: Vec<(&Line, &Line)> = rows
        .iter()
        .filter(|row| row.len() > 1)
        .filter_map(|row| row.first().zip(row.last()))
        .collect();
    let (first, last): (Vec<&Line>, Vec<&Line>) = ends.iter().copied().unzip();
    // A column that counts the rows is the first one.
    let counts = |column: &[&Line]| {
        let numbers: Vec<u32> =
            column.iter().filter_map(|line| line.word.text.trim().parse().ok()).collect();
        i32::from(
            numbers.len() > 1
                && numbers.windows(2).all(|two| two[0].checked_add(1) == Some(two[1])),
        )
    };
    // What a row says of its name is a number more often than the name is.
    let figures =
        |column: &[&Line]| column.iter().map(|line| i32::from(line.is_figure())).sum::<i32>();
    // The labels of an app are in its own language, and so are the dates in a list of files.
    // What stands at the other end can be in any.
    let all = |column: &[&Line], arabic: bool| {
        let mut texts = column.iter().filter(|line| line.ends().is_some());
        texts.all(|line| (line.count(Class::Arabic) > 0) == arabic)
    };
    let from_the_left = all(&last, false) || all(&first, false) && !all(&last, true);
    first_of([
        counts(&first) - counts(&last),
        figures(&last) - figures(&first),
        i32::from(!ends.is_empty() && from_the_left),
    ])
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// How the rows of a page are read, each box given as its text, its left edge and its
    /// width. The words of a box come back with a space between them.
    fn page(rows: &[&[(&str, i32, i32)]]) -> Vec<Option<Vec<String>>> {
        let boxes = |(y, row): (i32, &&[(&str, i32, i32)])| -> Vec<Word> {
            row.iter()
                .map(|&(text, x, width)| Word::new(text, Bounds::new(x, 40 * y, width, 20), 0.99))
                .collect()
        };
        let words: Vec<Vec<Word>> = (0..).zip(rows).map(boxes).collect();
        let rows: Vec<Vec<&Word>> = words.iter().map(|row| row.iter().collect()).collect();
        let joined = |words: &Vec<Characters>| {
            let texts: Vec<String> =
                words.iter().map(|word| word.iter().map(|(_, c)| c).collect()).collect();
            texts.join(" ")
        };
        let texts = |row: Reading| row.iter().map(|(_, words)| joined(words)).collect();
        read(&rows).into_iter().map(|row| row.map(texts)).collect()
    }

    /// A row alone on its page, with boxes of the same width side by side.
    fn row(texts: &[&str]) -> Option<Vec<String>> {
        let boxes: Vec<_> = (0..).zip(texts).map(|(at, text)| (*text, 120 * at, 100)).collect();
        page(&[&boxes]).remove(0)
    }

    /// The lines of a page, each in one box that begins and ends where it is said to.
    fn lines(lines: &[(&str, i32, i32)]) -> Vec<String> {
        let boxes: Vec<_> =
            lines.iter().map(|&(text, left, right)| [(text, left, right - left)]).collect();
        let rows: Vec<&[(&str, i32, i32)]> = boxes.iter().map(|row| &row[..]).collect();
        let read = page(&rows).into_iter().zip(lines);
        read.map(|(row, (text, ..))| row.map_or_else(|| (*text).to_owned(), |mut b| b.remove(0)))
            .collect()
    }

    /// A line alone on its page.
    fn line(text: &str) -> String {
        lines(&[(text, 0, 100)]).remove(0)
    }

    #[test]
    fn a_row_with_nothing_arabic_in_it_is_left_alone() {
        assert_eq!(row(&["Name", "(a, b)", "50%"]), None);
        assert_eq!(row(&["日本語", "Привет", "۵۰٪"]), None);
        assert_eq!(row(&[]), None);
        assert_eq!(page(&[]), []);
    }

    /// The dash of an empty cell is a letter to the model, the stroke that makes a word
    /// longer, and a bullet is a digit.
    #[test]
    fn a_dash_or_a_bullet_that_is_read_as_arabic_turns_nothing() {
        assert_eq!(row(&["5", "ـ", "12.50"]), None);
        let ledger: [&[(&str, i32, i32)]; 3] = [
            &[("No", 10, 20), ("Qty", 100, 30), ("Price", 200, 40)],
            &[("5", 10, 8), ("ـ", 100, 8), ("12.50", 200, 40)],
            &[("6", 10, 8), ("3", 100, 8), ("ـ", 200, 8)],
        ];
        assert_eq!(page(&ledger), [None, None, None]);
        assert_eq!(row(&["359 ٤", "12"]), None);
        // In a word it is a letter like the others, and `٤` alone is a number.
        assert_eq!(line("باــتك"), "كتــاب");
        assert_eq!(line("٤٥٦٧-١٢٣-٠٧٩"), "٠٧٩-١٢٣-٤٥٦٧");
    }

    /// An editor lays code out from the left, whatever its comments are in.
    #[test]
    fn code_comes_before_its_comment_and_the_sign_before_both() {
        for (seen, written) in [
            ("total = 0 # عومجملا", "total = 0 # المجموع"),
            ("int a, b; // ناريغتم", "int a, b; // متغيران"),
            ("} // ةقلحلا ةياهن", "} // نهاية الحلقة"),
            ("x = 1 # تيبثت Linux بوساحلا ىلع", "x = 1 # تثبيت Linux على الحاسوب"),
            ("created DATE -- ليجستلا خيرات", "created DATE -- تاريخ التسجيل"),
            // Without the space on one side of the sign, or on both.
            ("export LANG=C #ماظنلا ةغل", "export LANG=C #لغة النظام"),
            ("total = sum(a)# عومجملا", "total = sum(a)# المجموع"),
            ("id INTEGER,-- فرعملا", "id INTEGER,-- المعرف"),
            (
                "SELECT COUNT(*) FROM users;--نيمدختسملا ددع",
                "SELECT COUNT(*) FROM users;--عدد المستخدمين",
            ),
            ("# تانايبلا فلم راسم", "# مسار ملف البيانات"),
            ("#تانايبلا فلم راسم", "#مسار ملف البيانات"),
            ("// 3000 ذفنملا ىلع مداخلا أدبا", "// ابدأ الخادم على المنفذ 3000"),
            ("<!-- لقنتلا طيرش -->", "<!-- شريط التنقل -->"),
            ("<h1>انعقوم يف مكب ابحرم</h1>", "<h1>مرحبا بكم في موقعنا</h1>"),
            (r#"print("ملاعلاب ابحرم")"#, r#"print("مرحبا بالعالم")"#),
        ] {
            assert_eq!(line(seen), written);
        }
        // The detector parts the two at a wide gap.
        assert_eq!(row(&["int a, b;", "// ناريغتم"]).unwrap(), ["int a, b;", "// متغيران"]);
        assert_eq!(
            row(&["name TEXT NOT NULL,", "--مدختسملا مسا"]).unwrap(),
            ["name TEXT NOT NULL,", "--اسم المستخدم"]
        );
        // An address is no comment, nor is an element that a line from the right took apart, nor
        // the name of an option or of a language.
        assert_eq!(line("https://192.168.1.20 :عقوملا"), "الموقع: https://192.168.1.20");
        assert_eq!(line("ملاعلاب <b/>ابحرم<b>"), "<b>مرحبا</b> بالعالم");
        assert_eq!(line("<Linux</b ماظن<b>"), "<b>نظام Linux</b>");
        assert_eq!(
            line("ءانثتساب files[=file]-- رايخلل قباطم اذه"),
            "هذا مطابق للخيار --files[=file] باستثناء"
        );
        assert_eq!(line("#C ةغل نم عرسأ ++C ةغل"), "لغة C++ أسرع من لغة C#");
        // It says nothing of the text around it.
        let page = lines(&[
            ("Python نم ةخسن رخآ تّبث", 200, 500),
            ("total = 0 # عومجملا", 20, 180),
            ("# تانايبلا فلم راسم", 20, 190),
        ]);
        assert_eq!(page, ["ثبّت آخر نسخة من Python", "total = 0 # المجموع", "# مسار ملف البيانات"]);
    }

    /// A line in Arabic runs from the left on a page that says nothing about it, whether or
    /// not there is a Latin letter in it.
    #[test]
    fn a_line_shows_by_its_ends_which_way_it_runs() {
        for (seen, written) in [
            (".حيحص اذه ،معن", "نعم، هذا صحيح."),
            ("حيحص اذه ،معن.", "نعم، هذا صحيح."),
            ("ةغل ربتعت Python تاغللا لهسأ نم.", "تعتبر لغة Python من أسهل اللغات."),
            (".تاغللا لهسأ نم Python ةغل ربتعت", "تعتبر لغة Python من أسهل اللغات."),
            ("«حيحص اذه».", "«هذا صحيح»."),
            (r#""حيحص اذه.""#, r#""هذا صحيح.""#),
            (r#"".حيحص اذه""#, r#""هذا صحيح.""#),
            // An item of a list.
            ("• تاراعشإلا GNOME ةديدجلا", "• الإشعارات GNOME الجديدة"),
            ("ةديدجلا GNOME تاراعشإلا •", "• الإشعارات GNOME الجديدة"),
            ("1- تيبثت Firefox بوساحلا ىلع", "1- تثبيت Firefox على الحاسوب"),
            ("بوساحلا ىلع Firefox تيبثت -1", "1- تثبيت Firefox على الحاسوب"),
            ("2) تيبثت Firefox بوساحلا ىلع", "2) تثبيت Firefox على الحاسوب"),
            ("— تيبثت Firefox بوساحلا ىلع", "— تثبيت Firefox على الحاسوب"),
        ] {
            assert_eq!(line(seen), written, "{seen}");
        }
        for stop in ['.', ',', '،', ':', ';', '!', '?', '…'] {
            assert_eq!(line(&format!("GNOME ديدج{stop}")), format!("GNOME جديد{stop}"));
            assert_eq!(line(&format!("{stop}ديدج GNOME")), format!("GNOME جديد{stop}"));
        }
        // One between Latin words stands there either way.
        assert_eq!(line("PDF, PNG غيصلا"), "الصيغ PDF, PNG");
        // With nothing to show it, from the right if it has more than a letter in four.
        assert_eq!(line("Firefox حفصتم"), "متصفح Firefox");
        assert_eq!(line("Mozilla Firefox يف"), "Mozilla Firefox في");
        assert_eq!(line(".NET ٣-٥"), ".NET ٥-٣");
        // An address has as many as it likes.
        assert_eq!(
            line("https://example.org/docs/page عقوملا"),
            "الموقع https://example.org/docs/page"
        );
    }

    /// The end of a file's name is on the other side of it on a line from the right.
    #[test]
    fn the_name_of_a_file_keeps_its_end() {
        for (seen, written) in [
            ("pdf.3 ةرضاحم", "محاضرة 3.pdf"),
            ("3 ةرضاحم.pdf", "محاضرة 3.pdf"),
            ("docx.1بجاو", "واجب1.docx"),
            ("1بجاو.docx", "واجب1.docx"),
            ("png.12-45-10 31-12-2026 نم ةطقل", "لقطة من 2026-12-31 10-45-12.png"),
            ("12-45-10 31-12-2026 نم ةطقل.png", "لقطة من 2026-12-31 10-45-12.png"),
        ] {
            assert_eq!(line(seen), written, "{seen}");
        }
        // By its end alone on a page in English.
        let english = ("Everything you copy is kept on this computer only", 10, 390);
        assert_eq!(lines(&[english, ("mp4.1 بجاو", 10, 104)])[1], "واجب 1.mp4");
        // Each runs from the right in a list that is laid out from the left. The dates tell that
        // it is: they are in the language of the app.
        let files: [&[(&str, i32, i32)]; 4] = [
            &[("Name", 10, 50), ("Size", 330, 40), ("Modified", 430, 80)],
            &[("mp4.1 ءايزيفلا بجاو", 10, 150), ("21 KB", 330, 50), ("Yesterday", 430, 90)],
            &[("xlsx.لوألا سردلا صخلم", 10, 160), ("5 KB", 330, 40), ("Yesterday", 430, 90)],
            &[("photo.png", 10, 80), ("3 MB", 330, 40), ("Today", 430, 50)],
        ];
        let read = page(&files);
        assert_eq!(read[1].as_ref().unwrap(), &["واجب الفيزياء 1.mp4", "21 KB", "Yesterday"]);
        assert_eq!(read[2].as_ref().unwrap(), &["ملخص الدرس الأول.xlsx", "5 KB", "Yesterday"]);
        assert_eq!((&read[0], &read[3]), (&None, &None));
    }

    /// A line that could run either way goes by the others.
    #[test]
    fn the_other_lines_of_a_page_show_which_way_one_runs() {
        let seen = "ةخسن رفوتت Linux عقوملا ىلع";
        assert_eq!(line(seen), "على الموقع Linux تتوفر نسخة");
        // One with its full stop on the right.
        let page = lines(&[("حيحص اذه ،معن.", 10, 160), (seen, 10, 300)]);
        assert_eq!(page[1], "تتوفر نسخة Linux على الموقع");
        // One that has its Latin end on the right and stands on the left edge.
        let page = lines(&[("ليغشت Docker Desktop", 10, 190), (seen, 10, 300), ("مكحتلا", 10, 60)]);
        assert_eq!(page[..2], ["تشغيل Docker Desktop", "تتوفر نسخة Linux على الموقع"]);
        // An app that asks each line for its direction sets one that starts with a Latin
        // letter on the left, and those that start with an Arabic one on the right.
        let mixed = "GNOME ةديدج ةهجاو";
        let arabic = [("تادادعإلا", 320, 400), ("مادختسالا ةلهس بتكم حطس ةئيب", 180, 400)];
        let page = lines(&[arabic[0], arabic[1], (mixed, 10, 150), ("Files تافلم", 10, 90)]);
        assert_eq!(page[2..], ["GNOME واجهة جديدة", "Files ملفات"]);
        let page = lines(&[arabic[0], arabic[1], (mixed, 260, 400)]);
        assert_eq!(page[2], "واجهة جديدة GNOME");
        // On a page in English one with a name inside of it runs from the right all the same,
        // and one with a name at its left end does if another line of the page has shown it.
        let english = ("Everything you copy is kept on this computer only", 10, 390);
        let last = |page: &[(&str, i32, i32)]| lines(page).pop().unwrap();
        let named = ("نآلا report.pdf فلملا حتفا", 200, 390);
        assert_eq!(last(&[english, english, named]), "افتح الملف report.pdf الآن");
        let either = ("Linux ىلع حاتم", 290, 390);
        assert_eq!(last(&[english, english, either]), "Linux متاح على");
        let shown = (".حيحص اذه ،معن", 270, 390);
        assert_eq!(last(&[english, english, shown, either]), "متاح على Linux");
    }

    /// The numbers and the Latin names of a table stand under the header, so they are read
    /// in its order.
    #[test]
    fn a_row_without_arabic_is_read_in_the_order_of_its_header() {
        let table: [&[(&str, i32, i32)]; 5] = [
            &[("خيراتلا", 10, 60), ("غلبملا", 150, 50), ("مسالا", 300, 50)],
            &[("31/12/2026", 0, 80), ("6,937.00", 145, 60), ("Linux", 305, 40)],
            &[("01/12/2026", 0, 80), ("190", 160, 30), ("دمحأ", 305, 40)],
            // Two buttons below it.
            &[("Save", 60, 40), ("Cancel", 215, 50)],
            &[("Linux 6.8 on this computer", 20, 260)],
        ];
        let read = page(&table);
        assert_eq!(read[0].as_ref().unwrap(), &["الاسم", "المبلغ", "التاريخ"]);
        assert_eq!(read[1].as_ref().unwrap(), &["Linux", "6,937.00", "31/12/2026"]);
        assert_eq!(read[2].as_ref().unwrap(), &["أحمد", "190", "01/12/2026"]);
        assert_eq!((&read[3], &read[4]), (&None, &None));

        // The same by an edge that all share, on either side. A line of justified text has both
        // ends of the others and is not in their columns.
        let numbers: [&[(&str, i32, i32)]; 2] = [
            &[("رعسلا", 10, 40), ("ددعلا", 150, 40), ("مسالا", 300, 50)],
            &[("$1,250", 10, 60), ("12", 150, 16)],
        ];
        assert_eq!(page(&numbers)[1].as_ref().unwrap(), &["12", "$1,250"]);
        let list: [&[(&str, i32, i32)]; 3] = [
            &[("مجحلا", 150, 50), ("مسالا", 350, 50)],
            &[("3 MB", 160, 40), ("photo.png", 320, 80)],
            &[("Open", 0, 40), ("the", 370, 30)],
        ];
        let read = page(&list);
        assert_eq!(read[1].as_ref().unwrap(), &["photo.png", "3 MB"]);
        assert_eq!(read[2], None);
        let text: [&[(&str, i32, i32)]; 2] =
            [&[("هذه", 0, 40), ("ةلاقملا", 340, 60)], &[("Open", 0, 60), ("the", 370, 30)]];
        let read = page(&text);
        assert_eq!(read[0].as_ref().unwrap(), &["المقالة", "هذه"]);
        assert_eq!(read[1], None);
    }

    /// Which end of a row its name is at, or the label of a setting.
    #[test]
    fn a_name_is_read_before_what_is_said_of_it() {
        // By what stands there: a number says something of a name.
        assert_eq!(row(&["75%", "توصلا"]).unwrap(), ["الصوت", "75%"]);
        assert_eq!(row(&["توصلا", "75%"]).unwrap(), ["الصوت", "75%"]);
        assert_eq!(row(&["16.0 GiB", "ةركاذلا"]).unwrap(), ["الذاكرة", "16.0 GiB"]);
        assert_eq!(row(&["ةركاذلا", "16.0 GiB"]).unwrap(), ["الذاكرة", "16.0 GiB"]);
        assert_eq!(row(&["نزولا", "مجك 16"]).unwrap(), ["الوزن", "16 كجم"]);
        let settings: [&[(&str, i32, i32)]; 3] = [
            &[("ةغللا", 10, 40), ("ةيبرعلا", 330, 60)],
            &[("توصلا", 10, 45), ("75%", 360, 30)],
            &[("ةكبشلا", 10, 50), ("لصتم", 350, 40)],
        ];
        assert_eq!(page(&settings)[0].as_ref().unwrap(), &["اللغة", "العربية"]);
        // By its colon.
        assert_eq!(row(&["John Smith", ":مسالا"]).unwrap(), ["الاسم:", "John Smith"]);
        assert_eq!(row(&["مسالا:", "دمحأ"]).unwrap(), ["الاسم:", "أحمد"]);
        assert_eq!(row(&["دمحأ", ":Name"]).unwrap(), ["Name:", "أحمد"]);
        // By the script the labels are all in, here in English.
        let settings: [&[(&str, i32, i32)]; 3] = [
            &[("Language", 10, 80), ("ةيبرعلا", 330, 60)],
            &[("Network", 10, 70), ("Connected", 310, 80)],
            &[("Folder", 10, 60), ("تادنتسملا", 310, 80)],
        ];
        let read = page(&settings);
        assert_eq!(read[0].as_ref().unwrap(), &["Language", "العربية"]);
        assert_eq!(read[1], None);
        assert_eq!(read[2].as_ref().unwrap(), &["Folder", "المستندات"]);
        // By the page when nothing else tells.
        assert_eq!(row(&["دمحأ", "دمحم"]).unwrap(), ["محمد", "أحمد"]);
    }

    /// A table in Arabic that is laid out from the left all the same.
    #[test]
    fn the_column_that_counts_the_rows_is_the_first() {
        let from_the_left: [&[(&str, i32, i32)]; 4] = [
            &[("مقرلا", 10, 40), ("ددعلا", 110, 40), ("رعسلا", 210, 40)],
            &[("1", 25, 8), ("32", 120, 16), ("$321", 212, 36)],
            &[("2", 25, 8), ("8", 125, 8), ("$17", 215, 30)],
            &[("3", 25, 8), ("40", 120, 16), ("$5", 220, 20)],
        ];
        let read = page(&from_the_left);
        assert_eq!(read[0].as_ref().unwrap(), &["الرقم", "العدد", "السعر"]);
        assert_eq!(read[1..], [None, None, None]);
        // The largest number has none after it.
        let last = u32::MAX.to_string();
        let numbers: [&[(&str, i32, i32)]; 3] = [
            &[("مقرلا", 10, 90), ("ددعلا", 210, 40)],
            &[(&last, 10, 90), ("1", 225, 8)],
            &[(&last, 10, 90), ("5", 225, 8)],
        ];
        assert_eq!(page(&numbers)[1].as_ref().unwrap(), &["1", &last]);
    }

    /// A value in a box of its own on a row that is read from the right. What shows that it
    /// was laid out from there is an order nobody writes.
    #[test]
    fn a_value_beside_its_label_is_turned_with_it() {
        for (seen, written) in [
            ("GiB 16.0", "16.0 GiB"),
            ("GB DDR5 16", "16 GB DDR5"),
            ("AM 10:30", "10:30 AM"),
            ("++C", "C++"),
            (":Name", "Name:"),
            ("4567 123 79 962+", "+962 79 123 4567"),
            ("20 - 10", "10 - 20"),
            // Set apart from the right already, or the same either way.
            ("16.0 GiB", "16.0 GiB"),
            ("10:30 AM", "10:30 AM"),
            ("C++", "C++"),
            ("+962 79 123 4567", "+962 79 123 4567"),
            ("079-123-4567", "079-123-4567"),
            ("-5", "-5"),
            ("31/12/2026", "31/12/2026"),
            ("Windows 11", "Windows 11"),
            (".NET 8", ".NET 8"),
        ] {
            assert_eq!(row(&[seen, ":ةميقلا"]).unwrap(), ["القيمة:", written]);
        }
        // From the left it is as it stands.
        assert_eq!(row(&["ةميقلا:", "20 - 10"]).unwrap(), ["القيمة:", "20 - 10"]);
    }

    /// The detector parts a justified line of a narrow column at a wide gap.
    #[test]
    fn a_line_in_two_boxes_is_read_as_one() {
        let column: [&[(&str, i32, i32)]; 3] = [
            &[("ةلاقملا هذه نم ديدجلا", 0, 160)],
            &[(".مويلا", 0, 40), ("ترشن", 120, 40)],
            &[("ةلاقم", 0, 40), ("Linux نع", 80, 80)],
        ];
        let read = page(&column);
        assert_eq!(read[1].as_ref().unwrap(), &["نشرت", "اليوم."]);
        assert_eq!(read[2].as_ref().unwrap(), &["عن Linux", "مقالة"]);
    }

    /// The model says an Arabic letter now and then where there is none.
    #[test]
    fn a_letter_that_was_misread_turns_no_row() {
        let settings: [&[(&str, i32, i32)]; 3] = [
            &[("95%", 10, 30), ("ك", 100, 15), ("Battery", 200, 60)],
            &[("40%", 10, 30), ("O", 100, 15), ("Volume", 200, 60)],
            &[("Settings", 10, 60), ("Keyboard", 200, 70)],
        ];
        let read = page(&settings);
        assert_eq!(read[0].as_ref().unwrap(), &["95%", "ك", "Battery"]);
        assert_eq!(read[1..], [None, None]);
    }

    /// A mark counts with the letter it is on, and a digit not at all.
    #[test]
    fn a_page_counts_its_letters() {
        let words = ["ٌدَّمَحُم 12 ١٢", "Wi-Fi: ok https://example.org", "a@b.com"]
            .map(|text| Word::new(text, Bounds::new(0, 0, 90, 20), 0.99));
        let page = Page::of(&[words.iter().map(Line::of).collect()]);
        assert_eq!((page.arabic, page.latin), (9, 6));
        let arabic = |arabic, latin| Page { arabic, latin, ..Page::of(&[]) }.is_in_arabic();
        assert!(arabic(100, 300) && !arabic(100, 301) && !arabic(0, 0));
    }
}
