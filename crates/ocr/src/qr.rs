// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/07` §2.1's QR and barcode reading.
//!
//! > QR codes: if the area contains a QR/barcode, its payload is copied instead (URLs
//! > offered to open).
//!
//! "Instead" is the whole of the rule: a code is not text that happens to be square, and a
//! capture with one in it is a capture of the code. The caller asks here first and only
//! falls through to the engine when there is nothing to find. That needs no model, no pack
//! and no download, because a QR code is arithmetic rather than recognition. It takes 30 ms
//! of a processor for a 1920x1200 capture and 100 to 200 for a 3840x2160 one, most of it
//! spent filling in dark shapes to see what they are.
//!
//! **`rqrr` is not left to finish by itself.** Every code has the same square ring in three
//! of its corners. `rqrr` finds what looks like one, then tries the rings three at a time,
//! and it does not ask whether three of them could belong to one code. A grainy photograph
//! has a few such rings by chance. Three of them from different ends of the screen can make
//! a code whose modules are thousands of pixels wide, and looking for the small square in
//! its fourth corner then takes a hundred steps for each of the pixels in one. A grainy
//! 3840x2160 photograph took from two seconds to more than a minute. A sheet of 190
//! labels on a 2560x1440 one took half a minute for another reason: `rqrr` copies the
//! picture for every three rings it tries.
//!
//! So the picture `rqrr` is given counts how often it is looked at, and ends the search when
//! that is far more than codes need. It also notes where the rings were. The rings that no
//! code was read from are then tried here, three at a time, those most like a code first,
//! and only where the three could be one: `rqrr` gets the piece of the picture they stand in
//! and nothing else. What comes to nothing in this second look has a limit of its own.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;

use ::image::{GenericImage, GenericImageView, Luma, Pixel};

use crate::{Bounds, Gray, LinkKind, links};

/// How many looks at the picture one search has for trying rings, a look being a question
/// about a pixel or about the size. One code takes 2 million on a 3840x2160 page, and the
/// largest there is, with 2300 letters in it, 13 million. This many are about 50 ms.
const SEARCH: u64 = 32_000_000;
/// The same for all the pieces of one picture together, with finding the rings in them.
/// Only a page with well over a hundred codes on it gets to that: 170 were read in 0.7 s of
/// a processor. `rqrr` alone read none of them in the same time.
const PIECES: u64 = 256_000_000;
/// The part of that which may go into pieces no text is read from. A page of codes that are
/// damaged, or whose letters are not UTF-8, has many of those, and a person waits for them
/// and gets nothing: with one limit for both, twelve such codes added half a second. This
/// much adds 60 ms at most on a quiet machine.
const MISSES: u64 = 20_000_000;
/// How many rings are tried with those around them. A page has more only when it is covered
/// in codes or in icons, and then `PIECES` or `MISSES` ends the search among the first.
const CORNERS: usize = 1000;
/// How many points of the triangle between three rings are looked at, along each side of it.
const POINTS: u64 = 31;
/// How many of the rings around one are tried with it, the nearest first.
const NEIGHBOURS: usize = 24;
/// The colour `rqrr` first fills a ring with. It is an internal number of version 0.11.0,
/// which is why Cargo.toml asks for exactly that one. With another number no ring is noted,
/// and the test that reads a sheet of labels fails.
const RING: u8 = 4;

/// One code, and where it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code {
    pub text: String,
    pub bounds: Bounds,
}

impl Code {
    /// What opening it should do, if anything: `spec/07` §2.1's "URLs offered to open".
    ///
    /// A payload is offered only when the *whole* of it is one link. A code carrying a
    /// vCard has a URL somewhere inside it and opening that is not what the code says.
    #[must_use]
    pub fn target(&self) -> Option<String> {
        let text = self.text.trim();
        match links(text).as_slice() {
            [link] if link.range == (0..text.len()) && link.kind == LinkKind::Url => {
                Some(link.target.clone())
            }
            _ => None,
        }
    }
}

/// Every QR code in the image, by rows from the top of the page down and from the left in
/// each, for a sheet of labels to be pasted as it reads.
#[must_use]
pub fn codes(image: &Gray) -> Vec<Code> {
    let watch = Watch::new(SEARCH);
    let canvas = Canvas::new(image.width(), image.height(), image.pixels().to_vec(), &watch);
    let mut prepared = rqrr::PreparedImage::prepare(canvas);
    let mut found = read(&mut prepared);
    // From here on the picture is only copied from, which is not to be ended.
    watch.left.set(u64::MAX);
    again(&prepared, &watch.rings.take(), &mut found, &mut Limits::new());
    found.retain(|code| !code.text.is_empty());
    by_rows(&mut found);
    found
}

