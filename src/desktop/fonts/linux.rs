use super::Face;
use std::{env, process::Command};

fn read(cmd: &mut Command) -> Option<String> {
    let out = diskdelta::process::run(cmd, 1).ok()?;
    (out.exit == 0 && !out.timeout).then_some(out.stdout)
}

fn desktop_family() -> Option<String> {
    let desktop = env::var("XDG_CURRENT_DESKTOP").ok()?;
    let family = if desktop.split(':').any(|d| d.eq_ignore_ascii_case("GNOME")) {
        let raw = read(Command::new("gsettings").args([
            "get",
            "org.gnome.desktop.interface",
            "font-name",
        ]))?;
        let (name, _) = raw.trim().trim_matches(['\'', '"']).rsplit_once(' ')?;
        name.to_owned()
    } else if desktop.split(':').any(|d| d.eq_ignore_ascii_case("KDE")) {
        let tool = match env::var("KDE_SESSION_VERSION").as_deref() {
            Ok("5") => "kreadconfig5",
            _ => "kreadconfig6",
        };
        let raw = read(Command::new(tool).args([
            "--file",
            "kdeglobals",
            "--group",
            "General",
            "--key",
            "font",
        ]))?;
        raw.split_once(',')?.0.to_owned()
    } else {
        return None;
    };
    // A desktop preference is a family name, not a fontconfig pattern.
    (!family.is_empty() && !family.contains([':', ',', '\\'])).then(|| family.replace('-', "\\-"))
}

fn parse(raw: &str, bold: bool) -> Option<Face> {
    let (index, path) = raw.split_once('\t')?;
    let path = std::path::PathBuf::from(path);
    // FreeType encodes named variable-font instances in the upper 16 bits.
    let index = index.parse::<u32>().ok()? & 0xffff;
    path.is_absolute().then_some(Face { path, index, bold })
}

fn matches(name: &str) -> Vec<Face> {
    let mut faces = Vec::new();
    for bold in [false, true] {
        let weight = if bold { "bold" } else { "regular" };
        let pattern = format!("{name}:weight={weight}");
        let cmd = &mut Command::new("fc-match");
        cmd.args(["-f", "%{index}\t%{file}", "--", &pattern]);
        let Some(face) = read(cmd).and_then(|s| parse(&s, bold)) else {
            break;
        };
        faces.push(face);
    }
    faces
}

pub(super) fn load() -> Vec<Face> {
    let zh = std::thread::spawn(|| matches("sans-serif:lang=zh-cn:charset=4e2d"));
    let mut faces = matches(desktop_family().as_deref().unwrap_or("sans-serif"));
    faces.extend(zh.join().unwrap_or_default());
    for (path, index) in [
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
        ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 2),
        (
            "/usr/share/fonts/google-noto-sans-cjk-ttc-fonts/NotoSansCJK-Regular.ttc",
            2,
        ),
        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
    ] {
        faces.push(Face {
            path: path.into(),
            index,
            bold: false,
        });
    }
    faces
}

#[test]
fn fontconfig_collection_and_variable_index() {
    let face = parse("65538\t/home/me/My Fonts/简体中文.ttc", true).unwrap();
    assert_eq!(face.path.to_str(), Some("/home/me/My Fonts/简体中文.ttc"));
    assert_eq!(face.index, 2);
    assert!(face.bold);
    assert!(parse("0\t", false).is_none());
    assert!(parse("bad\t/font.ttf", false).is_none());
}
