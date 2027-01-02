// SPDX-License-Identifier: GPL-3.0-or-later

//! `ANN-33` (D184): the document as SVG or PDF, with the marks as vectors over the picture.
//!
//! Two layers, from the one node tree the canvas and the PNG export draw (`spec/05` §6).
//! The picture -- the base image, a background, and the objects that belong to the picture:
//! redactions, inserted pictures and spotlights -- is flattened into one image at the
//! export scale. The marks over it -- shapes, arrows, strokes, text and badges -- are drawn
//! into cairo's SVG or PDF surface as paths and glyphs (`gsk::RenderNode::draw`). The
//! picture is flattened *with* its redactions on purpose: drawn as layers, the capture
//! would be in the file whole, under the thing that was meant to hide part of it.
//!
//! The page is the picture's size on the screen it was taken from: the capture's pixels
//! divided by its scale, in CSS pixels for SVG and at 96 to the inch for PDF. The image in
//! it keeps every pixel the PNG export would have.

use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use gtk::prelude::*;
use gtk::{cairo, gdk, glib, gsk};
use octosnap_scene::Scene;
use tracing::{debug, info, warn};

use super::nodes::Part;
use super::pending::Work;
use super::window::Editor;

/// PDF's points per CSS pixel: 72 to the inch against 96.
const POINTS_PER_PIXEL: f64 = 0.75;

/// The two vector formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vector {
    Svg,
    Pdf,
}

impl Vector {
    /// The format a file's name asks for, if it is one of these.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "svg" => Some(Self::Svg),
            "pdf" => Some(Self::Pdf),
            _ => None,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Svg => "SVG",
            Self::Pdf => "PDF",
        }
    }
}

impl Editor {
    /// Writes the document to `path` as `format`, and hands `then` the document that was
    /// written, or `None` if it was not.
    ///
    /// A PDF is written before this returns. An SVG carries its picture as a PNG, and
    /// cairo's encode of a large photograph takes seconds, so that is done on a worker
    /// first and the file is written when it has. It is cairo's encoder there too, so the
    /// file is the one it would have written: the `png` crate's strongest setting was up
    /// to 2.5 % larger on photographs. What is drawn meanwhile is not in the file, and a
    /// close waits for it ([`Self::settle_pending`]).
    pub(super) fn export_vector(
        self: &Rc<Self>,
        path: &Path,
        format: Vector,
        then: impl FnOnce(&Editor, Option<Scene>) + 'static,
    ) {
        let started = Instant::now();
        // A paste still being written was asked for first, and belongs in this.
        self.settle(Work::Picture);
        let Some(scene) = self.canvas.scene() else { return then(self, None) };
        let scale = self.export_scale();
        let rendered = self.canvas.render_part(scale, Part::Picture).and_then(|texture| {
            let marks = self.canvas.marks_node(&texture, scale);
            Premultiplied::of(&texture).map(|picture| (picture, marks))
        });
        let Some((picture, marks)) = rendered else {
            warn!("nothing to export");
            return then(self, None);
        };
        let canvas = scene.canvas;
        // Document units are the capture's pixels; its scale makes them the desktop's.
        let capture_scale = self.capture.scale;
        let per_unit = 1.0 / capture_scale.max(f64::EPSILON);
        let page = Page { width: canvas.width, height: canvas.height, per_unit, scale };
        let path = path.to_path_buf();
        let pixels = picture.clone();
        let finish = move |editor: &Editor, png: Option<Vec<u8>>| {
            let written = match format {
                Vector::Svg => write_svg(&path, &page, &picture, png, marks.as_ref()),
                Vector::Pdf => write_pdf(&path, &page, &picture, marks.as_ref()),
            };
            if let Err(e) = written {
                warn!(path = %path.display(), format = format.name(), "the export failed: {e}");
                then(editor, None);
                return false;
            }
            let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            // The canvas and both scales too, which `check-vector.py` needs to read
            // the file back against a PNG export of the same document.
            info!(
                path = %path.display(),
                format = format.name(),
                width = format!("{:.1}", canvas.width * per_unit),
                height = format!("{:.1}", canvas.height * per_unit),
                canvas = format!(
                    "{:.2} {:.2} {:.2} {:.2}",
                    canvas.x, canvas.y, canvas.width, canvas.height
                ),
                capture_scale = format!("{capture_scale:.4}"),
                picture_scale = format!("{scale:.4}"),
                picture = format!("{}x{}", picture.width, picture.height),
                marks = marks.is_some(),
                bytes,
                ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0),
                "exported as vectors"
            );
            then(editor, Some(scene));
            true
        };
        if format == Vector::Pdf {
            finish(self, None);
            return;
        }
        debug!(
            main_ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0),
            "encoding the SVG's picture"
        );
        self.on_worker_then(
            Work::Vector,
            move || pixels.png().inspect_err(|e| warn!("no PNG from the worker: {e}")).ok(),
            // With none from the worker, cairo encodes it as the file is written.
            move |editor, png| finish(editor, png.flatten()),
        );
    }
}