/// Puts codes in the order they are read in. A row is every code whose middle is no lower
/// than the bottom of the highest one in it, so the codes of a row need be neither exactly
/// level nor of one size.
fn by_rows(codes: &mut [Code]) {
    codes.sort_by_key(|code| middle(code.bounds).1);
    let mut rest = codes;
    while let Some(first) = rest.first() {
        let bottom = first.bounds.bottom() * 2;
        let row = rest.partition_point(|code| middle(code.bounds).1 <= bottom).max(1);
        let (row, below) = rest.split_at_mut(row);
        row.sort_by_key(|code| code.bounds.left());
        rest = below;
    }
}

/// The codes `rqrr` finds, or none when the search was ended.
///
/// A code that is not text, or that says nothing, is given as one with no text: there is
/// nothing to paste from it, but its rings are accounted for.
///
/// Ending it means unwinding out of the middle of it, since it has no other way to stop.
/// `resume_unwind` does that without a word to the panic hook. A panic of `rqrr`'s own is
/// caught as well: on a picture it cannot do its sums on, the answer is that it has no code.
fn read(prepared: &mut rqrr::PreparedImage<Canvas>) -> Vec<Code> {
    catch_unwind(AssertUnwindSafe(|| {
        prepared
            .detect_grids()
            .into_iter()
            .filter_map(|grid| {
                let text = match grid.decode() {
                    Ok((_, text)) => text,
                    // Its error correction came out right, so it is a code.
                    Err(rqrr::DeQRError::EncodingError) => String::new(),
                    Err(_) => return None,
                };
                Some(Code { text, bounds: around(&grid.bounds) })
            })
            .collect()
    }))
    .unwrap_or_default()
}

/// Looks again at the rings no code was read from, for as long as `limits` lets it.
///
/// The pieces are cut from the black and white picture `rqrr` made of the whole, so a ring
/// in one is the ring it was: what is dark enough to be ink depends on the width of the
/// picture, and is not worked out a second time.
fn again(
    prepared: &rqrr::PreparedImage<Canvas>,
    rings: &[Bounds],
    found: &mut Vec<Code>,
    limits: &mut Limits,
) {
    let whole = Bounds::new(0, 0, prepared.width() as i32, prepared.height() as i32);
    // An oddly shaped ring is in no code, and is what sends `rqrr` thousands of pixels away.
    let mut done: Vec<bool> = rings
        .iter()
        .map(|ring| !square(*ring) || found.iter().any(|code| holds(code.bounds, *ring)))
        .collect();
    for Set { of, place, .. } in sets(rings, &done, whole) {
        if of.iter().any(|ring| done[*ring]) {
            continue;
        }
        limits.misses = limits.misses.saturating_sub(POINTS * POINTS / 2);
        let left = limits.pieces.min(limits.misses);
        if left == 0 {
            return;
        }
        if !patterned(prepared, of.map(|ring| rings[ring])) {
            continue;
        }
        let (codes, looks) = piece(prepared, place, left);
        limits.pieces = limits.pieces.saturating_sub(looks);
        let mut read = false;
        for code in codes {
            if found.iter().any(|known| holds(known.bounds, code.bounds)) {
                continue;
            }
            for (done, ring) in done.iter_mut().zip(rings) {
                *done |= holds(code.bounds, *ring);
            }
            read |= !code.text.is_empty();
            found.push(code);
        }
        if !read {
            limits.misses = limits.misses.saturating_sub(looks);
        }
    }
}

/// How many looks the second look at a picture still has.
#[derive(Debug)]
struct Limits {
    pieces: u64,
    misses: u64,
}

impl Limits {
    const fn new() -> Self {
        Self { pieces: PIECES, misses: MISSES }
    }
}

/// Three rings that could be in one code.
#[derive(Debug)]
struct Set {
    oddness: f64,
    /// Which rings, in the order they were found.
    of: [usize; 3],
    /// Where the whole code would be.
    place: Bounds,
}

/// Every three rings that could be in one code, each three once, and the ones to try first
/// at the front.
fn sets(rings: &[Bounds], done: &[bool], whole: Bounds) -> Vec<Set> {
    let mut sets = Vec::new();
    for corner in (0..rings.len()).filter(|ring| !done[*ring]).take(CORNERS) {
        let near = neighbours(corner, rings, done);
        for (index, &first) in near.iter().enumerate() {
            for &second in near.iter().take(index) {
                let mut of = [corner, first, second];
                of.sort_unstable();
                let three = of.map(|ring| rings[ring]);
                let Some(place) = one_code(three) else { continue };
                let place = overlap(place, whole);
                if place.is_empty() {
                    continue;
                }
                sets.push(Set { oddness: oddness(three, place), of, place });
            }
        }
    }
    // The same three are found from each of them.
    sets.sort_unstable_by(|a, b| a.oddness.total_cmp(&b.oddness).then(a.of.cmp(&b.of)));
    sets.dedup_by_key(|set| set.of);
    sets
}

