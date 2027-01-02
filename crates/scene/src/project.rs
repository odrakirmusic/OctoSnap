// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/05` §8's `.octosnap` project: a zip with the document inside it.
//!
//! ```text
//! manifest.json    { "format": 1, "app": "octosnap", "created": …, "scale": 2.0, "canvas": {…}, "base": "base.png" }
//! base.png         original capture (alpha preserved)
//! objects.json     ordered objects (§5.1)
//! assets/…         inserted images, custom backgrounds referenced by objects
//! thumbnail.png    256 px preview for file managers
//! ```
//!
//! In this crate rather than in the app, because `spec/11` puts it here — "`scene` crate:
//! objects, commands/undo, render-node builders, hit-testing, export via `render_texture`,
//! **project file `.octosnap`**" — and because the container is entirely about the
//! document. The one part that needs a GPU is the **thumbnail**, and it arrives as bytes
//! the caller has already rendered; nothing here draws.
//!
//! Two rules carried over from the rest of the crate:
//!
//! **Images cross as files, never as byte arrays** (`spec/10` §3). [`write`] takes the
//! base image's *path* and copies it in; [`read`] extracts it to a directory the caller
//! names and hands back the path. So a 5K capture is never a `Vec<u8>` in the middle of
//! this crate, and the canvas goes on loading a texture from a file the way it always has.
//!
//! **`objects.json` is written by [`Scene::to_objects_json`]**, which is what
//! `spec/05` §11 item 4 compares byte for byte. A project is that same string in a zip
//! entry, so a round trip through a file is a round trip through the same serialisation —
//! there is no second encoder to disagree with the first.

use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::geometry::Bounds;
use crate::scene::{Base, Scene};
use crate::transform::Orientation;

/// The container's version, in `manifest.json`'s `format`.
///
/// The first thing [`read`] checks. A project written by a later version is refused by name
/// rather than parsed optimistically into a document with pieces missing — `spec/05` §8's
/// whole promise is that reopening "restores full editability", and half a document does
/// not.
///
/// Two since objects gained fields and kinds an older build drops or cannot name (a hidden
/// mark, a label's ink and plate, a tail, a pen's pressure, the magnifier). Every build
/// released before refuses anything but 1, so it now says so instead of showing a hidden
/// mark and saving the project back without it. Format 1 is still read: every field added
/// since has a default that draws the old project as it drew.
pub const FORMAT: u32 = 2;

/// The oldest format [`read`] still opens.
const OLDEST_FORMAT: u32 = 1;

// `spec/05` §8's extension, MIME type and thumbnail size come from `octosnap_core`,
// which the CLI and the `.desktop` file also read: what a project is *called* is shared
// vocabulary, and only what is *inside* it is this module's business.
pub use octosnap_core::project::{
    EXTENSION, LEGACY_EXTENSION, MIME_TYPE, THUMBNAIL_SIZE, is_project,
};

const MANIFEST: &str = "manifest.json";
const OBJECTS: &str = "objects.json";
const THUMBNAIL: &str = "thumbnail.png";
const ASSETS: &str = "assets/";

// How far a project may expand as it is read (D174). A project can come from anywhere, and a
// zip names the size of each entry without having to tell the truth about it: a few
// kilobytes can unpack into gigabytes and fill the memory or the disk. Every limit is far
// past what OctoSnap writes. A 16K-square capture's PNG is under the base's limit, and
// thirty objects are 30 kB of `objects.json`.
#[derive(Debug, Clone, Copy)]
struct Limits {
    manifest: u64,
    objects: u64,
    base: u64,
    asset: u64,
    total: u64,
    entries: usize,
}

const LIMITS: Limits = Limits {
    manifest: 1 << 20,
    objects: 64 << 20,
    base: 1 << 30,
    asset: 256 << 20,
    total: 2 << 30,
    entries: 10_000,
};

/// The widest and tallest a document may say it is, in document units, and the scales it
/// may say it was captured at. Past them a canvas is not a picture anyone took, and the
/// renderer would be asked for a texture no GPU makes.
const SIZE_LIMIT: f64 = 100_000.0;
/// The most a document may cover, in document units squared: 2^30, the app's export guard,
/// which refuses any larger picture. The longest scrolling capture, 64 000 px down an
/// 8K-wide display, is under half of it.
const AREA_LIMIT: f64 = 1_073_741_824.0;
const SCALE_RANGE: std::ops::RangeInclusive<f64> = 0.1..=16.0;

/// `spec/05` §8's `manifest.json`, field for field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub app: String,
    /// Seconds since the epoch, like `spec/05` §5.1's `created` on an object.
    pub created: u64,
    pub scale: f64,
    pub canvas: Bounds,
    /// The base image's name *inside the zip*, never a path into the user's filesystem.
    pub base: String,
    /// The base image's own rect in document units, which is the canvas only until
    /// `spec/05` §4.11's crop or §4.13's padding has moved one of them (D52, D89).
    ///
    /// Added with §4.12's transforms and defaulted on read, so a project written before
    /// it opens the way it always did -- with the canvas standing in for the base, which
    /// is right for every project that was never cropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_size: Option<Bounds>,
    /// `spec/05` §4.12's Rotate and Flip (D91).
    #[serde(default, skip_serializing_if = "Orientation::is_upright")]
    pub orientation: Orientation,
}

impl Manifest {
    /// Refuses sizes and scales no capture has (D174), before anything is unpacked or
    /// drawn at them.
    fn check(&self) -> Result<(), Error> {
        if !self.scale.is_finite() || !SCALE_RANGE.contains(&self.scale) {
            return Err(Error::Invalid("scale"));
        }
        // Each side positive, and the area bounded as well as each side: a canvas no wider
        // and no taller than the limit can still be ten gigapixels, and an empty or inverted
        // one is a document every export quietly declines to draw.
        let fits = |b: Bounds| {
            [b.x, b.y, b.width, b.height].iter().all(|v| v.is_finite() && v.abs() <= SIZE_LIMIT)
                && b.width > 0.0
                && b.height > 0.0
                && b.width * b.height <= AREA_LIMIT
        };
        if !fits(self.canvas) {
            return Err(Error::Invalid("canvas"));
        }
        if self.base_size.is_some_and(|b| !fits(b)) {
            return Err(Error::Invalid("picture's size"));
        }
        Ok(())
    }

    /// The manifest for a scene, with the base named as it will be stored.
    #[must_use]
    pub fn of(scene: &Scene, created: u64) -> Self {
        Self {
            format: FORMAT,
            app: "octosnap".to_owned(),
            created,
            scale: scene.base.scale,
            canvas: scene.canvas,
            base: base_name(&scene.base.file),
            base_size: Some(scene.base.bounds()),
            orientation: scene.base.orientation,
        }
    }
}

