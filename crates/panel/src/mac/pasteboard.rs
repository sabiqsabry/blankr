//! Reading and writing the system clipboard (macOS calls it the pasteboard).
//!
//! macOS has no "clipboard changed" event, so a cheap change counter is polled. Contents
//! are only read after the counter moves, and only once the privacy rules allow it.

use std::cell::Cell;

use blankr_store::privacy::{self, Skip};
use blankr_store::{Clip, Kind, Settings, clipboard::MAX_ITEM_BYTES};
use blankr_ui::mac::{app_id, ns, rect};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, msg_send, sel};
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSDeviceRGBColorSpace, NSGraphicsContext, NSImage, NSPasteboard,
    NSPasteboardItem, NSPasteboardWriting, NSTIFFCompression, NSWorkspace,
};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSObjectProtocol, NSSize};

const TEXT: &str = "public.utf8-plain-text";
const FILE: &str = "public.file-url";
const PNG: &str = "public.png";
const TIFF: &str = "public.tiff";
/// Richer versions of text, kept so that formatting survives.
const RICH: &[&str] = &["public.rtf", "public.html"];
/// An app may say where a copy came from (nspasteboard.org).
const SOURCE: &str = "org.nspasteboard.source";
/// The height of an image preview, in pixels.
const THUMBNAIL: f64 = 88.0;

/// True in automated tests: the panel opens quietly and a private clipboard is used.
pub fn quiet() -> bool {
    cfg!(feature = "test-hooks") && std::env::var_os("BLANKR_TEST_PASTEBOARD").is_some()
}

fn pasteboard() -> Retained<NSPasteboard> {
    #[cfg(feature = "test-hooks")]
    if let Some(name) = std::env::var_os("BLANKR_TEST_PASTEBOARD") {
        return NSPasteboard::pasteboardWithName(&ns(&name.to_string_lossy()));
    }
    NSPasteboard::generalPasteboard()
}

/// Marks what blankr. itself puts on the clipboard, so it is not recorded again.
fn own_marker() -> String {
    format!("{}.from-history", app_id())
}

pub struct Monitor {
    board: Retained<NSPasteboard>,
    seen: Cell<isize>,
}

impl Monitor {
    pub fn new() -> Monitor {
        let board = pasteboard();
        let seen = Cell::new(board.changeCount());
        Monitor { board, seen }
    }

    pub fn changed(&self) -> bool {
        let count = self.board.changeCount();
        self.seen.replace(count) != count
    }

    pub fn skip_current(&self) {
        self.seen.set(self.board.changeCount());
    }

    /// macOS 15.4 and later let people decide who may read the clipboard:
    /// 0 not asked yet, 1 ask each time, 2 always allow, 3 never.
    fn access(&self) -> Option<isize> {
        if !self.board.respondsToSelector(sel!(accessBehavior)) {
            return None;
        }
        // SAFETY: the property exists, as just checked, and is an NSInteger enum.
        Some(unsafe { msg_send![&*self.board, accessBehavior] })
    }

    pub fn denied(&self) -> bool {
        self.access() == Some(3)
    }

    pub fn asks(&self) -> bool {
        self.access() == Some(1)
    }

    fn data(&self, kind: &str) -> Option<Vec<u8>> {
        self.board.dataForType(&ns(kind)).map(|d| d.to_vec())
    }

    fn string(&self, kind: &str) -> Option<String> {
        self.board.stringForType(&ns(kind)).map(|s| s.to_string())
    }

    /// The new contents, if they may be kept.
    pub fn read(&self, settings: &Settings) -> Option<Clip> {
        if self.denied() {
            return None;
        }
        let types: Vec<String> = self.board.types()?.iter().map(|t| t.to_string()).collect();
        if types.contains(&own_marker()) {
            return None;
        }
        let has = |kind: &str| types.iter().any(|t| t == kind);
        let front = NSWorkspace::sharedWorkspace().frontmostApplication();
        let declared = has(SOURCE).then(|| self.string(SOURCE)).flatten().filter(|s| !s.is_empty());
        let front_id = front.as_ref().and_then(|a| a.bundleIdentifier()).map(|s| s.to_string());
        let app_name = match &declared {
            Some(_) => None,
            None => front.as_ref().and_then(|a| a.localizedName()).map(|s| s.to_string()),
        };
        let app_id = declared.or(front_id.clone());
        let names: Vec<&str> = types.iter().map(String::as_str).collect();
        // An excluded app is excluded whether it declared itself or is simply in front.
        for id in [app_id.as_deref(), front_id.as_deref()] {
            if let Some(Skip::Disabled | Skip::MarkedPrivate | Skip::ExcludedApp) =
                privacy::check_source(&names, id, settings)
            {
                return None;
            }
        }
        let clip = |kind, contents, text, thumb| Clip {
            kind,
            contents,
            text,
            app_id: app_id.clone(),
            app_name: app_name.clone(),
            thumb,
        };

        if has(FILE) {
            return self.files().map(|(contents, text)| clip(Kind::Files, contents, text, None));
        }
        // Spreadsheets and web pages offer pictures of text too; the text is more useful.
        if let Some(text) = self.string(TEXT).filter(|t| !t.is_empty()) {
            let mut contents = vec![(TEXT.to_owned(), text.clone().into_bytes())];
            let mut size = text.len();
            for kind in RICH.iter().filter(|k| has(k)) {
                if let Some(data) = self.data(kind)
                    && size + data.len() <= MAX_ITEM_BYTES
                {
                    size += data.len();
                    contents.push(((*kind).to_owned(), data));
                }
            }
            return Some(clip(Kind::Text, contents, text, None));
        }
        if has(PNG) || has(TIFF) {
            let (png, size, thumb) = self.image(has(PNG))?;
            let text = format!("Image {}\u{d7}{}", size.0, size.1);
            return Some(clip(Kind::Image, vec![(PNG.to_owned(), png)], text, thumb));
        }
        None
    }