/// How little three rings look like those of one code: how many times larger than the rings
/// the place is, and how unlike each other they are.
///
/// The rings noise makes are small, far apart and of any shape. With the smallest place
/// first instead, the junk between them used up the limit before a code that fills the
/// screen had its turn.
fn oddness(rings: [Bounds; 3], place: Bounds) -> f64 {
    let spread = |sides: [i32; 3]| {
        let (small, large) = sides
            .iter()
            .fold((i32::MAX, 1), |(small, large), side| (small.min(*side), large.max(*side)));
        f64::from(large) / f64::from(small.max(1))
    };
    let (widths, heights) = (rings.map(|ring| ring.width), rings.map(|ring| ring.height));
    let area = |of: Bounds| f64::from(of.width) * f64::from(of.height);
    let unlike = spread(widths) * spread(heights);
    area(place) / rings.map(area).iter().sum::<f64>().max(1.0) * unlike * unlike
}

/// Whether what is between three rings is about half ink, as every code is.
///
/// A code is masked for that: the one of eight patterns that leaves dark and light most
/// even is laid over it. Between three icons on a page there is hardly any ink, and a page
/// with 160 of them took half a second longer when this was not asked first.
fn patterned(prepared: &rqrr::PreparedImage<Canvas>, [corner, first, second]: [Bounds; 3]) -> bool {
    let ((ax, ay), (bx, by)) = (between(corner, first), between(corner, second));
    let (x, y) = middle(corner);
    let points = POINTS as i64;
    let (mut ink, mut all) = (0, 0);
    for along in 0..points {
        for beside in 0..points - along {
            // The three middles are in the picture, and so is every point between them.
            let x = i64::from(x / 2) + (ax * along + bx * beside) / points;
            let y = i64::from(y / 2) + (ay * along + by * beside) / points;
            ink += i32::from(prepared.get_pixel_at(x as usize, y as usize) != 0);
            all += 1;
        }
    }
    ink * 4 >= all && ink * 4 <= all * 3
}

/// The codes in one piece of the picture, and how often the search looked at it: `limit`
/// times at most for trying the rings, and more only for finding them.
fn piece(prepared: &rqrr::PreparedImage<Canvas>, place: Bounds, limit: u64) -> (Vec<Code>, u64) {
    let (width, height) = (place.width as u32, place.height as u32);
    let pixels: Vec<u8> = (place.top()..place.bottom())
        .flat_map(|y| (place.left()..place.right()).map(move |x| (x as usize, y as usize)))
        // Anything but white is ink, whatever colour it has been filled with since.
        .map(|(x, y)| u8::from(prepared.get_pixel_at(x, y) != 0))
        .collect();
    let watch = Watch::new(limit);
    let canvas = Canvas::new(width, height, pixels, &watch);
    let mut codes = read(&mut rqrr::PreparedImage::without_preparation(canvas));
    for code in &mut codes {
        code.bounds.x += place.x;
        code.bounds.y += place.y;
    }
    // Finding the rings looks at every pixel five to ten times.
    let scan = u64::from(width) * u64::from(height) * 8;
    (codes, scan + limit - watch.left.get())
}

/// The rings that could be in one code with this one, the nearest first: about its size,
/// and no further off than the largest code there is puts them.
fn neighbours(corner: usize, rings: &[Bounds], done: &[bool]) -> Vec<usize> {
    let Some(ring) = rings.get(corner).copied() else { return Vec::new() };
    let side = ring.width.max(ring.height);
    let mut near: Vec<(i64, usize)> = rings
        .iter()
        .zip(done)
        .enumerate()
        .filter(|(index, (_, done))| *index != corner && !**done)
        .filter_map(|(index, (other, _))| {
            let theirs = other.width.max(other.height);
            let alike = side.max(theirs) <= side.min(theirs) * 2;
            // A ring is seven modules wide, and the middles of two in one code are 14 to 170
            // modules apart: 2 to 24 times its width, and less by the root of two when the
            // code stands on its corner.
            let (x, y) = between(ring, *other);
            let (apart, side) = (x * x + y * y, i64::from(side));
            let reach = apart >= side * side && apart <= 28 * 28 * side * side;
            (alike && reach).then_some((apart, index))
        })
        .collect();
    near.sort_by_key(|(apart, _)| *apart);
    near.truncate(NEIGHBOURS);
    near.into_iter().map(|(_, index)| index).collect()
}

/// The place a code with these three rings would be in, if there can be one.
///
/// Which ring is the corner between the other two is plain on a code seen from the front.
/// On one that leans it can be any of them, and then the place is large enough for each.
fn one_code([a, b, c]: [Bounds; 3]) -> Option<Bounds> {
    [cornered(a, b, c), cornered(b, a, c), cornered(c, a, b)]
        .into_iter()
        .flatten()
        .reduce(|one, other| one.union(other))
}

