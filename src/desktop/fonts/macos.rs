use super::{Bytes, Face};
use objc2_core_foundation::{CFRange, CFString, CFURL};
use objc2_core_text::{CTFont, CTFontUIFontType, kCTFontURLAttribute};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(super) fn map(path: &Path) -> Option<Bytes> {
    let path = path.canonicalize().ok()?;
    if !path.starts_with("/System/Library") {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    // SAFETY: only map Apple-managed system resources for reading. The OS
    // replaces these files on update. We don't map editable user font files.
    unsafe { Bytes::map(&file).ok() }
}

fn font_path(font: &CTFont) -> Option<PathBuf> {
    // SAFETY: the key is a Core Text constant. Verify its value's type.
    let attr = unsafe { font.attribute(kCTFontURLAttribute)? };
    attr.downcast_ref::<CFURL>()?.to_file_path()
}

fn system(bold: bool) -> Option<(PathBuf, Option<PathBuf>)> {
    let kind = if bold {
        CTFontUIFontType::EmphasizedSystem
    } else {
        CTFontUIFontType::System
    };
    let lang = CFString::from_str("zh-Hans");
    // SAFETY: the sample is one UTF-16 code unit and the strings outlive the calls.
    unsafe {
        let ui = CTFont::new_ui_font_for_language(kind, 14., Some(&lang))?;
        let zh =
            ui.for_string_with_language(&CFString::from_str("盘"), CFRange::new(0, 1), Some(&lang));
        Some((font_path(&ui)?, font_path(&zh)))
    }
}

// Some releases expose only Apple-specific outlines in PingFangUI. Look
// for the installed OpenType collection, whose asset ID changes on update.
fn pingfang() -> Option<PathBuf> {
    let installed = PathBuf::from("/System/Library/Fonts/PingFang.ttc");
    if installed.is_file() {
        return Some(installed);
    }
    fs::read_dir("/System/Library/AssetsV2")
        .ok()?
        .flatten()
        .filter(|d| {
            d.file_name()
                .to_string_lossy()
                .starts_with("com_apple_MobileAsset_Font")
        })
        .flat_map(|d| fs::read_dir(d.path()).into_iter().flatten().flatten())
        .map(|d| d.path().join("AssetData/PingFang.ttc"))
        .find(|p| p.is_file())
}

pub(super) fn load() -> Vec<Face> {
    let mut result = Vec::new();
    for bold in [false, true] {
        if let Some((path, zh)) = system(bold) {
            result.push(Face {
                path,
                index: 0,
                bold,
            });
            if let Some(path) = zh
                && !path.ends_with("PingFangUI.ttc")
                && !path.ends_with("PingFang.ttc")
            {
                result.push(Face {
                    path,
                    index: 0,
                    bold,
                });
            }
        }
    }
    if let Some(path) = pingfang()
        && let Some(data) = map(&path)
    {
        // Collection order differs across macOS versions and localizations.
        for index in 0..ttf_parser::fonts_in_collection(&data).unwrap_or(0) {
            let Ok(font) = ttf_parser::Face::parse(&data, index) else {
                continue;
            };
            let Some(name) = font
                .names()
                .into_iter()
                .filter(|n| n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME)
                .find_map(|n| n.to_string())
            else {
                continue;
            };
            if matches!(name.as_str(), "PingFangSC-Regular" | "PingFangSC-Semibold") {
                result.push(Face {
                    path: path.clone(),
                    index,
                    bold: name.ends_with("Semibold"),
                });
            }
        }
    }
    for (index, bold) in [(0, false), (2, true)] {
        result.push(Face {
            path: "/System/Library/Fonts/Hiragino Sans GB.ttc".into(),
            index,
            bold,
        });
    }
    result
}

#[test]
fn system_font_precedes_fallback_and_chinese_is_drawable() {
    let (system, _) = system(false).unwrap();
    let faces = super::select(load());
    assert_eq!(faces[0].face.path, system);
    if let Some(path) = pingfang() {
        let mut zh = faces.iter().filter(|f| f.face.path == path);
        if let (Some(regular), Some(bold)) = (zh.next(), zh.next()) {
            assert_ne!(regular.face.index, bold.face.index);
            assert!(std::sync::Arc::ptr_eq(&regular.bytes, &bold.bytes));
        }
    }
    let fonts = super::definitions();
    let ctx = eframe::egui::Context::default();
    ctx.set_fonts(fonts);
    let _ = ctx.run(Default::default(), |ctx| {
        ctx.fonts_mut(|f| {
            assert!(f.has_glyph(&eframe::egui::FontId::proportional(14.), '盘'));
        });
    });
}