    /// One entry per file, plus the paths for display and searching.
    #[allow(clippy::type_complexity)]
    fn files(&self) -> Option<(Vec<(String, Vec<u8>)>, String)> {
        let mut contents = Vec::new();
        let mut paths = Vec::new();
        for item in self.board.pasteboardItems()?.iter() {
            let Some(url) = item.stringForType(&ns(FILE)) else { continue };
            let path = objc2_foundation::NSURL::URLWithString(&url)
                .and_then(|u| u.filePathURL().or(Some(u)))
                .and_then(|u| u.path())
                .map_or_else(|| url.to_string(), |p| p.to_string());
            paths.push(path);
            contents.push((FILE.to_owned(), url.to_string().into_bytes()));
        }
        (!contents.is_empty()).then(|| (contents, paths.join("\n")))
    }

    /// The picture as PNG, its pixel size and a small preview.
    #[allow(clippy::type_complexity)]
    fn image(&self, has_png: bool) -> Option<(Vec<u8>, (isize, isize), Option<Vec<u8>>)> {
        let data = self.data(if has_png { PNG } else { TIFF })?;
        // Uncompressed pictures can be many times larger than the PNG made from them.
        if data.len() > MAX_ITEM_BYTES * 5 {
            return None;
        }
        let rep = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&data))?;
        let size = (rep.pixelsWide(), rep.pixelsHigh());
        let png = if has_png { data } else { png_of(&rep)? };
        Some((png, size, thumbnail(&rep)))
    }

    /// Puts a history entry back. `plain` keeps only the text. False if the clipboard
    /// would not take it.
    pub fn write(&self, contents: &[(String, Vec<u8>)], plain: bool) -> bool {
        let is_files = contents.first().is_some_and(|(kind, _)| kind == FILE);
        let mut items: Vec<Retained<NSPasteboardItem>> = Vec::new();
        let add = |item: &NSPasteboardItem, kind: &str, data: &[u8]| {
            item.setData_forType(&NSData::with_bytes(data), &ns(kind));
        };
        if plain {
            let text = if is_files {
                let paths: Vec<String> = contents
                    .iter()
                    .filter_map(|(_, url)| objc2_foundation::NSURL::URLWithString(&ns(&String::from_utf8_lossy(url))))
                    .filter_map(|u| u.path().map(|p| p.to_string()))
                    .collect();
                paths.join("\n").into_bytes()
            } else {
                match contents.iter().find(|(kind, _)| kind == TEXT) {
                    Some((_, text)) => text.clone(),
                    // A picture has no plain form; put it back as it is.
                    None => return self.write(contents, false),
                }
            };
            let item = NSPasteboardItem::new();
            add(&item, TEXT, &text);
            items.push(item);
        } else if is_files {
            for (kind, data) in contents {
                let item = NSPasteboardItem::new();
                add(&item, kind, data);
                items.push(item);
            }
        } else {
            let item = NSPasteboardItem::new();
            // The richest form first: some apps take the first they understand.
            for (kind, data) in contents.iter().filter(|(kind, _)| kind != TEXT) {
                add(&item, kind, data);
                // Some apps (office suites among them) only look for a TIFF picture.
                if kind == PNG
                    && let Some(tiff) = tiff_of(data)
                {
                    add(&item, TIFF, &tiff);
                }
            }
            for (kind, data) in contents.iter().filter(|(kind, _)| kind == TEXT) {
                add(&item, kind, data);
            }
            items.push(item);
        }
        if let Some(first) = items.first() {
            add(first, &own_marker(), b"1");
        }
        let writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
            items.into_iter().map(ProtocolObject::from_retained).collect();
        self.board.clearContents();
        let written = self.board.writeObjects(&NSArray::from_retained_slice(&writers));
        if !written {
            eprintln!("the clipboard did not accept the copy");
        }
        self.skip_current();
        written
    }
}

/// The same picture as a compressed TIFF.
fn tiff_of(png: &[u8]) -> Option<Vec<u8>> {
    let rep = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(png))?;
    rep.TIFFRepresentationUsingCompression_factor(NSTIFFCompression::LZW, 0.0).map(|d| d.to_vec())
}

fn png_of(rep: &NSBitmapImageRep) -> Option<Vec<u8>> {
    let properties = NSDictionary::new();
    // SAFETY: an empty property dictionary is valid for PNG.
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &properties) };
    data.map(|d| d.to_vec())
}

fn thumbnail(source: &NSBitmapImageRep) -> Option<Vec<u8>> {
    let (width, height) = (source.pixelsWide() as f64, source.pixelsHigh() as f64);
    if width < 1.0 || height < 1.0 {
        return None;
    }
    let scale = (THUMBNAIL / height).min(THUMBNAIL * 2.0 / width).min(1.0);
    let (w, h) = ((width * scale).round().max(1.0), (height * scale).round().max(1.0));
    // SAFETY: a standard 8-bit RGBA bitmap whose storage AppKit allocates.
    let target = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            w as isize,
            h as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }?;
    let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(width, height));
    image.addRepresentation(source);
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&target)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    image.drawInRect(rect(0.0, 0.0, w, h));
    NSGraphicsContext::restoreGraphicsState_class();
    png_of(&target)
}