/// The document's size, and how its units become the page's.
struct Page {
    /// In document units.
    width: f64,
    height: f64,
    /// The page's units -- CSS pixels -- per document unit.
    per_unit: f64,
    /// The picture's pixels per document unit.
    scale: f64,
}

/// `png` is the picture already encoded, which cairo then puts in the file as it is.
fn write_svg(
    path: &Path,
    page: &Page,
    picture: &Premultiplied,
    png: Option<Vec<u8>>,
    marks: Option<&gsk::RenderNode>,
) -> Result<(), String> {
    let image = picture.image()?;
    if let Some(png) = png {
        image.set_mime_data("image/png", png).map_err(|e| e.to_string())?;
    }
    let mut surface =
        cairo::SvgSurface::new(page.width * page.per_unit, page.height * page.per_unit, Some(path))
            .map_err(|e| e.to_string())?;
    surface.set_document_unit(cairo::SvgUnit::Px);
    let cr = cairo::Context::new(&surface).map_err(|e| e.to_string())?;
    draw(&cr, page.per_unit, page.scale, &image, marks)?;
    drop(cr);
    surface.finish();
    surface.status().map_err(|e| e.to_string())
}

fn write_pdf(
    path: &Path,
    page: &Page,
    picture: &Premultiplied,
    marks: Option<&gsk::RenderNode>,
) -> Result<(), String> {
    let per_unit = page.per_unit * POINTS_PER_PIXEL;
    let surface = cairo::PdfSurface::new(page.width * per_unit, page.height * per_unit, path)
        .map_err(|e| e.to_string())?;
    let _ = surface.set_metadata(cairo::PdfMetadata::Creator, "OctoSnap");
    let cr = cairo::Context::new(&surface).map_err(|e| e.to_string())?;
    draw(&cr, per_unit, page.scale, &picture.image()?, marks)?;
    drop(cr);
    surface.finish();
    surface.status().map_err(|e| e.to_string())
}

/// The picture, then the marks over it, in document units scaled to the page's.
fn draw(
    cr: &cairo::Context,
    per_unit: f64,
    scale: f64,
    image: &cairo::ImageSurface,
    marks: Option<&gsk::RenderNode>,
) -> Result<(), String> {
    cr.scale(per_unit, per_unit);
    cr.save().map_err(|e| e.to_string())?;
    cr.scale(1.0 / scale, 1.0 / scale);
    cr.set_source_surface(image, 0.0, 0.0).map_err(|e| e.to_string())?;
    cr.paint().map_err(|e| e.to_string())?;
    cr.restore().map_err(|e| e.to_string())?;
    if let Some(marks) = marks {
        marks.draw(cr);
    }
    Ok(())
}

/// A texture read back as cairo keeps an image: premultiplied, in the byte order cairo's
/// ARGB32 is. The bytes may go to any thread, and each that needs cairo's image makes its
/// own, since a surface may not.
#[derive(Debug, Clone)]
struct Premultiplied {
    bytes: glib::Bytes,
    stride: usize,
    width: i32,
    height: i32,
}

impl Premultiplied {
    fn of(texture: &gdk::Texture) -> Option<Self> {
        let mut downloader = gdk::TextureDownloader::new(texture);
        downloader.set_format(if cfg!(target_endian = "little") {
            gdk::MemoryFormat::B8g8r8a8Premultiplied
        } else {
            gdk::MemoryFormat::A8r8g8b8Premultiplied
        });
        let (bytes, stride) = downloader.download_bytes();
        let (width, height) = (texture.width(), texture.height());
        (width > 0 && height > 0).then_some(Self { bytes, stride, width, height })
    }