/// The place a code would be in, if these can be its corner and the two rings beside it.
///
/// They can when one is no more than twice as far from the corner as the other, and the two
/// are within 42 degrees of square to each other. A code on a poster in a photograph is seen
/// from the side, and `rqrr` follows that a long way. Within 20 degrees, which this once
/// was, one drawn at 0.65 of its height was lost where noise ended the first search.
fn cornered(corner: Bounds, first: Bounds, second: Bounds) -> Option<Bounds> {
    let ((ax, ay), (bx, by)) = (between(corner, first), between(corner, second));
    let (a, b) = (ax * ax + ay * ay, bx * bx + by * by);
    let dot = ax * bx + ay * by;
    if a.max(b) > 4 * a.min(b) || dot * dot * 9 > 4 * a * b {
        return None;
    }
    // The fourth corner has no ring, so it is where the other three put it.
    let fourth = Bounds::new(
        first.x + second.x - corner.x,
        first.y + second.y - corner.y,
        corner.width,
        corner.height,
    );
    let all = corner.union(first).union(second).union(fourth);
    // The white margin a code has is four modules, a little over half a ring.
    let margin = corner.width.max(corner.height) * 2 / 3;
    Some(Bounds::new(
        all.x - margin,
        all.y - margin,
        all.width + 2 * margin,
        all.height + 2 * margin,
    ))
}

/// Whether a ring is no more than twice as long as it is wide, which one in a code is
/// however it is turned, unless the code is seen from far to one side.
fn square(ring: Bounds) -> bool {
    ring.width.max(ring.height) <= ring.width.min(ring.height) * 2
}

/// How far the middle of one box is from another's, in whole pixels.
fn between(from: Bounds, to: Bounds) -> (i64, i64) {
    let (fx, fy) = middle(from);
    let (tx, ty) = middle(to);
    ((i64::from(tx) - i64::from(fx)) / 2, (i64::from(ty) - i64::from(fy)) / 2)
}

/// The middle of a box, in half pixels.
const fn middle(of: Bounds) -> (i32, i32) {
    (of.x * 2 + of.width, of.y * 2 + of.height)
}

/// Whether the middle of `inner` is in `outer`.
const fn holds(outer: Bounds, inner: Bounds) -> bool {
    let (x, y) = middle(inner);
    x >= outer.left() * 2
        && x <= outer.right() * 2
        && y >= outer.top() * 2
        && y <= outer.bottom() * 2
}

fn overlap(one: Bounds, other: Bounds) -> Bounds {
    let (x, y) = (one.left().max(other.left()), one.top().max(other.top()));
    Bounds::new(x, y, one.right().min(other.right()) - x, one.bottom().min(other.bottom()) - y)
}

/// What is known of a search while it runs.
#[derive(Debug)]
struct Watch {
    /// How often the pixels may still be looked at.
    left: Cell<u64>,
    rings: RefCell<Vec<Bounds>>,
}

impl Watch {
    fn new(limit: u64) -> Rc<Self> {
        Rc::new(Self { left: Cell::new(limit), rings: RefCell::new(Vec::new()) })
    }

    /// Counts one look, or ends the search if there have been enough.
    fn look(&self) {
        match self.left.get() {
            0 => resume_unwind(Box::new("enough")),
            left => self.left.set(left - 1),
        }
    }

    /// Notes a pixel of a ring: of the last one, or of a new one.
    #[cold]
    fn ring(&self, x: u32, y: u32, new: bool) {
        let here = Bounds::new(x as i32, y as i32, 1, 1);
        let mut rings = self.rings.borrow_mut();
        match rings.last_mut() {
            Some(ring) if !new => *ring = ring.union(here),
            _ => rings.push(here),
        }
    }
}

/// The picture `rqrr` searches, which counts the looks at it.
///
/// `rqrr` takes any picture that implements the `image` crate's traits, and copies it for
/// every three rings it tries. A copy counts on the same counter.
#[derive(Debug)]
struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    /// Set when the first three rings are tried. Finding the rings takes about as long for
    /// every picture of a size, and counting that as well made it half as slow again.
    counting: Cell<bool>,
    /// The last colour painted, which is how one ring is told from the next.
    painted: u8,
    watch: Rc<Watch>,
}

impl Canvas {
    fn new(width: u32, height: u32, pixels: Vec<u8>, watch: &Rc<Watch>) -> Self {
        let (counting, watch) = (Cell::new(false), Rc::clone(watch));
        Self { width, height, pixels, counting, painted: 0, watch }
    }

    fn look(&self) {
        if self.counting.get() {
            self.watch.look();
        }
    }

    fn at(&self, x: u32, y: u32) -> usize {
        y as usize * self.width as usize + x as usize
    }
}

