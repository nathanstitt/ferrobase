//! The native id of the app on each platform (spec 16 of 5e, Review 16): the iOS bundle id and the Android
//! `applicationId`. The server reads them at the start, so the reload by `/message` goes only to the app's own sockets
//! from the first build, before a bundle request names the app.
//!
//! The places, in order: the native project (the id that the debug binary runs with), then the Expo config
//! (`app.json`), then the One config (`vite.config.*`, read as text: the server runs no JavaScript).
use std::path::Path;

use ferrobase_build::Platform;

/// The longest native id that the server reads, in bytes.
const MAX_ID: usize = 255;

/// The native id of the app for each platform that has one: Android first, then iOS. A file that cannot be read, or a
/// value that is no literal id (an expression, a variable), gives nothing from that place.
#[must_use]
pub fn native_app_ids(app: &Path) -> Vec<(Platform, String)> {
    let one = ["vite.config.ts", "vite.config.mts", "vite.config.js", "vite.config.mjs"].iter().find_map(|name| read(&app.join(name)));
    let expo = read(&app.join("app.json")).and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let expo_value = |platform: &str, key: &str| {
        let expo = expo.as_ref()?;
        let config = expo.get("expo").unwrap_or(expo);
        config.get(platform)?.get(key)?.as_str().filter(|id| is_id(id)).map(str::to_string)
    };
    let android = ["build.gradle", "build.gradle.kts"]
        .iter()
        .find_map(|name| read(&app.join("android/app").join(name)).and_then(|text| quoted_after(&text, "applicationId")))
        .or_else(|| expo_value("android", "package"))
        .or_else(|| one.as_deref().and_then(|text| quoted_after(text, "applicationId")));
    let ios = xcode_bundle_id(app)
        .or_else(|| expo_value("ios", "bundleIdentifier"))
        .or_else(|| one.as_deref().and_then(|text| quoted_after(text, "bundleId")));
    [(Platform::Android, android), (Platform::Ios, ios)].into_iter().filter_map(|(platform, id)| Some((platform, id?))).collect()
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Whether `id` is a literal native id: letters, digits, `.`, `_` and `-`, at most [`MAX_ID`] bytes.
fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// The first literal id after `key` in `text` (`key "id"`, `key = "id"`, `key: 'id'`), on a line that is no comment.
fn quoted_after(text: &str, key: &str) -> Option<String> {
    text.lines().filter(|line| !line.trim_start().starts_with("//")).find_map(|line| {
        line.match_indices(key).find_map(|(index, _)| {
            let rest = line[index + key.len()..].trim_start();
            let rest = rest.strip_prefix([':', '=']).unwrap_or(rest).trim_start();
            let quote = rest.chars().next().filter(|c| ['"', '\''].contains(c))?;
            let (id, _) = rest[1..].split_once(quote)?;
            is_id(id).then(|| id.to_string())
        })
    })
}

/// The first literal `PRODUCT_BUNDLE_IDENTIFIER` of the Xcode project in `ios/` (one with a build variable is skipped).
fn xcode_bundle_id(app: &Path) -> Option<String> {
    let projects = std::fs::read_dir(app.join("ios")).ok()?;
    let mut paths: Vec<_> = projects
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "xcodeproj"))
        .collect();
    paths.sort();
    paths.iter().filter_map(|project| read(&project.join("project.pbxproj"))).find_map(|text| {
        text.lines().find_map(|line| {
            let value = line.trim().strip_prefix("PRODUCT_BUNDLE_IDENTIFIER")?.trim_start().strip_prefix('=')?;
            let id = value.trim().trim_end_matches(';').trim().trim_matches('"');
            is_id(id).then(|| id.to_string())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn ids(files: &[(&str, &str)]) -> Vec<(Platform, String)> {
        native_app_ids(app(files).path())
    }

    const ONE_CONFIG: &str = "export default {\n  plugins: [one({ native: { app: {\n    ios: { bundleId: 'org.one.ios' },\n    android: { applicationId: \"org.one.android\" },\n  } } })],\n}\n";

    #[test]
    fn the_one_config_gives_both_ids() {
        assert_eq!(
            ids(&[("vite.config.ts", ONE_CONFIG)]),
            [(Platform::Android, "org.one.android".to_string()), (Platform::Ios, "org.one.ios".to_string())]
        );
    }

    #[test]
    fn the_native_project_comes_before_the_configs() {
        let gradle = "android {\n    namespace \"org.space\"\n    defaultConfig {\n        // applicationId \"org.comment\"\n        applicationId \"org.gradle.app\"\n    }\n}\n";
        let pbxproj = "\t\t\t\tPRODUCT_BUNDLE_IDENTIFIER = \"$(VARIABLE)\";\n\t\t\t\tPRODUCT_BUNDLE_IDENTIFIER = org.xcode.app;\n";
        let expo = r#"{"expo": {"ios": {"bundleIdentifier": "org.expo.ios"}, "android": {"package": "org.expo.android"}}}"#;
        let files = [
            ("vite.config.ts", ONE_CONFIG),
            ("app.json", expo),
            ("android/app/build.gradle", gradle),
            ("ios/Fixture.xcodeproj/project.pbxproj", pbxproj),
        ];
        assert_eq!(ids(&files), [(Platform::Android, "org.gradle.app".to_string()), (Platform::Ios, "org.xcode.app".to_string())]);
        assert_eq!(ids(&files[..2]), [(Platform::Android, "org.expo.android".to_string()), (Platform::Ios, "org.expo.ios".to_string())]);
        let kts = "android {\n    defaultConfig {\n        applicationId = \"org.kts.app\"\n    }\n}\n";
        assert_eq!(ids(&[("android/app/build.gradle.kts", kts)]), [(Platform::Android, "org.kts.app".to_string())]);
    }

    #[test]
    fn no_config_and_a_value_that_is_no_id_give_nothing() {
        assert_eq!(ids(&[]), []);
        let bad = "ios: { bundleId: `org.${name}` }, android: { applicationId: process.env.ID }";
        assert_eq!(ids(&[("vite.config.ts", bad)]), []);
    }
}