/// What can go wrong with a project file.
///
/// Distinct variants because the caller's answer differs for each: a missing entry is a
/// file that is not a project, a future `format` is a file this build is too old for, and
/// an I/O error is the disk. A single "could not open" would make all three look alike in
/// a notification.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Zip(zip::result::ZipError),
    Json(serde_json::Error),
    /// A required entry is not in the archive.
    Missing(&'static str),
    /// `manifest.json` says a `format` this build does not know.
    Format(u32),
    /// An entry, or the whole archive, unpacks past what a project holds (D174).
    TooLarge(&'static str),
    /// `manifest.json` gives a size or a scale no document has (D174).
    Invalid(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Zip(e) => write!(f, "{e}"),
            Self::Json(e) => write!(f, "{e}"),
            Self::Missing(entry) => write!(f, "the project has no {entry}"),
            Self::TooLarge(what) => {
                write!(f, "the project's {what} is larger than a project holds")
            }
            Self::Invalid(what) => write!(f, "the project's {what} is not one a picture can have"),
            Self::Format(version) => {
                write!(f, "the project is format {version} and this build understands {FORMAT}")
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<zip::result::ZipError> for Error {
    fn from(e: zip::result::ZipError) -> Self {
        Self::Zip(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

/// Writes `spec/05` §8's container.
///
/// `base` is the capture's path, read and stored under the name the manifest gives.
/// `thumbnail` is PNG bytes the caller rendered — `None` is allowed and leaves the entry
/// out, which is what an editor with no surface can honestly produce, and `spec/05` §11
/// item 8 asks for it to be there in the case that matters.
///
/// Stored **deflated**, and the base image is a PNG that is already compressed: the win is
/// on `objects.json`, which is pretty-printed for the reason §11 item 4 gives and
/// compresses by about ten to one.
pub fn write(
    path: &Path,
    scene: &Scene,
    base: &Path,
    thumbnail: Option<&[u8]>,
    created: u64,
) -> Result<(), Error> {
    // Never into `path` itself. A save can fail half way -- an inserted picture whose file
    // has gone, a full disk -- and saving a project is most often saving it *again*, over
    // the copy the user already has. Opening the destination first truncated that copy and
    // then failed, which cost the user the very project they were keeping. So the archive
    // is streamed into a sibling and put in the destination's place once it is whole.
    //
    // Through the link where the destination is one, so that the link stays a link.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let partial = partial_path(&target);
    // Made new, never opened through whatever already has the name: the name is
    // predictable, and a link left there would have the archive written wherever it points.
    // One left by an earlier save that died is removed first, link or file.
    let _ = std::fs::remove_file(&partial);
    let opened = std::fs::OpenOptions::new().write(true).create_new(true).open(&partial);
    let Ok(file) = opened else {
        // No sibling to be had: a directory that takes no new file, or a name too long to
        // add to. The archive is made whole in memory instead and written in one go, so the
        // destination is still not opened until nothing but the disk can fail.
        let whole = archive(std::io::Cursor::new(Vec::new()), scene, base, thumbnail, created)?;
        std::fs::write(&target, whole.into_inner())?;
        return Ok(());
    };
    match archive(std::io::BufWriter::new(file), scene, base, thumbnail, created) {
        Ok(out) => settle(out, &partial, &target),
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            Err(e)
        }
    }
}

/// Where a project is written before it takes its destination's place: beside it, so the
/// rename that finishes the save stays on one filesystem, and hidden, so a file manager
/// showing the folder does not flash a second project.
fn partial_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map_or_else(|| "project".to_owned(), |name| name.to_string_lossy().into_owned());
    target.with_file_name(format!(".{name}.{}.partial", std::process::id()))
}

/// Puts a whole archive in its destination's place.
///
/// Removes the partial when it is not known to be whole. Once it is, it is kept unless it
/// has reached the destination, since by then it may be the only good copy there is.
fn settle(
    out: std::io::BufWriter<std::fs::File>,
    partial: &Path,
    target: &Path,
) -> Result<(), Error> {
    let synced = (|| {
        let file = out.into_inner().map_err(std::io::IntoInnerError::into_error)?;
        // The project being replaced keeps the mode it had; a new one gets the default.
        if let Ok(existing) = std::fs::metadata(target) {
            let _ = file.set_permissions(existing.permissions());
        }
        file.sync_all()
    })();
    if let Err(e) = synced {
        let _ = std::fs::remove_file(partial);
        return Err(e.into());
    }
    if std::fs::rename(partial, target).is_err() {
        // A filesystem that will not rename onto the destination. The archive is whole by
        // now, so copying it over is the same single step the fallback in `write` takes.
        //
        // A copy that fails part way has already truncated the destination, so the partial
        // is then the only whole project left: it stays, and the error says where it is.
        if let Err(e) = std::fs::copy(partial, target) {
            return Err(Error::Io(std::io::Error::new(
                e.kind(),
                format!("{e}; the saved project is kept at {}", partial.display()),
            )));
        }
        // The project is in its place, so a partial that will not go is litter beside it,
        // not a save that failed.
        let _ = std::fs::remove_file(partial);
    }
    Ok(())
}

/// Streams `spec/05` §8's container into `out` and hands `out` back once it is finished.
fn archive<W: Write + Seek>(
    out: W,
    scene: &Scene,
    base: &Path,
    thumbnail: Option<&[u8]>,
    created: u64,
) -> Result<W, Error> {
    let mut zip = zip::ZipWriter::new(out);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let manifest = Manifest::of(scene, created);
    zip.start_file(MANIFEST, options)?;
    zip.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;

    // `spec/05` §4.14's inserted images. Copied in and **renamed in the objects**, which
    // is the whole of §8's "a name inside the project's `assets/`, never a path into the
    // user's filesystem": a project that referred to `/home/someone/Pictures/logo.png`
    // would open on the machine it was made on and nowhere else.
    let (scene, assets) = with_assets(scene);
    zip.start_file(OBJECTS, options)?;
    zip.write_all(scene.to_objects_json()?.as_bytes())?;

    for (name, from) in &assets {
        // Stored rather than deflated, for the reason the base is: these are PNGs and
        // JPEGs, and deflating them again costs CPU to make them bigger.
        zip.start_file(
            format!("{ASSETS}{name}"),
            options.compression_method(zip::CompressionMethod::Stored),
        )?;
        let mut source = std::fs::File::open(from)?;
        std::io::copy(&mut source, &mut zip)?;
    }

    // The base image, copied rather than re-encoded: §8 says "original capture (alpha
    // preserved)", and a re-encode is exactly how alpha gets lost.
    //
    // **Stored, not deflated.** A PNG is already compressed, and deflating one again made
    // the 324 021-byte base in the first project written by this code come out at 324 121
    // -- a hundred bytes *larger*, for the CPU cost of compressing a third of a megabyte.
    // The thumbnail is a PNG too and is left deflated only because it is small enough for
    // the difference not to be worth a second code path.
    zip.start_file(&manifest.base, options.compression_method(zip::CompressionMethod::Stored))?;
    let mut source = std::fs::File::open(base)?;
    std::io::copy(&mut source, &mut zip)?;

    if let Some(bytes) = thumbnail {
        zip.start_file(THUMBNAIL, options)?;
        zip.write_all(bytes)?;
    }

    Ok(zip.finish()?)
}

/// The file an object draws a picture from: an inserted image's, or a background's own
/// image (`spec/05` §4.13). Both are §8's "a name inside the project's `assets/`", so both
/// are bundled on write and brought back inside the project on read.
fn asset_file(geometry: &mut crate::object::Geometry) -> Option<&mut String> {
    match geometry {
        crate::object::Geometry::Image { file, .. } => Some(file),
        crate::object::Geometry::Background { params, .. } => match &mut params.background {
            crate::background::Background::Image { file } => Some(file),
            _ => None,
        },
        _ => None,
    }
}

/// The scene with every picture an object names renamed to its name inside `assets/`, and
/// the list of files to copy in under those names.
///
/// De-duplicated by path, so a picture dropped twice is stored once; and made unique by
/// name, so two different files both called `logo.png` do not become one.
fn with_assets(scene: &Scene) -> (Scene, Vec<(String, PathBuf)>) {
    let mut out = scene.clone();
    let mut assets: Vec<(String, PathBuf)> = Vec::new();
    let ids: Vec<_> = out.objects().iter().map(|object| object.id).collect();
    for id in ids {
        let Some(object) = out.get_mut(id) else { continue };
        let Some(file) = asset_file(&mut object.geometry) else { continue };
        let from = PathBuf::from(&*file);
        if let Some((name, _)) = assets.iter().find(|(_, path)| *path == from) {
            *file = name.clone();
            continue;
        }
        let stem = safe_name(&base_name(file)).unwrap_or_else(|| "image.png".to_owned());
        let mut name = stem.clone();
        let mut next = 1_u32;
        while assets.iter().any(|(taken, _)| *taken == name) {
            name = format!("{next}-{stem}");
            next = next.saturating_add(1);
        }
        *file = name.clone();
        assets.push((name, from));
    }
    (out, assets)
}

/// What [`read`] recovered.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    pub scene: Scene,
    /// Where the base image was extracted to. The canvas loads a texture from this.
    pub base: PathBuf,
    pub manifest: Manifest,
    /// Whether the archive carried `spec/05` §8's thumbnail, which §11 item 8 checks.
    pub has_thumbnail: bool,
}

/// Reads `spec/05` §8's container, extracting the base image into `into`.
///
/// The scene comes back with its `base.file` pointing at the extracted path, so the result
/// is a document the editor can open with no further arrangement — which is what §8's
/// "opening a project from a card or history restores full editability" asks for.
pub fn read(path: &Path, into: &Path) -> Result<Opened, Error> {
    read_within(path, into, LIMITS)
}

/// The name of the directory a project at `path` is unpacked into, under the caller's
/// cache: its stem, so a person looking in the cache can tell which is which, and a hash
/// of its full path, so two projects with one name in different folders never share a
/// directory and one never saves the other's picture.
///
/// Always a plain name: a stem that is not one -- the `..` of a file called
/// `...octosnap` -- would put the project somewhere else, and is replaced. The path is
/// resolved first when it can be, so two spellings of one file share their directory. The
/// hash is FNV-1a, written out because it has to name the same directory in every build.
#[must_use]
pub fn unpack_name(path: &Path) -> String {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let hash = resolved
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| octosnap_core::history::is_plain_name(stem))
        .unwrap_or_else(|| "project".to_owned());
    format!("{stem}-{hash:016x}")
}

fn read_within(path: &Path, into: &Path, limits: Limits) -> Result<Opened, Error> {
    // A project that is refused takes back what it unpacked: one refused as too large
    // (D174) has by then written up to its limits, and leaving that behind fills the disk
    // the limits are there to keep. Only what this call made goes, never a file that was
    // already there, and nothing goes on success: the canvas, the cards and the history
    // keep loading the base from where it was unpacked for as long as the capture lives.
    let mut created = Created::default();
    let opened = unpack(path, into, limits, &mut created);
    if opened.is_err() {
        created.remove();
    }
    opened
}

/// The files and directories one [`read`] made, newest last.
#[derive(Default)]
struct Created {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
}

impl Created {
    /// `std::fs::create_dir_all`, noting each directory that was not there before.
    fn dir_all(&mut self, dir: &Path) -> std::io::Result<()> {
        let missing: Vec<PathBuf> = dir
            .ancestors()
            .take_while(|ancestor| std::fs::symlink_metadata(ancestor).is_err())
            .map(Path::to_path_buf)
            .collect();
        // Outermost first, so that removing in reverse empties each before its parent; and
        // noted before they are made, so one made by a call that then failed goes too.
        self.dirs.extend(missing.into_iter().rev());
        std::fs::create_dir_all(dir)
    }

    /// `std::fs::File::create`, noting the file if it was not there before.
    fn file(&mut self, path: &Path) -> std::io::Result<std::fs::File> {
        let new = std::fs::symlink_metadata(path).is_err();
        let file = std::fs::File::create(path)?;
        if new {
            self.files.push(path.to_path_buf());
        }
        Ok(file)
    }

    /// Removes what was made. A directory goes only once it is empty, so one that came to
    /// hold anything else keeps it.
    fn remove(self) {
        for file in self.files.iter().rev() {
            let _ = std::fs::remove_file(file);
        }
        for dir in self.dirs.iter().rev() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

fn unpack(
    path: &Path,
    into: &Path,
    limits: Limits,
    created: &mut Created,
) -> Result<Opened, Error> {
    let file = std::fs::File::open(path)?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file))?;
    if zip.len() > limits.entries {
        return Err(Error::TooLarge("list of files"));
    }

    let manifest = parse_manifest(&entry_to_string(&mut zip, MANIFEST, limits.manifest)?)?;
    let mut unpacked = 0;

    // The base's name is checked rather than trusted. A zip entry is attacker-controlled
    // text, and `..` in it is the path-traversal that turns "open this project" into
    // "write anywhere the user can" -- the reason §8 says assets are "a name inside the
    // project's `assets/`, never a path into the user's filesystem".
    let base_file = safe_name(&manifest.base).ok_or(Error::Missing("usable base image"))?;
    let objects = entry_to_string(&mut zip, OBJECTS, limits.objects)?;
    let has_thumbnail = zip.index_for_name(THUMBNAIL).is_some();

    created.dir_all(into)?;
    let base_path = into.join(&base_file);
    {
        let mut entry = zip.by_name(&manifest.base).map_err(|_| Error::Missing("base image"))?;
        let mut out = created.file(&base_path)?;
        unpacked += copy_limited(&mut entry, &mut out, limits.base, "base image")?;
    }

    // `spec/05` §8's `assets/`, extracted beside the base for the same reason: an object
    // referring to one names it, and the canvas loads it from a file.
    for index in 0..zip.len() {
        let Ok(mut entry) = zip.by_index(index) else { continue };
        // A name that does not decode is no asset an object can name.
        let Ok(name) = entry.name().map(std::borrow::Cow::into_owned) else { continue };
        let Some(asset) = name.strip_prefix(ASSETS) else { continue };
        let Some(asset) = safe_name(asset) else { continue };
        if asset.is_empty() {
            continue;
        }
        let out_dir = into.join("assets");
        created.dir_all(&out_dir)?;
        let mut out = created.file(&out_dir.join(&asset))?;
        unpacked += copy_limited(&mut entry, &mut out, limits.asset, "inserted image")?;
        if unpacked > limits.total {
            return Err(Error::TooLarge("contents"));
        }
    }

    let scene = scene_from(&manifest, &objects, &base_path, into)?;
    Ok(Opened { scene, base: base_path, manifest, has_thumbnail })
}

/// `manifest.json`'s text as [`read`] takes it: parsed, and its format and sizes checked
/// before anything is unpacked. Public so a fuzzer reaches it without a zip's checksums in
/// the way.
pub fn parse_manifest(json: &str) -> Result<Manifest, Error> {
    let manifest: Manifest = serde_json::from_str(json)?;
    if !(OLDEST_FORMAT..=FORMAT).contains(&manifest.format) {
        return Err(Error::Format(manifest.format));
    }
    manifest.check()?;
    Ok(manifest)
}

/// The document [`read`] makes from a checked manifest and `objects.json`'s text, its base
/// at `base_path` and every picture an object names under `into`'s `assets/`. Touches no
/// file. Public for the same fuzzer as [`parse_manifest`].
pub fn scene_from(
    manifest: &Manifest,
    objects: &str,
    base_path: &Path,
    into: &Path,
) -> Result<Scene, Error> {
    // The base's own size where the manifest records it, and the canvas where it does
    // not: every project written before §4.12's transforms existed has the two the same
    // unless it was cropped, and a cropped one reopened as its crop is the behaviour that
    // shipped.
    let rect = manifest.base_size.unwrap_or(manifest.canvas).normalised();
    let mut scene = Scene::new(Base::new(
        base_path.to_string_lossy().into_owned(),
        rect.width,
        rect.height,
        manifest.scale,
    ));
    scene.base.orientation = manifest.orientation;
    scene.load_objects_json(objects)?;
    // §4.14's images, and §4.13's background images, come back pointing at where they were
    // extracted, so a reopened project is a document the canvas can draw with no further
    // arrangement -- the same promise `Opened::base` makes for the capture.
    let assets_dir = into.join("assets");
    let ids: Vec<_> = scene.objects().iter().map(|object| object.id).collect();
    for id in ids {
        let Some(object) = scene.get_mut(id) else { continue };
        let Some(file) = asset_file(&mut object.geometry) else { continue };
        // Always into `assets/`, whatever the object says. `write` only ever stores a bare
        // name here, so anything else was written by hand: left as it was, a path such as
        // `/home/someone/.ssh/id_ed25519` drew nothing and went unnoticed, and the next
        // save copied the file it names into the project -- which the user then sends to
        // whoever made it. Reduced to its last component the way `write` names an asset,
        // it is a picture in this project's own directory or it is nothing.
        let name = safe_name(file)
            .or_else(|| safe_name(&base_name(file)))
            .unwrap_or_else(|| "image.png".to_owned());
        *file = assets_dir.join(name).to_string_lossy().into_owned();
    }
    // The canvas from the manifest, not from the base image's size: `spec/05` §4.11's crop
    // can have made them different, and D52 is the whole decision that they are not the
    // same rectangle.
    scene.canvas = manifest.canvas;
    Ok(scene)
}

/// The last component of a path, as a name inside the archive.
fn base_name(file: &str) -> String {
    Path::new(file)
        .file_name()
        .map_or_else(|| "base.png".to_owned(), |n| n.to_string_lossy().into_owned())
}

/// A zip entry's name reduced to a single safe component, or `None`.
///
/// Refuses anything with a separator, `..`, or a leading dot. A zip is a list of arbitrary
/// strings written by whoever made the file, and `../../.bashrc` is a valid one.
fn safe_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.starts_with('.')
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn entry_to_string<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
    name: &'static str,
    limit: u64,
) -> Result<String, Error> {
    let entry = zip.by_name(name).map_err(|_| Error::Missing(name))?;
    let mut text = String::new();
    entry.take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(Error::TooLarge(name));
    }
    Ok(text)
}

/// Copies an entry out, and stops one byte past `limit` rather than at the entry's end,
/// whatever size the archive claims for it.
fn copy_limited(
    entry: &mut impl Read,
    out: &mut impl Write,
    limit: u64,
    what: &'static str,
) -> Result<u64, Error> {
    let copied = std::io::copy(&mut entry.take(limit + 1), out)?;
    if copied > limit {
        return Err(Error::TooLarge(what));
    }
    Ok(copied)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::object::{Geometry, Object};
    use crate::style::{Rgba, Style};
    use crate::{Command, History, Point};

    fn scene() -> Scene {
        let mut scene = Scene::new(Base::new("capture.png", 1600.0, 900.0, 2.0));
        for index in 0..5 {
            #[allow(clippy::cast_precision_loss)]
            let at = Bounds::new(index as f64 * 40.0, 20.0, 100.0, 60.0);
            scene.add(Object::new(
                index,
                1_757_500_000,
                Style::new(Rgba::new(1.0, 0.2, 0.2, 1.0), 3, false),
                Geometry::Rect { bounds: at, filled: index % 2 == 0, radius: 4.0 },
            ));
        }
        scene.add(Object::new(
            9,
            1_757_500_001,
            Style::new(Rgba::new(0.0, 0.4, 1.0, 1.0), 2, true),
            Geometry::Path {
                points: vec![Point::new(1.0, 2.0), Point::new(3.5, 4.25)],
                smoothing: true,
                highlighter: false,
                band: None,
                pressure: None,
            },
        ));
        scene
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("octosnap-project-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_base(dir: &Path) -> PathBuf {
        // Not a real PNG: this module copies bytes and never decodes them, which is
        // exactly the property being relied on for "alpha preserved".
        let path = dir.join("capture.png");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n not really, but byte-for-byte").unwrap();
        path
    }

    /// `spec/05` §11 item 8: "Save as project -> reopen -> all objects editable; thumbnail
    /// present." The editable half is that the objects come back **identical**, which is
    /// the same comparison §11 item 4 makes.
    #[test]
    fn a_project_round_trips_its_objects_byte_for_byte() {
        let dir = temp("round-trip");
        let base = write_base(&dir);
        let mut original = scene();
        original.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");

        write(&project, &original, &base, Some(b"thumbnail bytes"), 1_757_500_000).unwrap();
        let opened = read(&project, &dir.join("out")).unwrap();

        assert_eq!(
            opened.scene.to_objects_json().unwrap(),
            original.to_objects_json().unwrap(),
            "the objects are the same bytes they were saved as",
        );
        assert_eq!(opened.scene.len(), 6);
        assert!(opened.has_thumbnail, "§11 item 8 asks for the thumbnail");
        assert_eq!(opened.manifest.format, FORMAT);
        assert_eq!(opened.manifest.scale, 2.0);
    }

    /// `spec/05` §4.14's inserted images are part of §8's "self-contained": they travel in
    /// `assets/` and come back pointing at where they were extracted, never at the path on
    /// the machine the project was made on.
    #[test]
    fn an_inserted_image_travels_with_the_project() {
        let dir = temp("assets");
        let base = write_base(&dir);
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let picture = elsewhere.join("logo.png");
        std::fs::write(&picture, b"pretend PNG").unwrap();

        let mut original = scene();
        original.base.file = base.to_string_lossy().into_owned();
        original.add(Object::new(
            20,
            1_757_500_002,
            Style::default(),
            Geometry::Image {
                bounds: Bounds::new(10.0, 20.0, 100.0, 50.0),
                file: picture.to_string_lossy().into_owned(),
                orientation: Default::default(),
            },
        ));
        let project = dir.join("doc.octosnap");
        write(&project, &original, &base, None, 1).unwrap();
        // The scene handed in is not modified: the rename happens on a copy.
        let Geometry::Image { file, .. } = &original.objects().last().unwrap().geometry else {
            panic!("not an image")
        };
        assert_eq!(file, &picture.to_string_lossy().into_owned());

        let out = dir.join("out");
        let opened = read(&project, &out).unwrap();
        let Geometry::Image { file, .. } = &opened.scene.objects().last().unwrap().geometry else {
            panic!("not an image")
        };
        assert_eq!(std::path::Path::new(file), out.join("assets").join("logo.png"));
        assert_eq!(std::fs::read(file).unwrap(), b"pretend PNG");
    }

    /// `spec/05` §4.12's transforms survive the round trip, which they only do because
    /// the manifest records the base's own rect and the way its pixels lie in it. Before
    /// §4.12 the base was reconstructed from the canvas, and a rotated or cropped document
    /// came back the shape of its canvas with its picture stretched to fit.
    #[test]
    fn a_rotated_and_cropped_document_reopens_the_shape_it_was_saved() {
        let dir = temp("orientation");
        let base = write_base(&dir);
        let mut original = scene();
        original.base.file = base.to_string_lossy().into_owned();
        original.base.width = 900.0;
        original.base.height = 1600.0;
        original.base.orientation = crate::transform::Orientation { quarter: 1, mirrored: true };
        original.canvas = Bounds::new(40.0, 60.0, 500.0, 700.0);
        let project = dir.join("doc.octosnap");

        write(&project, &original, &base, None, 1).unwrap();
        let opened = read(&project, &dir.join("out")).unwrap();

        assert_eq!((opened.scene.base.width, opened.scene.base.height), (900.0, 1600.0));
        assert_eq!(opened.scene.base.orientation, original.base.orientation);
        assert_eq!(opened.scene.canvas, original.canvas);
    }

    /// An inserted picture that was turned is written as it lies (D222). An upright one
    /// writes no key, which is also what a project from before Rotate turned pictures holds.
    #[test]
    fn a_turned_picture_reopens_turned_and_an_upright_one_writes_no_key() {
        use crate::transform::Orientation;
        let dir = temp("picture-turn");
        let base = write_base(&dir);
        let turned = Orientation { quarter: 3, mirrored: true };
        for (name, orientation) in [("turned", turned), ("upright", Orientation::UPRIGHT)] {
            let mut document = scene();
            document.base.file = base.to_string_lossy().into_owned();
            document.add(Object::new(
                1,
                1,
                Style::default(),
                Geometry::Image {
                    bounds: Bounds::new(0.0, 0.0, 10.0, 20.0),
                    file: base.to_string_lossy().into_owned(),
                    orientation,
                },
            ));
            let json = serde_json::to_string(document.objects()).unwrap();
            assert_eq!(json.contains("\"orientation\""), !orientation.is_upright(), "{json}");

            let project = dir.join(format!("{name}.octosnap"));
            write(&project, &document, &base, None, 1).unwrap();
            let opened = read(&project, &dir.join(name)).unwrap();

            let read_back =
                opened.scene.objects().iter().find_map(|object| match object.geometry {
                    Geometry::Image { orientation, .. } => Some(orientation),
                    _ => None,
                });
            assert_eq!(read_back, Some(orientation), "{name}");
        }
    }

    /// Saving a project is most often saving it again, over the copy the user has. A save
    /// that fails half way -- here an inserted picture whose file has gone -- must leave
    /// that copy as it was, and nothing of its own beside it.
    #[test]
    fn a_save_that_fails_leaves_the_project_that_was_there() {
        let dir = temp("failed-save");
        let base = write_base(&dir);
        let mut document = scene();
        document.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");
        write(&project, &document, &base, Some(b"thumbnail"), 1).unwrap();
        let before = std::fs::read(&project).unwrap();

        document.add(Object::new(
            20,
            1,
            Style::default(),
            Geometry::Image {
                bounds: Bounds::new(0.0, 0.0, 10.0, 10.0),
                file: dir.join("gone.png").to_string_lossy().into_owned(),
                orientation: Default::default(),
            },
        ));
        assert!(matches!(write(&project, &document, &base, None, 2), Err(Error::Io(_))));

        assert_eq!(std::fs::read(&project).unwrap(), before, "the saved project is untouched");
        assert_eq!(read(&project, &dir.join("out")).unwrap().scene.len(), 6);
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".partial"))
            .collect();
        assert!(left.is_empty(), "the half-written archive is removed: {left:?}");
    }

    /// A save over an existing project replaces it whole, and a save through a link keeps
    /// the link.
    #[test]
    fn a_second_save_replaces_the_first_and_follows_a_link() {
        let dir = temp("second-save");
        let base = write_base(&dir);
        let mut document = scene();
        document.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");
        let link = dir.join("link.octosnap");
        write(&project, &document, &base, None, 1).unwrap();
        std::os::unix::fs::symlink(&project, &link).unwrap();

        document.add(Object::new(
            20,
            1,
            Style::default(),
            Geometry::Rect {
                bounds: Bounds::new(0.0, 0.0, 10.0, 10.0),
                filled: false,
                radius: 0.0,
            },
        ));
        write(&link, &document, &base, None, 2).unwrap();

        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(read(&project, &dir.join("out")).unwrap().scene.len(), 7);
    }

    /// Two objects written with one id: found by that id, the first hid the second, whose
    /// file came back as the project spelt it. Deleting the first and saving then copied
    /// one of the user's own files in. The fuzzer found it.
    #[test]
    fn a_repeated_id_cannot_hide_a_file_outside_the_project() {
        let dir = temp("hostile-ids");
        let secret = dir.join("secret.key");
        std::fs::write(&secret, b"not for sharing").unwrap();
        let bounds = Bounds::new(0.0, 0.0, 10.0, 10.0);
        let image =
            |file: String| Geometry::Image { bounds, file, orientation: Default::default() };
        let cover = Object::new(1, 1, Style::default(), image("logo.png".to_owned()));
        let mut hidden =
            Object::new(2, 1, Style::default(), image(secret.to_string_lossy().into_owned()));
        hidden.id = cover.id;
        let objects = serde_json::to_string(&[&cover, &hidden]).unwrap();

        let out = dir.join("out");
        let manifest = Manifest::of(&scene(), 1);
        let mut opened = scene_from(&manifest, &objects, &out.join("base.png"), &out).unwrap();
        let files: Vec<_> = opened
            .objects()
            .iter()
            .filter_map(|object| match &object.geometry {
                Geometry::Image { file, .. } => Some(PathBuf::from(file)),
                _ => None,
            })
            .collect();
        let assets = out.join("assets");
        assert_eq!(files, [assets.join("logo.png"), assets.join("secret.key")]);

        // Each is an object of its own: the first keeps its id, and deleting it leaves the
        // other.
        assert!(opened.remove(cover.id).is_some());
        assert_eq!(opened.objects().len(), 1);
        assert!(opened.get(cover.id).is_none());
    }

    /// An image object's file is text somebody else wrote, like an entry's name. Whatever
    /// it says, it comes back as a path inside the directory the project was unpacked
    /// into, so a later save cannot be made to copy one of the user's own files in.
    #[test]
    fn an_image_object_cannot_name_a_file_outside_the_project() {
        let dir = temp("hostile-image");
        let base = write_base(&dir);
        let secret = dir.join("secret.key");
        std::fs::write(&secret, b"not for sharing").unwrap();
        let hostile = [
            secret.to_string_lossy().into_owned(),
            "../secret.key".to_owned(),
            "/proc/self/environ".to_owned(),
            "..".to_owned(),
            ".hidden".to_owned(),
        ];
        let mut document = scene();
        document.base.file = base.to_string_lossy().into_owned();
        for (index, file) in hostile.iter().enumerate() {
            document.add(Object::new(
                20 + i32::try_from(index).unwrap(),
                1,
                Style::default(),
                Geometry::Image {
                    bounds: Bounds::new(0.0, 0.0, 10.0, 10.0),
                    file: file.clone(),
                    orientation: Default::default(),
                },
            ));
        }
        // Written by hand: `write` would have renamed every one of them.
        let project = dir.join("hostile.octosnap");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&project).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(MANIFEST, options).unwrap();
            let manifest = Manifest::of(&document, 1);
            zip.write_all(serde_json::to_string(&manifest).unwrap().as_bytes()).unwrap();
            zip.start_file(OBJECTS, options).unwrap();
            zip.write_all(document.to_objects_json().unwrap().as_bytes()).unwrap();
            zip.start_file(&manifest.base, options).unwrap();
            zip.write_all(b"base").unwrap();
            zip.finish().unwrap();
        }

        let out = dir.join("out");
        let opened = read(&project, &out).unwrap();
        let assets = out.join("assets");
        let mut images = 0;
        for object in opened.scene.objects() {
            let Geometry::Image { file, .. } = &object.geometry else { continue };
            images += 1;
            let file = Path::new(file);
            assert_eq!(file.parent(), Some(assets.as_path()), "{} left assets/", file.display());
            assert!(!file.exists(), "{} names nothing the archive held", file.display());
        }
        assert_eq!(images, hostile.len());

        // And the save that follows fails on the picture that is not there, rather than
        // carrying the secret out.
        let again = dir.join("again.octosnap");
        assert!(write(&again, &opened.scene, &opened.base, None, 2).is_err());
        assert!(!again.exists());
    }

    /// The base image is copied, never re-encoded: §8 says "original capture (alpha
    /// preserved)", and a re-encode is how alpha gets lost.
    #[test]
    fn the_base_image_comes_back_byte_identical() {
        let dir = temp("base-bytes");
        let base = write_base(&dir);
        let before = std::fs::read(&base).unwrap();
        let mut s = scene();
        s.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");

        write(&project, &s, &base, None, 1).unwrap();
        let opened = read(&project, &dir.join("out")).unwrap();

        assert_eq!(std::fs::read(&opened.base).unwrap(), before);
        assert!(!opened.has_thumbnail, "none was written, so none is reported");
    }

    /// The base image is **stored**, not deflated: a PNG is already compressed, and
    /// re-compressing the first one this code wrote made 324 021 bytes into 324 121.
    /// `objects.json` is the entry that actually compresses, by about six to one.
    #[test]
    fn the_base_is_stored_and_the_objects_are_deflated() {
        let dir = temp("methods");
        let base = write_base(&dir);
        let mut s = scene();
        s.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");
        write(&project, &s, &base, None, 1).unwrap();

        let file = std::fs::File::open(&project).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut seen = 0;
        for index in 0..zip.len() {
            let entry = zip.by_index(index).unwrap();
            match entry.name().unwrap().as_ref() {
                "objects.json" | "manifest.json" => {
                    assert_eq!(entry.compression(), zip::CompressionMethod::Deflated);
                    seen += 1;
                }
                name if name.ends_with(".png") => {
                    assert_eq!(
                        entry.compression(),
                        zip::CompressionMethod::Stored,
                        "{name} is already compressed",
                    );
                    seen += 1;
                }
                _ => {}
            }
        }
        assert_eq!(seen, 3, "manifest, objects and the base were all checked");
    }

    /// D52: the canvas is not the base image, so a cropped project has to carry the canvas
    /// rather than re-derive it from the picture.
    #[test]
    fn a_cropped_canvas_survives_the_round_trip() {
        let dir = temp("cropped");
        let base = write_base(&dir);
        let mut s = scene();
        s.base.file = base.to_string_lossy().into_owned();
        // Larger than the base and moved off its origin, which is what §4.11's expanding
        // crop produces.
        s.canvas = Bounds::new(-120.0, -40.0, 1900.0, 1000.0);
        let project = dir.join("doc.octosnap");

        write(&project, &s, &base, None, 1).unwrap();
        let opened = read(&project, &dir.join("out")).unwrap();
        assert_eq!(opened.scene.canvas, s.canvas);
        assert_ne!(opened.scene.canvas, opened.scene.base.bounds());
    }

    /// `spec/05` §11 item 8's "all objects editable", as far as this crate can state it:
    /// the reopened document takes an edit and undoes it.
    #[test]
    fn a_reopened_project_is_editable() {
        let dir = temp("editable");
        let base = write_base(&dir);
        let mut s = scene();
        s.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");
        write(&project, &s, &base, None, 1).unwrap();

        let mut opened = read(&project, &dir.join("out")).unwrap().scene;
        let before = opened.to_objects_json().unwrap();
        let subject = opened.objects().first().unwrap().clone();
        let mut moved = subject.clone();
        moved.translate(17.0, 5.0);

        let mut history = History::new();
        assert!(history.apply(
            &mut opened,
            Command::Change { id: subject.id, before: Box::new(subject), after: Box::new(moved) },
        ));
        assert_ne!(opened.to_objects_json().unwrap(), before);
        assert!(history.undo(&mut opened));
        assert_eq!(opened.to_objects_json().unwrap(), before);
    }

    /// A zip entry's name is text somebody else wrote. `../../.bashrc` is a valid one.
    #[test]
    fn an_entry_name_cannot_escape_the_directory_it_is_extracted_into() {
        assert_eq!(safe_name("base.png"), Some("base.png".to_owned()));
        for hostile in ["../base.png", "/etc/passwd", "a/b.png", "..", ".bashrc", "", "   "] {
            assert_eq!(safe_name(hostile), None, "{hostile} must be refused");
        }
        // And the manifest's own field goes through it.
        assert_eq!(base_name("/home/someone/.cache/x/capture.png"), "capture.png");
    }

    /// A project from a later version is refused by name rather than half-parsed.
    #[test]
    fn a_future_format_is_refused_rather_than_guessed_at() {
        let dir = temp("future");
        let base = write_base(&dir);
        let mut s = scene();
        s.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");
        write(&project, &s, &base, None, 1).unwrap();

        // Rewrite the manifest with a format from the future.
        let mut future = Manifest::of(&s, 1);
        future.format = FORMAT + 1;
        let rewritten = dir.join("future.octosnap");
        {
            let file = std::fs::File::create(&rewritten).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            zip.write_all(serde_json::to_string(&future).unwrap().as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        match read(&rewritten, &dir.join("out")) {
            Err(Error::Format(version)) => assert_eq!(version, FORMAT + 1),
            other => panic!("expected a format error, got {other:?}"),
        }
    }

    /// Two projects with one name in two folders unpack apart, and one file always unpacks
    /// to the same plain name, however it is spelled.
    #[test]
    fn projects_called_alike_unpack_apart() {
        let dir = temp("unpack-name");
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let (one, two) = (a.join("notes.octosnap"), b.join("notes.octosnap"));
        std::fs::write(&one, b"x").unwrap();
        std::fs::write(&two, b"x").unwrap();

        let name = unpack_name(&one);
        assert_ne!(name, unpack_name(&two));
        assert!(name.starts_with("notes-"), "{name}");
        assert!(octosnap_core::history::is_plain_name(&name), "{name}");
        assert_eq!(name, unpack_name(&b.join("..").join("a").join("notes.octosnap")));

        let odd = unpack_name(Path::new("/somewhere/...octosnap"));
        assert!(odd.starts_with("project-"), "{odd}");
        assert!(octosnap_core::history::is_plain_name(&odd), "{odd}");
    }

    /// The project at `from` again at `to`, every entry the same but the manifest, which
    /// says `format`.
    fn with_format(from: &Path, to: &Path, format: u32) {
        use std::io::Read as _;
        let mut source = zip::ZipArchive::new(std::fs::File::open(from).unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(to).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for index in 0..source.len() {
            let mut entry = source.by_index(index).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            if name == MANIFEST {
                let mut manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
                manifest.format = format;
                bytes = serde_json::to_vec(&manifest).unwrap();
            }
            zip.start_file(name, options).unwrap();
            zip.write_all(&bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    /// Format 1 is what every build before the format was raised wrote, and it still opens:
    /// what was added since has a default that draws it as it was drawn.
    #[test]
    fn a_format_one_project_still_opens() {
        let dir = temp("format-one");
        let base = write_base(&dir);
        let mut original = scene();
        original.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");
        write(&project, &original, &base, None, 1).unwrap();
        let old = dir.join("old.octosnap");
        with_format(&project, &old, 1);

        let opened = read(&old, &dir.join("out")).unwrap();
        assert_eq!(opened.manifest.format, 1);
        assert_eq!(opened.scene.to_objects_json().unwrap(), original.to_objects_json().unwrap());
    }

    /// Format 3 is a build after this one, and is refused by name like any later format.
    #[test]
    fn a_format_three_project_is_refused() {
        assert_eq!(FORMAT, 2, "this test is about the format after this build's");
        let dir = temp("format-three");
        let base = write_base(&dir);
        let mut original = scene();
        original.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");
        write(&project, &original, &base, None, 1).unwrap();
        let later = dir.join("later.octosnap");
        with_format(&project, &later, 3);

        match read(&later, &dir.join("out")) {
            Err(Error::Format(3)) => {}
            other => panic!("expected a format error, got {other:?}"),
        }
    }

    /// A file that is not a project at all says which piece is missing.
    #[test]
    fn something_that_is_not_a_project_says_so() {
        let dir = temp("not-a-project");
        let path = dir.join("hello.octosnap");
        std::fs::write(&path, b"this is not a zip").unwrap();
        assert!(matches!(read(&path, &dir.join("out")), Err(Error::Zip(_))));

        // A zip with nothing in it.
        let empty = dir.join("empty.octosnap");
        {
            let file = std::fs::File::create(&empty).unwrap();
            zip::ZipWriter::new(file).finish().unwrap();
        }
        assert!(matches!(read(&empty, &dir.join("out")), Err(Error::Missing("manifest.json"))));
    }

    /// A project as `write` makes it, with one inserted image, for the limits' tests.
    fn written(name: &str) -> (PathBuf, PathBuf) {
        let dir = temp(name);
        let base = write_base(&dir);
        let picture = dir.join("logo.png");
        std::fs::write(&picture, b"pretend PNG").unwrap();
        let mut document = scene();
        document.base.file = base.to_string_lossy().into_owned();
        document.add(Object::new(
            20,
            1,
            Style::default(),
            Geometry::Image {
                bounds: Bounds::new(0.0, 0.0, 10.0, 10.0),
                file: picture.to_string_lossy().into_owned(),
                orientation: Default::default(),
            },
        ));
        let project = dir.join("doc.octosnap");
        write(&project, &document, &base, None, 1).unwrap();
        (project, dir)
    }

    /// D174: each entry stops at its limit, and so does the whole, whatever the archive
    /// says the entries hold. The limits are small here so the test unpacks bytes, not
    /// gigabytes; the next test does it at the real size once.
    #[test]
    fn every_entry_and_the_whole_stop_at_their_limits() {
        let (project, dir) = written("limits");
        let out = dir.join("out");
        assert!(read_within(&project, &out, LIMITS).is_ok(), "the real limits take it");

        let cases = [
            (Limits { entries: 2, ..LIMITS }, "list of files"),
            (Limits { manifest: 16, ..LIMITS }, "manifest.json"),
            (Limits { objects: 16, ..LIMITS }, "objects.json"),
            (Limits { base: 8, ..LIMITS }, "base image"),
            (Limits { asset: 4, ..LIMITS }, "inserted image"),
            (Limits { total: 40, ..LIMITS }, "contents"),
        ];
        for (limits, what) in cases {
            match read_within(&project, &out, limits) {
                Err(Error::TooLarge(said)) => assert_eq!(said, what),
                other => panic!("{what}: expected TooLarge, got {other:?}"),
            }
        }
    }

    /// A few kilobytes that unpack into 64 MB of `objects.json`, read with the real limits.
    #[test]
    fn a_compressed_bomb_is_refused_at_the_real_limit() {
        let (project, dir) = written("bomb");
        let bomb = dir.join("bomb.octosnap");
        {
            let mut source = zip::ZipArchive::new(std::fs::File::open(&project).unwrap()).unwrap();
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&bomb).unwrap());
            for index in 0..source.len() {
                let entry = source.by_index(index).unwrap();
                if entry.name().unwrap() == OBJECTS {
                    continue;
                }
                zip.raw_copy_file(entry).unwrap();
            }
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file(OBJECTS, options).unwrap();
            std::io::copy(&mut std::io::repeat(b' ').take(LIMITS.objects + 1), &mut zip).unwrap();
            zip.finish().unwrap();
        }
        assert!(std::fs::metadata(&bomb).unwrap().len() < 1 << 20, "the bomb is small on disk");
        assert!(matches!(read(&bomb, &dir.join("out")), Err(Error::TooLarge("objects.json"))));
    }

    /// D174: a manifest's sizes and scale are a picture's, or the project is refused before
    /// anything is unpacked at them.
    #[test]
    fn a_manifest_with_impossible_numbers_is_refused() {
        let (project, dir) = written("numbers");
        let manifest: serde_json::Value = {
            let mut zip = zip::ZipArchive::new(std::fs::File::open(&project).unwrap()).unwrap();
            serde_json::from_str(&entry_to_string(&mut zip, MANIFEST, LIMITS.manifest).unwrap())
                .unwrap()
        };
        let cases: [(&str, serde_json::Value, &str); 9] = [
            ("scale", serde_json::json!(0.0), "scale"),
            ("scale", serde_json::json!(1e9), "scale"),
            ("canvas", serde_json::json!({"x": 0, "y": 0, "width": 1e12, "height": 10}), "canvas"),
            ("canvas", serde_json::json!({"x": -1e7, "y": 0, "width": 10, "height": 10}), "canvas"),
            // Each side within the limit, ten gigapixels together.
            (
                "canvas",
                serde_json::json!({"x": 0, "y": 0, "width": 100_000, "height": 100_000}),
                "canvas",
            ),
            ("canvas", serde_json::json!({"x": 0, "y": 0, "width": 0, "height": 10}), "canvas"),
            ("canvas", serde_json::json!({"x": 0, "y": 0, "width": 10, "height": -5}), "canvas"),
            (
                "base_size",
                serde_json::json!({"x": 0, "y": 0, "width": 40_000, "height": 40_000}),
                "picture's size",
            ),
            (
                "base_size",
                serde_json::json!({"x": 0, "y": 0, "width": 10, "height": 1e300}),
                "picture's size",
            ),
        ];
        for (key, value, what) in cases {
            let mut changed = manifest.clone();
            changed[key] = value;
            let path = dir.join("changed.octosnap");
            {
                let mut source =
                    zip::ZipArchive::new(std::fs::File::open(&project).unwrap()).unwrap();
                let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
                for index in 0..source.len() {
                    let entry = source.by_index(index).unwrap();
                    if entry.name().unwrap() != MANIFEST {
                        zip.raw_copy_file(entry).unwrap();
                    }
                }
                let options = zip::write::SimpleFileOptions::default();
                zip.start_file(MANIFEST, options).unwrap();
                zip.write_all(changed.to_string().as_bytes()).unwrap();
                zip.finish().unwrap();
            }
            match read(&path, &dir.join("out")) {
                Err(Error::Invalid(said)) => assert_eq!(said, what, "{key}"),
                other => panic!("{key}: expected Invalid, got {other:?}"),
            }
        }
    }

    /// The area limit leaves room for the longest capture there is: a scrolling capture
    /// 64 000 px down an 8K-wide display.
    #[test]
    fn the_longest_scrolling_capture_is_within_the_limits() {
        let mut document = scene();
        document.base.width = 7680.0;
        document.base.height = 64_000.0;
        document.canvas = document.base.bounds();
        assert!(Manifest::of(&document, 1).check().is_ok());
    }

    /// A document with a background image, the picture at `file`.
    fn with_background(file: &str) -> Scene {
        let mut document = scene();
        document.add(Object::new(
            30,
            1,
            Style::default(),
            Geometry::Background {
                params: crate::BackgroundParams {
                    background: crate::Background::Image { file: file.to_owned() },
                    ..crate::BackgroundParams::default()
                },
                source: None,
                fill: None,
            },
        ));
        document
    }

    fn background_file(scene: &Scene) -> String {
        for object in scene.objects() {
            if let Geometry::Background { params, .. } = &object.geometry
                && let crate::Background::Image { file } = &params.background
            {
                return file.clone();
            }
        }
        panic!("no background image")
    }

    /// `spec/05` §4.13's own image behind a capture is part of §8's "self-contained", the
    /// way an inserted image is: it travels in `assets/` and comes back from there.
    #[test]
    fn a_background_image_travels_with_the_project() {
        let dir = temp("background");
        let base = write_base(&dir);
        let elsewhere = dir.join("wallpapers");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let picture = elsewhere.join("dunes.jpg");
        std::fs::write(&picture, b"pretend JPEG").unwrap();
        let mut original = with_background(&picture.to_string_lossy());
        original.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");
        write(&project, &original, &base, None, 1).unwrap();
        assert_eq!(background_file(&original), picture.to_string_lossy(), "the scene is a copy");

        let mut zip = zip::ZipArchive::new(std::fs::File::open(&project).unwrap()).unwrap();
        assert!(zip.by_name("assets/dunes.jpg").is_ok(), "the picture is in the archive");
        let objects = entry_to_string(&mut zip, OBJECTS, LIMITS.objects).unwrap();
        assert!(!objects.contains("wallpapers"), "no path from this machine is stored");

        let out = dir.join("out");
        let opened = read(&project, &out).unwrap();
        let file = background_file(&opened.scene);
        assert_eq!(Path::new(&file), out.join("assets").join("dunes.jpg"));
        assert_eq!(std::fs::read(&file).unwrap(), b"pretend JPEG");
    }

    /// A background's file is text somebody else wrote, as an image object's is.
    #[test]
    fn a_background_cannot_name_a_file_outside_the_project() {
        let dir = temp("hostile-background");
        let base = write_base(&dir);
        let secret = dir.join("secret.key");
        std::fs::write(&secret, b"not for sharing").unwrap();
        let mut document = with_background(&secret.to_string_lossy());
        document.base.file = base.to_string_lossy().into_owned();
        // Written by hand: `write` would have renamed it.
        let project = dir.join("hostile.octosnap");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&project).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(MANIFEST, options).unwrap();
            let manifest = Manifest::of(&document, 1);
            zip.write_all(serde_json::to_string(&manifest).unwrap().as_bytes()).unwrap();
            zip.start_file(OBJECTS, options).unwrap();
            zip.write_all(document.to_objects_json().unwrap().as_bytes()).unwrap();
            zip.start_file(&manifest.base, options).unwrap();
            zip.write_all(b"base").unwrap();
            zip.finish().unwrap();
        }

        let out = dir.join("out");
        let opened = read(&project, &out).unwrap();
        let file = background_file(&opened.scene);
        assert_eq!(Path::new(&file).parent(), Some(out.join("assets").as_path()));
        assert!(!Path::new(&file).exists(), "{file} names nothing the archive held");
    }

    /// A refused project takes back what it unpacked, and only that.
    #[test]
    fn a_refused_project_leaves_nothing_it_unpacked() {
        let (project, dir) = written("refused");
        let refuse = Limits { total: 40, ..LIMITS };

        let fresh = dir.join("fresh").join("out");
        assert!(matches!(read_within(&project, &fresh, refuse), Err(Error::TooLarge(_))));
        assert!(!dir.join("fresh").exists(), "every directory it made is gone");

        // A directory that was there, with a file of the base's name already in it.
        let used = dir.join("used");
        std::fs::create_dir_all(&used).unwrap();
        std::fs::write(used.join("keep.txt"), b"mine").unwrap();
        std::fs::write(used.join("capture.png"), b"earlier").unwrap();
        assert!(matches!(read_within(&project, &used, refuse), Err(Error::TooLarge(_))));
        assert!(used.join("keep.txt").exists());
        assert!(used.join("capture.png").exists(), "a file that was there stays");
        assert!(!used.join("assets").exists(), "the directory it made is gone");

        // And an open that succeeds keeps what it unpacked.
        let opened = read(&project, &fresh).unwrap();
        assert!(opened.base.exists());
        assert!(fresh.join("assets").join("logo.png").exists());
    }

    /// A save that cannot put the finished archive in place keeps it and says where.
    /// Here the destination is a directory, which neither a rename nor a copy replaces.
    #[test]
    fn a_save_that_cannot_land_keeps_the_finished_archive() {
        let dir = temp("cannot-land");
        let base = write_base(&dir);
        let mut document = scene();
        document.base.file = base.to_string_lossy().into_owned();
        let target = dir.join("doc.octosnap");
        std::fs::create_dir_all(target.join("inside")).unwrap();

        let Err(Error::Io(e)) = write(&target, &document, &base, None, 1) else {
            panic!("expected an I/O error")
        };
        let partial = partial_path(&std::fs::canonicalize(&target).unwrap());
        assert!(e.to_string().contains(&*partial.to_string_lossy()), "{e}");
        assert_eq!(read(&partial, &dir.join("out")).unwrap().scene.len(), 6);
    }

    /// The partial's name is predictable, so whatever already has it is replaced, never
    /// written through.
    #[test]
    fn a_save_does_not_write_through_a_link_left_at_the_partial() {
        let dir = temp("partial-link");
        let base = write_base(&dir);
        let mut document = scene();
        document.base.file = base.to_string_lossy().into_owned();
        let project = dir.join("doc.octosnap");
        std::fs::write(&project, b"placeholder").unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();
        let partial = partial_path(&std::fs::canonicalize(&project).unwrap());
        std::os::unix::fs::symlink(&victim, &partial).unwrap();

        write(&project, &document, &base, None, 1).unwrap();

        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert!(std::fs::symlink_metadata(&partial).is_err(), "the link is gone");
        assert_eq!(read(&project, &dir.join("out")).unwrap().scene.len(), 6);
    }
}