    fn image(&self) -> Result<cairo::ImageSurface, String> {
        let (width, height) = (self.width, self.height);
        let format = cairo::Format::ARgb32;
        let stride = format
            .stride_for_width(u32::try_from(width).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        let (rows, row) = (
            usize::try_from(height).map_err(|e| e.to_string())?,
            usize::try_from(stride).map_err(|e| e.to_string())?,
        );
        let used = usize::try_from(width).map_err(|e| e.to_string())? * 4;
        let mut data = vec![0_u8; row * rows];
        for y in 0..rows {
            let from = self
                .bytes
                .get(y * self.stride..y * self.stride + used)
                .ok_or("a short download")?;
            data[y * row..y * row + used].copy_from_slice(from);
        }
        cairo::ImageSurface::create_for_data(data, format, width, height, stride)
            .map_err(|e| e.to_string())
    }

    /// The image as cairo writes it into an SVG: its own PNG encoder, at its own settings.
    fn png(&self) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        self.image()?.write_to_png(&mut bytes).map_err(|e| e.to_string())?;
        Ok(bytes)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gtk::graphene;

    #[test]
    fn the_extension_names_the_format() {
        assert_eq!(Vector::of(Path::new("/a/b.svg")), Some(Vector::Svg));
        assert_eq!(Vector::of(Path::new("Shot.PDF")), Some(Vector::Pdf));
        assert_eq!(Vector::of(Path::new("shot.png")), None);
        assert_eq!(Vector::of(Path::new("svg")), None);
    }

    /// A 4 x 2 red picture taken at a scale of 2, and a blue mark over its right half.
    fn document() -> (Page, gdk::Texture, gsk::RenderNode) {
        let pixels: Vec<u8> = [255, 0, 0, 255].repeat(8);
        let bytes = gtk::glib::Bytes::from_owned(pixels);
        let picture =
            gdk::MemoryTexture::new(4, 2, gdk::MemoryFormat::R8g8b8a8, &bytes, 16).upcast();
        let mark = gsk::ColorNode::new(
            &gdk::RGBA::new(0.0, 0.0, 1.0, 1.0),
            &graphene::Rect::new(2.0, 0.0, 2.0, 2.0),
        )
        .upcast();
        (Page { width: 4.0, height: 2.0, per_unit: 0.5, scale: 1.0 }, picture, mark)
    }

    /// The page is the picture's size on its screen, the picture keeps all its pixels,
    /// and the mark is drawn, not pasted.
    #[test]
    fn an_svg_is_one_image_under_the_marks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.svg");
        let (page, picture, mark) = document();
        let picture = Premultiplied::of(&picture).unwrap();
        write_svg(&path, &page, &picture, None, Some(&mark)).unwrap();
        let svg = std::fs::read_to_string(&path).unwrap();
        assert!(svg.contains(r#"width="2px""#) && svg.contains(r#"height="1px""#), "{svg}");
        assert_eq!(svg.matches("<image").count(), 1, "{svg}");
        assert!(svg.contains(r#"width="4""#) && svg.contains(r#"height="2""#), "{svg}");
        assert!(svg.contains("<path") || svg.contains("<rect"), "{svg}");
        assert!(svg.contains("rgb(0%, 0%, 100%)") || svg.contains("#0000ff"), "{svg}");
    }

    /// The PNG encoded ahead is what cairo would have encoded, so the file is the same to
    /// the byte, over a picture with enough in it for two encoders to differ.
    #[test]
    fn an_svg_with_its_picture_encoded_ahead_is_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let (width, height) = (64_u32, 48_u32);
        let mut state = 1_u32;
        let pixels: Vec<u8> = (0..width * height * 4)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if i % 4 == 3 { 255 } else { state.to_le_bytes()[3] / 8 + (i / 1024) as u8 }
            })
            .collect();
        let bytes = gtk::glib::Bytes::from_owned(pixels);
        let format = gdk::MemoryFormat::R8g8b8a8;
        let texture = gdk::MemoryTexture::new(64, 48, format, &bytes, width as usize * 4).upcast();
        let picture = Premultiplied::of(&texture).unwrap();
        let ahead = std::thread::scope(|scope| scope.spawn(|| picture.png()).join()).unwrap();
        let page = Page { width: 64.0, height: 48.0, per_unit: 1.0, scale: 1.0 };
        let (plain, given) = (dir.path().join("plain.svg"), dir.path().join("given.svg"));
        write_svg(&plain, &page, &picture, None, None).unwrap();
        write_svg(&given, &page, &picture, Some(ahead.unwrap()), None).unwrap();
        let (plain, given) = (numberless(&plain), numberless(&given));
        assert!(plain.len() > 1000, "a picture is in it");
        assert_eq!(plain, given);
    }

    /// The file, less the number cairo gives each picture: it counts them for the run.
    fn numberless(path: &Path) -> String {
        let svg = std::fs::read_to_string(path).unwrap();
        let mut pieces = svg.split("source-");
        let mut out = pieces.next().unwrap_or_default().to_owned();
        for piece in pieces {
            out.push_str("source-");
            out.push_str(piece.trim_start_matches(|c: char| c.is_ascii_digit()));
        }
        out
    }

    /// One image, every pixel of the picture; the mark is not a second one. (The page's
    /// size is in a compressed object stream, which `check-vector.py` reads.)
    #[test]
    fn a_pdf_is_one_image_under_the_marks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.pdf");
        let (page, picture, mark) = document();
        let picture = Premultiplied::of(&picture).unwrap();
        write_pdf(&path, &page, &picture, Some(&mark)).unwrap();
        let pdf = std::fs::read(&path).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(pdf.starts_with(b"%PDF-"));
        assert_eq!(text.matches("/Subtype /Image").count(), 1, "{text}");
        assert!(text.contains("/Width 4") && text.contains("/Height 2"), "{text}");
    }

    /// cairo's ARGB32 is premultiplied, in native byte order, with its own stride.
    #[test]
    fn a_texture_becomes_cairos_image_pixel_for_pixel() {
        let (_, picture, _) = document();
        let mut image = Premultiplied::of(&picture).unwrap().image().unwrap();
        let stride = usize::try_from(image.stride()).unwrap();
        let data = image.data().unwrap();
        let pixel = u32::from_ne_bytes(data[stride..stride + 4].try_into().unwrap());
        assert_eq!(pixel, 0xffff_0000);
    }
}
