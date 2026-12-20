//! The installed fonts, for the tests of the read limit of the convert worker (Linux).
use std::path::{Path, PathBuf};

/// The first font file (`.ttf`, `.otf`, `.ttc`) under `dir`, in the order of the names.
pub fn first_font(dir: &Path) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|entry| entry.path()).collect();
    entries.sort();
    entries.into_iter().find_map(|path| {
        let is_font = path.extension().and_then(std::ffi::OsStr::to_str).is_some_and(|ext| matches!(ext, "ttf" | "otf" | "ttc"));
        if path.is_file() && is_font {
            Some(path)
        } else if path.is_dir() {
            first_font(&path)
        } else {
            None
        }
    })
}

/// The first font file under the fallback folder of omnidoc (`/usr/share/fonts`) and its family.
pub fn installed_font() -> (PathBuf, String) {
    let font = first_font(Path::new("/usr/share/fonts")).expect("a font file under /usr/share/fonts");
    let family = family_of(&std::fs::read(&font).expect("the test reads the font")).expect("the font file names its family");
    (font, family)
}

/// The family name (name ID 1, a Windows record in UTF-16) of the first face of the font file `data` (OpenType, the
/// tables `name` and, for a collection, `ttcf`).
pub fn family_of(data: &[u8]) -> Option<String> {
    let be16 = |at: usize| data.get(at..at.checked_add(2)?).map(|bytes| usize::from(u16::from_be_bytes([bytes[0], bytes[1]])));
    let be32 = |at: usize| {
        let bytes = data.get(at..at.checked_add(4)?)?;
        usize::try_from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])).ok()
    };
    let face = if data.get(..4) == Some(&b"ttcf"[..]) { be32(12)? } else { 0 };
    let name =
        (0..be16(face + 4)?).map(|index| face + 12 + 16 * index).find(|record| data.get(*record..record + 4) == Some(&b"name"[..]))?;
    let table = be32(name + 8)?;
    let strings = table + be16(table + 4)?;
    (0..be16(table + 2)?).map(|index| table + 6 + 12 * index).find_map(|record| {
        if be16(record)? != 3 || be16(record + 6)? != 1 {
            return None;
        }
        let start = strings + be16(record + 10)?;
        let (pairs, _) = data.get(start..start + be16(record + 8)?)?.as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|pair| u16::from_be_bytes(*pair)).collect();
        String::from_utf16(&units).ok().filter(|family| !family.is_empty())
    })
}
