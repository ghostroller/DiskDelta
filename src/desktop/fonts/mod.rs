//! Select local fonts once per launch. Only the desktop depends on font APIs.
use eframe::egui::{FontData, FontDefinitions, FontFamily};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};

#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
mod platform;

struct Face {
    path: PathBuf,
    index: u32,
    bold: bool,
}

#[cfg(target_os = "macos")]
type Bytes = memmap2::Mmap;
#[cfg(not(target_os = "macos"))]
type Bytes = Vec<u8>;

struct Loaded {
    face: Face,
    bytes: Arc<Bytes>,
}

fn select(candidates: Vec<Face>) -> Vec<Loaded> {
    // Stop once both scripts have a usable face. An index in a cmap alone
    // doesn't guarantee an outline that egui can render.
    let mut selected: Vec<Loaded> = Vec::new();
    let mut covered = [[false; 2]; 2];
    for face in candidates {
        let found = &mut covered[usize::from(face.bold)];
        if *found == [true, true] {
            continue;
        }
        let bytes = if let Some(old) = selected.iter().find(|f| f.face.path == face.path) {
            old.bytes.clone()
        } else {
            #[cfg(target_os = "macos")]
            let file = platform::map(&face.path);
            #[cfg(not(target_os = "macos"))]
            let file = std::fs::read(&face.path).ok();
            let Some(bytes) = file else { continue };
            Arc::new(bytes)
        };
        let Ok(font) = ttf_parser::Face::parse(&bytes, face.index) else {
            continue;
        };
        let usable = ['D', '盘'].map(|ch| {
            font.glyph_index(ch)
                .and_then(|id| font.glyph_bounding_box(id))
                .is_some()
        });
        if (0..2).any(|i| !found[i] && usable[i]) {
            for i in 0..2 {
                found[i] |= usable[i];
            }
            selected.push(Loaded { face, bytes });
        }
    }
    selected
}

pub fn definitions() -> FontDefinitions {
    // FontData::from_static avoids an extra copy of the whole TTC per face.
    static FACES: OnceLock<Vec<Loaded>> = OnceLock::new();
    let faces = FACES.get_or_init(|| select(platform::load()));
    let mut fonts = FontDefinitions::default();
    let mut headings = Vec::new();
    let mut regular = Vec::new();
    for (n, loaded) in faces.iter().enumerate() {
        // A variable system font can resolve both weights to the same face.
        let first = faces[..n].iter().position(|old| {
            Arc::ptr_eq(&old.bytes, &loaded.bytes) && old.face.index == loaded.face.index
        });
        let key = format!("system-{}", first.unwrap_or(n));
        fonts.font_data.entry(key.clone()).or_insert_with(|| {
            let mut data = FontData::from_static(&loaded.bytes);
            data.index = loaded.face.index;
            data.into()
        });
        if loaded.face.bold {
            headings.push(key);
        } else {
            regular.push(key);
        }
    }
    let body = fonts.families.get_mut(&FontFamily::Proportional).unwrap();
    body.splice(..0, regular.iter().cloned());
    for key in body.iter() {
        if !headings.contains(key) {
            headings.push(key.clone());
        }
    }
    fonts
        .families
        .insert(FontFamily::Name("heading".into()), headings);
    // Keep raw JSON fixed-width, with the same fallback for Chinese.
    fonts
        .families
        .get_mut(&FontFamily::Monospace)
        .unwrap()
        .extend(regular);
    fonts
}

#[test]
fn invalid_font_or_missing_file_keeps_fallbacks_available() {
    let dir = tempfile::tempdir().unwrap();
    let invalid = dir.path().join("invalid.ttf");
    std::fs::write(&invalid, b"not a font").unwrap();
    let candidates = [invalid, dir.path().join("missing.ttf")].map(|path| Face {
        path,
        index: 0,
        bold: false,
    });
    assert!(select(candidates.into()).is_empty());
}