impl Clone for Canvas {
    fn clone(&self) -> Self {
        self.counting.set(true);
        let watch = &self.watch;
        // A copy costs what looking at one pixel in eight does.
        watch.left.set(watch.left.get().saturating_sub(self.pixels.len() as u64 / 8));
        Self {
            width: self.width,
            height: self.height,
            pixels: self.pixels.clone(),
            counting: Cell::new(true),
            painted: self.painted,
            watch: Rc::clone(watch),
        }
    }
}

impl GenericImageView for Canvas {
    type Pixel = Luma<u8>;

    /// Counted as well: off the edge of the picture `rqrr` asks for its size at every step
    /// and for no pixel, and it can take thousands of millions of steps out there.
    fn dimensions(&self) -> (u32, u32) {
        self.look();
        (self.width, self.height)
    }

    fn get_pixel(&self, x: u32, y: u32) -> Luma<u8> {
        self.look();
        Luma([self.pixels[self.at(x, y)]])
    }
}

impl GenericImage for Canvas {
    #[allow(deprecated)]
    fn get_pixel_mut(&mut self, x: u32, y: u32) -> &mut Luma<u8> {
        let at = self.at(x, y);
        Luma::from_slice_mut(&mut self.pixels[at..=at])
    }

    fn put_pixel(&mut self, x: u32, y: u32, Luma([colour]): Luma<u8>) {
        if colour == RING {
            self.watch.ring(x, y, self.painted != RING);
        }
        self.painted = colour;
        let at = self.at(x, y);
        self.pixels[at] = colour;
    }

    #[allow(deprecated)]
    fn blend_pixel(&mut self, x: u32, y: u32, pixel: Luma<u8>) {
        self.put_pixel(x, y, pixel);
    }
}

