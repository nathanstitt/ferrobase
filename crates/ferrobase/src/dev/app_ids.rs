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
/// The largest file that the server reads for an id, in bytes.
const MAX_FILE: usize = 1 << 20;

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
        .find_map(|name| read(&app.join("android/app").join(name)).and_then(|text| gradle_id(&text)))
        .or_else(|| expo_value("android", "package"))
        .or_else(|| one.as_deref().and_then(|text| quoted_after(&strip_comments(text), "applicationId")));
    let ios = xcode_bundle_id(app)
        .or_else(|| expo_value("ios", "bundleIdentifier"))
        .or_else(|| one.as_deref().and_then(|text| quoted_after(&strip_comments(text), "bundleId")));
    [(Platform::Android, android), (Platform::Ios, ios)].into_iter().filter_map(|(platform, id)| Some((platform, id?))).collect()
}

/// The text of a regular file of at most [`MAX_FILE`] bytes. A directory, a pipe, a device and a large file give nothing:
/// the server reads the app's files at its start, and a read of a pipe would wait for ever.
fn read(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE as u64 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// `text` with the `//` and `/* */` comments replaced by nothing (a line feed stays). A comment mark inside a string
/// literal (`"` or `'`) is no comment.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), _) if c == open => {
                quote = None;
                out.push(c);
            }
            (Some(_), '\\') => {
                out.push(c);
                out.extend(chars.next());
            }
            (Some(_), _) => out.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                out.push(c);
            }
            (None, '/') if chars.peek() == Some(&'/') => while chars.next_if(|next| *next != '\n').is_some() {},
            (None, '/') if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for next in chars.by_ref() {
                    if last == '*' && next == '/' {
                        break;
                    }
                    last = next;
                }
                out.push(' ');
            }
            (None, _) => out.push(c),
        }
    }
    out
}

/// The `applicationId` of a gradle file, with the `applicationIdSuffix` of its `debug` build type: the id of the debug
/// binary that the dev server serves.
fn gradle_id(text: &str) -> Option<String> {
    let text = strip_comments(text);
    let id = quoted_after(&text, "applicationId")?;
    let suffix = debug_suffix(&text).unwrap_or_default();
    let full = format!("{id}{suffix}");
    is_id(&full).then_some(full)
}

/// The `applicationIdSuffix` in a `debug { … }` block. Other blocks that are named `debug` (the signing config) have none.
fn debug_suffix(text: &str) -> Option<String> {
    text.match_indices("debug").find_map(|(at, word)| {
        let before = text[..at].chars().next_back();
        let rest = text[at + word.len()..].trim_start();
        let boundary = before.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        let body = rest.strip_prefix('{').filter(|_| boundary)?;
        let mut depth = 1_usize;
        for (index, c) in body.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return quoted_after(&body[..index], "applicationIdSuffix");
                    }
                }
                _ => {}
            }
        }
        None
    })
}

/// Whether `id` is a literal native id: letters, digits, `.`, `_` and `-`, at most [`MAX_ID`] bytes.
fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// The first literal id after the word `key` in `text` (`key "id"`, `key = "id"`, `key: 'id'`). The caller took the
/// comments out with [`strip_comments`].
fn quoted_after(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        line.match_indices(key).find_map(|(index, _)| {
            let after = &line[index + key.len()..];
            if after.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                return None;
            }
            let rest = after.trim_start();
            let rest = rest.strip_prefix([':', '=']).unwrap_or(rest).trim_start();
            let quote = rest.chars().next().filter(|c| ['"', '\''].contains(c))?;
            let (id, _) = rest[1..].split_once(quote)?;
            is_id(id).then(|| id.to_string())
        })
    })
}

/// The literal `PRODUCT_BUNDLE_IDENTIFIER` of the app target of the Xcode project in `ios/`: its Debug configuration, else
/// its first. A project with no app target that the text shows gives no id: the first literal of the file could be the id of
/// a test target.
fn xcode_bundle_id(app: &Path) -> Option<String> {
    let projects = std::fs::read_dir(app.join("ios")).ok()?;
    let mut paths: Vec<_> = projects
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "xcodeproj"))
        .collect();
    paths.sort();
    paths
        .iter()
        .filter_map(|project| read(&project.join("project.pbxproj")))
        .find_map(|text| app_target_bundle_id(&text))
}

