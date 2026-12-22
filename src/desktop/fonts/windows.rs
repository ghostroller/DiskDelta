use super::Face;
use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
use windows::{
    Win32::{
        Graphics::{
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_SIMULATIONS_BOLD, DWriteCreateFactory,
                IDWriteFactory, IDWriteGdiInterop, IDWriteLocalFontFileLoader,
            },
            Gdi::{FW_BOLD, LOGFONTW},
        },
        UI::WindowsAndMessaging::{
            NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SystemParametersInfoW,
        },
    },
    core::Interface,
};

pub(super) fn load() -> Vec<Face> {
    let mut faces = Vec::new();
    if let Some((gdi, font)) = message_font() {
        faces.extend(
            [false, true]
                .into_iter()
                .filter_map(|bold| resolve(&gdi, font, bold)),
        );
    }
    let dir = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join("Fonts");
    for (name, bold) in [
        ("segoeui.ttf", false),
        ("segoeuib.ttf", true),
        ("msyh.ttc", false),
        ("msyhbd.ttc", true),
        ("simsun.ttc", false),
    ] {
        faces.push(Face {
            path: dir.join(name),
            index: 0,
            bold,
        });
    }
    faces
}

fn message_font() -> Option<(IDWriteGdiInterop, LOGFONTW)> {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: both sizes describe the writable NONCLIENTMETRICSW buffer.
    unsafe {
        SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            Some((&raw mut metrics).cast()),
            Default::default(),
        )
        .ok()?;
        let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
        Some((factory.GetGdiInterop().ok()?, metrics.lfMessageFont))
    }
}

fn resolve(gdi: &IDWriteGdiInterop, mut desc: LOGFONTW, bold: bool) -> Option<Face> {
    if bold {
        desc.lfWeight = FW_BOLD.0 as i32;
    }
    // SAFETY: only accept single-file faces. The owning file stays alive while
    // its reference key is borrowed, and the path buffer includes the NUL.
    unsafe {
        let font = gdi.CreateFontFromLOGFONT(&desc).ok()?;
        // Synthetic bold is a drawing effect, absent from the file egui reads.
        if bold && font.GetSimulations().contains(DWRITE_FONT_SIMULATIONS_BOLD) {
            return None;
        }
        let face = font.CreateFontFace().ok()?;
        let mut count = 0;
        face.GetFiles(&mut count, None).ok()?;
        if count != 1 {
            return None;
        }
        let mut file = None;
        face.GetFiles(&mut count, Some(&mut file)).ok()?;
        let file = file?;
        let loader: IDWriteLocalFontFileLoader = file.GetLoader().ok()?.cast().ok()?;
        let (mut key, mut size) = (std::ptr::null_mut(), 0);
        file.GetReferenceKey(&mut key, &mut size).ok()?;
        let len = loader.GetFilePathLengthFromKey(key, size).ok()? as usize;
        let mut path = vec![0; len + 1];
        loader.GetFilePathFromKey(key, size, &mut path).ok()?;
        Some(Face {
            path: OsString::from_wide(&path[..len]).into(),
            index: face.GetIndex(),
            bold,
        })
    }
}