/// The box around a grid's four corners, which `rqrr` gives in the order it found them.
fn around(corners: &[rqrr::Point; 4]) -> Bounds {
    let xs = corners.iter().map(|point| point.x);
    let ys = corners.iter().map(|point| point.y);
    let (left, right) = (xs.clone().min().unwrap_or(0), xs.max().unwrap_or(0));
    let (top, bottom) = (ys.clone().min().unwrap_or(0), ys.max().unwrap_or(0));
    Bounds::new(left, top, right - left, bottom - top)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;

    /// A real QR code, drawn at `scale` pixels a module with the four-module quiet zone
    /// the standard asks for, somewhere inside a `width` x `height` page.
    pub(crate) fn drawn(payload: &str, scale: u32, at: (u32, u32), size: (u32, u32)) -> Gray {
        drawn_bytes(payload.as_bytes(), scale, at, size)
    }

    fn drawn_bytes(payload: &[u8], scale: u32, at: (u32, u32), size: (u32, u32)) -> Gray {
        let code = qrcode::QrCode::new(payload).expect("a code");
        let modules = code.width() as u32;
        let colours = code.to_colors();
        let mut pixels = vec![255u8; (size.0 as usize) * (size.1 as usize)];
        let quiet = 4 * scale;
        for row in 0..modules {
            for column in 0..modules {
                let dark = colours[(row * modules + column) as usize] == qrcode::Color::Dark;
                if !dark {
                    continue;
                }
                for y in 0..scale {
                    for x in 0..scale {
                        let py = at.1 + quiet + row * scale + y;
                        let px = at.0 + quiet + column * scale + x;
                        if px < size.0 && py < size.1 {
                            pixels[(py as usize) * (size.0 as usize) + px as usize] = 0;
                        }
                    }
                }
            }
        }
        Gray::new(size.0, size.1, pixels).expect("a page")
    }

    #[test]
    fn a_qr_code_on_a_page_is_read_and_located() {
        let page = drawn("https://octosnap.example/help", 4, (60, 40), (400, 400));
        let found = codes(&page);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].text, "https://octosnap.example/help");
        // Roughly where it was drawn, give or take the quiet zone and the corner centres.
        let bounds = found[0].bounds;
        assert!(bounds.left() > 60 && bounds.left() < 120, "{bounds:?}");
        assert!(bounds.width > 60 && bounds.width < 260, "{bounds:?}");
    }

    #[test]
    fn a_payload_that_is_a_url_is_offered_to_open_and_one_that_is_not_is_not() {
        let url = drawn("https://example.com/a", 4, (20, 20), (300, 300));
        assert_eq!(
            codes(&url)[0].target().as_deref(),
            Some("https://example.com/a"),
            "the payload is the link"
        );

        let vcard = "BEGIN:VCARD\nURL:https://example.com\nEND:VCARD";
        let card = drawn(vcard, 4, (20, 20), (400, 400));
        let found = codes(&card);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].text.starts_with("BEGIN:VCARD"));
        assert_eq!(found[0].target(), None, "a card is not a link, even with one inside it");
    }

    #[test]
    fn a_page_with_no_code_on_it_has_no_codes() {
        let blank = Gray::new(200, 200, vec![240; 40_000]).expect("a page");
        assert!(codes(&blank).is_empty());
        let nothing = Gray::new(1, 1, vec![0]).expect("a pixel");
        assert!(codes(&nothing).is_empty());
    }

    #[test]
    fn two_codes_on_one_page_are_two_codes() {
        let mut page = drawn("first", 4, (10, 10), (500, 260));
        let second = drawn("second", 4, (10, 10), (500, 260));
        // Paste the second one's left third into the right of the first.
        for y in 0..260 {
            for x in 0..240 {
                let at = (y as usize) * 500 + (x as usize) + 250;
                if second.at(x, y) == 0 {
                    page = paste(page, at);
                }
            }
        }
        let found = codes(&page);
        assert_eq!(found.len(), 2, "{found:?}");
        let mut payloads: Vec<&str> = found.iter().map(|code| code.text.as_str()).collect();
        payloads.sort_unstable();
        assert_eq!(payloads, vec!["first", "second"]);
    }

    /// Puts what is on `other` onto the page, white margin and all.
    fn put(page: &mut [u8], width: u32, other: &Gray, at: (u32, u32)) {
        for y in 0..other.height() {
            for x in 0..other.width() {
                page[((at.1 + y) * width + at.0 + x) as usize] = other.at(x, y);
            }
        }
    }

    /// Every pixel a grey of its own: the same page for the same seed, always.
    fn noise(width: u32, height: u32, mut seed: u64) -> Vec<u8> {
        (0..width * height)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 56) as u8
            })
            .collect()
    }

    /// A code turned by `degrees` about the middle of its page.
    fn turned(payload: &str, degrees: f64) -> Gray {
        let flat = drawn(payload, 6, (0, 0), (222, 222));
        let (sin, cos) = degrees.to_radians().sin_cos();
        let pixels = (0..400 * 400)
            .map(|at| {
                let (x, y) = (f64::from(at % 400) - 200.0, f64::from(at / 400) - 200.0);
                let (u, v) = (x * cos + y * sin + 111.0, y * cos - x * sin + 111.0);
                let inside = (0.0..222.0).contains(&u) && (0.0..222.0).contains(&v);
                if inside { flat.at(u as u32, v as u32) } else { 255 }
            })
            .collect();
        Gray::new(400, 400, pixels).expect("a page")
    }

    fn texts(page: &Gray) -> Vec<String> {
        codes(page).into_iter().map(|code| code.text).collect()
    }

    #[test]
    fn a_code_is_read_large_small_dense_and_turned() {
        let url = "https://octosnap.example/help";
        // Three pages' worth of sizes: 30 pixels a module, and one.
        assert_eq!(texts(&drawn(url, 30, (20, 20), (1200, 1200))), [url]);
        assert_eq!(texts(&drawn(url, 1, (100, 60), (300, 200))), [url]);
        let long = "a long payload, ".repeat(75);
        assert_eq!(texts(&drawn(&long, 3, (10, 10), (500, 500))), [long]);
        for degrees in [10.0, 30.0, 45.0, 200.0] {
            assert_eq!(texts(&turned(url, degrees)), [url], "turned by {degrees}");
        }
    }

    #[test]
    fn a_sheet_of_labels_is_read_whole_and_in_the_order_it_is_read_in() {
        // `rqrr` alone takes the ring of one label for the corner of the next, and read
        // four of these twelve.
        let (width, height) = (900, 700);
        let mut page = vec![255; (width * height) as usize];
        let names: Vec<String> = (0..12).map(|label| format!("label-{label:02}")).collect();
        for (at, name) in (0u32..).zip(&names) {
            let label = drawn(name, 5, (0, 0), (145, 145));
            put(&mut page, width, &label, (30 + (at % 4) * 205, 20 + (at / 4) * 205));
        }
        let page = Gray::new(width, height, page).expect("a page");
        assert_eq!(texts(&page), names);
        // Where each is, on the whole page and not in the piece it was read from.
        let last = codes(&page)[11].bounds;
        assert!((640..700).contains(&last.left()), "{last:?}");
        assert!((430..490).contains(&last.top()), "{last:?}");
    }

    #[test]
    fn a_search_that_noise_would_keep_going_is_ended_and_the_code_in_it_is_read() {
        let (width, height) = (1000, 800);
        let mut page = noise(width, height, 19);
        let url = "https://octosnap.example/abcd";
        put(&mut page, width, &drawn(url, 4, (0, 0), (148, 148)), (333, 266));
        let page = Gray::new(width, height, page).expect("a page");

        // The noise has rings of its own, and `rqrr` does not come back from trying them
        // with the code's until it has looked at the page ten times as often as it may.
        assert!(is_ended(&page));
        assert_eq!(texts(&page), [url]);
    }

    /// Whether the first search of a page is ended, and finds nothing by that.
    fn is_ended(page: &Gray) -> bool {
        let watch = Watch::new(SEARCH);
        let canvas = Canvas::new(page.width(), page.height(), page.pixels().to_vec(), &watch);
        let found = read(&mut rqrr::PreparedImage::prepare(canvas));
        found.is_empty() && watch.left.get() == 0
    }

    #[test]
    fn a_code_seen_from_the_side_is_read_out_of_noise_as_well() {
        // As on a poster in a photograph: 0.65 of its height, or leaning over by 0.4.
        let url = "https://octosnap.example/abcd";
        let flat = drawn(url, 6, (0, 0), (222, 222));
        let (width, height) = (1000, 800);
        for (seed, down, over) in [(58, 0.65, 0.0), (89, 0.65, 0.0), (16, 1.0, 0.4)] {
            let mut page = noise(width, height, seed);
            for y in 0..height {
                for x in 0..width {
                    let v = (f64::from(y) - 300.0) / down;
                    let u = f64::from(x) - 400.0 - v * over;
                    if (0.0..222.0).contains(&u) && (0.0..222.0).contains(&v) {
                        page[(y * width + x) as usize] = flat.at(u as u32, v as u32);
                    }
                }
            }
            let page = Gray::new(width, height, page).expect("a page");
            assert!(is_ended(&page), "{seed} {down} {over}");
            assert_eq!(texts(&page), [url], "{seed} {down} {over}");
        }
    }

    /// What the second look at a page took, and how many codes with text it ended up with.
    fn spent(page: &Gray) -> (u64, usize) {
        let watch = Watch::new(SEARCH);
        let canvas = Canvas::new(page.width(), page.height(), page.pixels().to_vec(), &watch);
        let mut prepared = rqrr::PreparedImage::prepare(canvas);
        let mut found = read(&mut prepared);
        watch.left.set(u64::MAX);
        let mut limits = Limits::new();
        again(&prepared, &watch.rings.take(), &mut found, &mut limits);
        (PIECES - limits.pieces, found.iter().filter(|code| !code.text.is_empty()).count())
    }

    #[test]
    fn codes_that_cannot_be_read_are_not_tried_for_long() {
        let (width, height) = (1500, 1000);
        let sheet = |label: &Gray| {
            let mut page = vec![255; (width * height) as usize];
            for at in 0..6 {
                put(&mut page, width, label, (30 + (at % 3) * 490, 20 + (at / 3) * 490));
            }
            Gray::new(width, height, page).expect("a page")
        };
        // One letter of Latin-1, which is not UTF-8. The code itself is whole, so once is
        // enough for each.
        let mut latin = vec![b'a'; 60];
        latin[30] = 0xE9;
        let (looks, read) = spent(&sheet(&drawn_bytes(&latin, 6, (0, 0), (300, 300))));
        assert_eq!(read, 0);
        assert!(looks < 6 * 3_000_000, "{looks}");

        // With more than its error correction can mend. Every three rings on the page are
        // worth a try then, and only the limit ends that.
        let mut spoiled = drawn("q".repeat(200).as_str(), 6, (0, 0), (450, 450));
        spoiled = Gray::new(450, 450, spoilt(&spoiled)).expect("a label");
        let (looks, read) = spent(&sheet(&spoiled));
        assert_eq!(read, 0);
        // The rings of the last piece are paid for after they were found, and there is no
        // piece larger than the page. Without `MISSES` this takes all of `PIECES`.
        assert!(looks > MISSES / 2 && looks < 32_000_000, "{looks}");
    }

    /// The label with the quarter that has no ring painted over in stripes.
    fn spoilt(label: &Gray) -> Vec<u8> {
        let (width, height) = (label.width(), label.height());
        let striped =
            |x: u32, y: u32| x > width / 2 && y > height / 2 && x < width - 24 && y < height - 24;
        (0..width * height)
            .map(|at| (at % width, at / width))
            .map(|(x, y)| if striped(x, y) { (x / 6 % 2 * 255) as u8 } else { label.at(x, y) })
            .collect()
    }

    #[test]
    fn codes_are_given_by_rows_whatever_their_sizes_and_however_level() {
        let order = |boxes: &[Bounds]| {
            let code =
                |(at, bounds): (usize, &Bounds)| Code { text: at.to_string(), bounds: *bounds };
            // Back to front, so that no order is right by itself.
            let mut codes: Vec<Code> = boxes.iter().enumerate().map(code).rev().collect();
            by_rows(&mut codes);
            codes
                .into_iter()
                .map(|code| code.text.parse().expect("a number"))
                .collect::<Vec<usize>>()
        };
        // Each column a pixel or two higher or lower than the one before, anywhere on a page.
        for down in 0..160 {
            for step in [-2, -1, 1, 2] {
                let sheet: Vec<Bounds> = (0..12)
                    .map(|at| (at % 4, at / 4))
                    .map(|(x, y)| Bounds::new(x * 205, 20 + down + y * 205 + x * step, 110, 110))
                    .collect();
                assert_eq!(order(&sheet), (0..12).collect::<Vec<_>>(), "{down} {step}");
            }
        }
        // Two rows of small ones and then two large.
        let mixed: Vec<Bounds> = [(100, 108, 60), (400, 108, 60), (100, 258, 60), (400, 258, 60)]
            .into_iter()
            .chain([(100, 553, 400), (700, 553, 400)])
            .map(|(x, y, side)| Bounds::new(x, y, side, side))
            .collect();
        assert_eq!(order(&mixed), [0, 1, 2, 3, 4, 5]);
        assert!(order(&[]).is_empty());
    }

    #[test]
    fn three_rings_are_one_code_only_where_a_code_would_have_them() {
        let ring = |x, y| Bounds::new(x, y, 28, 28);
        let corner = ring(100, 100);
        let place = one_code([corner, ring(220, 100), ring(100, 220)]).expect("a code");
        // All four corners, the one with no ring too, and the white margin.
        assert!(place.left() <= 84 && place.top() <= 84, "{place:?}");
        assert!(place.right() >= 264 && place.bottom() >= 264, "{place:?}");
        assert!(place.right() < 300 && place.bottom() < 300, "{place:?}");
        assert!(one_code([corner, ring(220, 100), ring(340, 100)]).is_none(), "in a row");
        assert!(one_code([corner, ring(220, 100), ring(100, 500)]).is_none(), "far from square");
        // Leaning so far that any of the three could be the corner: the place has the fourth
        // corner of each.
        let place = one_code([corner, ring(220, 100), ring(160, 204)]).expect("a code");
        for fourth in [ring(280, 204), ring(40, 204), ring(160, -4)] {
            assert!(holds(place, fourth), "{fourth:?} in {place:?}");
        }

        let rings = [corner, ring(220, 100), ring(1500, 100), Bounds::new(100, 220, 90, 90)];
        assert_eq!(neighbours(0, &rings, &[false; 4]), [1]);
        assert!(neighbours(0, &rings, &[false, true, false, false]).is_empty());
        assert!(square(corner) && square(Bounds::new(0, 0, 28, 42)));
        assert!(!square(Bounds::new(0, 0, 28, 57)));
    }

    #[test]
    fn three_rings_are_tried_once_and_the_likeliest_first() {
        let ring = |x, y, side| Bounds::new(x, y, side, side);
        // A code, and three smaller rings as far apart as its own.
        let code = [ring(400, 400, 40), ring(600, 400, 40), ring(400, 600, 40)];
        let junk = [ring(30, 30, 21), ring(230, 30, 24), ring(30, 230, 29)];
        let rings = [junk, code].concat();
        let whole = Bounds::new(0, 0, 1000, 1000);
        let sets = sets(&rings, &[false; 6], whole);
        assert_eq!(sets[0].of, [3, 4, 5]);
        let mut each: Vec<_> = sets.iter().map(|set| set.of).collect();
        each.sort_unstable();
        each.dedup();
        assert_eq!(each.len(), sets.len());
        assert!(each.contains(&[0, 1, 2]));
        assert!(sets.iter().all(|set| overlap(set.place, whole) == set.place));
    }

    #[test]
    fn three_icons_are_not_a_code_for_looking_like_its_corners() {
        // The rings of a real code, and then nothing but those rings.
        let code = drawn("https://octosnap.example/help", 4, (20, 20), (200, 200));
        let found = |page: &Gray| {
            let watch = Watch::new(SEARCH);
            let canvas = Canvas::new(200, 200, page.pixels().to_vec(), &watch);
            let mut prepared = rqrr::PreparedImage::prepare(canvas);
            let _ = read(&mut prepared);
            watch.left.set(u64::MAX);
            let rings = watch.rings.take();
            assert_eq!(rings.len(), 3, "{rings:?}");
            (patterned(&prepared, [rings[0], rings[1], rings[2]]), rings)
        };
        let (patterned, rings) = found(&code);
        assert!(patterned);

        let mut icons = vec![255; 200 * 200];
        for ring in rings {
            let icon = code.crop(ring).expect("a ring");
            put(&mut icons, 200, &icon, (ring.x as u32, ring.y as u32));
        }
        let icons = Gray::new(200, 200, icons).expect("a page");
        assert!(!found(&icons).0);
        assert!(codes(&icons).is_empty());
    }

    fn paste(page: Gray, at: usize) -> Gray {
        let (width, height) = (page.width(), page.height());
        let mut pixels = page.pixels().to_vec();
        if let Some(pixel) = pixels.get_mut(at) {
            *pixel = 0;
        }
        Gray::new(width, height, pixels).expect("a page")
    }
}