/// The first literal `PRODUCT_BUNDLE_IDENTIFIER` in `text`.
fn first_bundle_id(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let value = line.trim().strip_prefix("PRODUCT_BUNDLE_IDENTIFIER")?.trim_start().strip_prefix('=')?;
        let id = value.trim().trim_end_matches(';').trim().trim_matches('"');
        is_id(id).then(|| id.to_string())
    })
}

/// The object `id` of a pbxproj (`\t\t<id> /* name */ = { … \n\t\t};`).
fn pbx_object<'a>(text: &'a str, id: &str) -> Option<&'a str> {
    let start = text.find(&format!("\n\t\t{id} "))? + 1;
    let rest = &text[start..];
    Some(&rest[..rest.find("\n\t\t};")?])
}

/// The word after `key =` in an object (`key = WORD /* comment */;`).
fn pbx_value<'a>(object: &'a str, key: &str) -> Option<&'a str> {
    let rest = object.split_once(&format!("{key} = "))?.1;
    rest.split([' ', ';']).next().filter(|word| !word.is_empty())
}

/// The bundle id of the Debug configuration (else the first) of the first target whose product is an application.
fn app_target_bundle_id(text: &str) -> Option<String> {
    let targets = text.split_once("/* Begin PBXNativeTarget section */")?.1.split_once("/* End PBXNativeTarget section */")?.0;
    let target = targets.split("\n\t\t};").find(|object| object.contains("productType = \"com.apple.product-type.application\""))?;
    let list = pbx_object(text, pbx_value(target, "buildConfigurationList")?)?;
    let configs = list.split_once("buildConfigurations = (")?.1.split_once(')')?.0;
    let ids: Vec<(&str, bool)> = configs
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_end_matches(',');
            Some((line.split(' ').next().filter(|id| !id.is_empty())?, line.contains("/* Debug */")))
        })
        .collect();
    let mut debug_first = ids.iter().filter(|(_, is_debug)| *is_debug).chain(ids.iter());
    debug_first.find_map(|(id, _)| pbx_object(text, id).and_then(first_bundle_id))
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
        let expo = r#"{"expo": {"ios": {"bundleIdentifier": "org.expo.ios"}, "android": {"package": "org.expo.android"}}}"#;
        let files = [
            ("vite.config.ts", ONE_CONFIG),
            ("app.json", expo),
            ("android/app/build.gradle", gradle),
            ("ios/Fixture.xcodeproj/project.pbxproj", PBXPROJ),
        ];
        assert_eq!(ids(&files), [(Platform::Android, "org.gradle.app".to_string()), (Platform::Ios, "org.app".to_string())]);
        assert_eq!(ids(&files[..2]), [(Platform::Android, "org.expo.android".to_string()), (Platform::Ios, "org.expo.ios".to_string())]);
        let kts = "android {\n    defaultConfig {\n        applicationId = \"org.kts.app\"\n    }\n}\n";
        assert_eq!(ids(&[("android/app/build.gradle.kts", kts)]), [(Platform::Android, "org.kts.app".to_string())]);
    }

    const GRADLE_COMMENTS: &str = "/*\napplicationId \"org.old\"\n*/\nandroid {\n    foo() // applicationId \"org.trail\"\n    defaultConfig { applicationId \"org.new\" /* applicationId \"org.inline\" */ }\n}\n";

    #[test]
    fn gradle_comments_give_no_id() {
        assert_eq!(ids(&[("android/app/build.gradle", GRADLE_COMMENTS)]), [(Platform::Android, "org.new".to_string())]);
        // Only comments: no id.
        assert_eq!(ids(&[("android/app/build.gradle", "// applicationId \"org.a\"\n/* applicationId \"org.b\" */\n")]), []);
    }

    #[test]
    fn the_debug_suffix_is_part_of_the_android_id() {
        let gradle = "android {\n    buildTypes {\n        release { minifyEnabled true }\n        debug {\n            applicationIdSuffix \".debug\"\n        }\n    }\n    defaultConfig { applicationId \"org.a\" }\n}\n";
        assert_eq!(ids(&[("android/app/build.gradle", gradle)]), [(Platform::Android, "org.a.debug".to_string())]);
        // A suffix of the release type is not the debug binary's.
        let release = "android {\n    buildTypes {\n        release { applicationIdSuffix \".release\" }\n    }\n    defaultConfig { applicationId \"org.a\" }\n}\n";
        assert_eq!(ids(&[("android/app/build.gradle", release)]), [(Platform::Android, "org.a".to_string())]);
    }

    const PBXPROJ: &str = "/* Begin PBXNativeTarget section */\n\t\tT1 /* AppTests */ = {\n\t\t\tisa = PBXNativeTarget;\n\t\t\tbuildConfigurationList = L1 /* list */;\n\t\t\tproductType = \"com.apple.product-type.bundle.unit-test\";\n\t\t};\n\t\tT2 /* App */ = {\n\t\t\tisa = PBXNativeTarget;\n\t\t\tbuildConfigurationList = L2 /* list */;\n\t\t\tproductType = \"com.apple.product-type.application\";\n\t\t};\n/* End PBXNativeTarget section */\n/* Begin XCBuildConfiguration section */\n\t\tC1 /* Debug */ = {\n\t\t\tisa = XCBuildConfiguration;\n\t\t\tbuildSettings = {\n\t\t\t\tPRODUCT_BUNDLE_IDENTIFIER = org.app.Tests;\n\t\t\t};\n\t\t};\n\t\tC2 /* Debug */ = {\n\t\t\tisa = XCBuildConfiguration;\n\t\t\tbuildSettings = {\n\t\t\t\tPRODUCT_BUNDLE_IDENTIFIER = org.app;\n\t\t\t};\n\t\t};\n/* End XCBuildConfiguration section */\n/* Begin XCConfigurationList section */\n\t\tL1 /* list */ = {\n\t\t\tisa = XCConfigurationList;\n\t\t\tbuildConfigurations = (\n\t\t\t\tC1 /* Debug */,\n\t\t\t);\n\t\t};\n\t\tL2 /* list */ = {\n\t\t\tisa = XCConfigurationList;\n\t\t\tbuildConfigurations = (\n\t\t\t\tC2 /* Debug */,\n\t\t\t);\n\t\t};\n/* End XCConfigurationList section */\n";

    #[test]
    fn the_bundle_id_is_the_one_of_the_app_target() {
        assert_eq!(ids(&[("ios/A.xcodeproj/project.pbxproj", PBXPROJ)]), [(Platform::Ios, "org.app".to_string())]);
    }

    #[test]
    fn a_project_with_no_target_section_gives_no_id() {
        let pbxproj = "\t\t\t\tPRODUCT_BUNDLE_IDENTIFIER = org.tests;\n";
        assert_eq!(ids(&[("ios/A.xcodeproj/project.pbxproj", pbxproj)]), []);
    }

    #[test]
    fn a_file_that_is_no_regular_file_or_is_too_large_gives_nothing() {
        let dir = app(&[]);
        std::fs::create_dir_all(dir.path().join("android/app/build.gradle")).unwrap();
        assert_eq!(native_app_ids(dir.path()), []);
        let big = format!("applicationId \"org.big\"\n{}", " ".repeat(MAX_FILE + 1));
        assert_eq!(ids(&[("android/app/build.gradle", &big)]), []);
        let small = format!("applicationId \"org.small\"\n{}", " ".repeat(MAX_FILE - 100));
        assert_eq!(ids(&[("android/app/build.gradle", &small)]), [(Platform::Android, "org.small".to_string())]);
    }

    #[test]
    fn no_config_and_a_value_that_is_no_id_give_nothing() {
        assert_eq!(ids(&[]), []);
        let bad = "ios: { bundleId: `org.${name}` }, android: { applicationId: process.env.ID }";
        assert_eq!(ids(&[("vite.config.ts", bad)]), []);
    }
}
