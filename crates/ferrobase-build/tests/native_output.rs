//! The output directory of a native build: the bundle, the assets as React Native looks for them, the
//! manifest `native.json`, the bundle id, and the safe write of part 5a.
use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    task::Poll,
    time::Duration,
};

use ferrobase_build::{
    BuildError, Bytecode, Cancel, ManifestError, NATIVE_FORMAT_VERSION, NativeFingerprint, NativeOptions, NativeOutput, Platform,
    build_native, read_native_manifest,
};
use sha2::{Digest, Sha256};

const EXAMPLE_MODULES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example/node_modules");

fn write(root: &Path, name: &str, bytes: &[u8]) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, bytes).unwrap();
}

/// A PNG header with the size `width` × `height` in its IHDR chunk.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

/// A BMP file header and BITMAPINFOHEADER of `width` × `height` (a negative height is a top-down image).
fn bmp(width: i32, height: i32) -> Vec<u8> {
    let mut bytes = b"BM".to_vec();
    bytes.extend(54u32.to_le_bytes());
    bytes.extend([0; 4]);
    bytes.extend(54u32.to_le_bytes());
    bytes.extend(40u32.to_le_bytes());
    bytes.extend(width.to_le_bytes());
    bytes.extend(height.to_le_bytes());
    bytes.extend([1, 0, 24, 0]);
    bytes.extend([0; 24]);
    bytes
}

/// A JPEG with an APP0 segment and then a baseline start-of-frame marker of `width` × `height`.
fn jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
    bytes.extend(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    bytes.extend([0xff, 0xc0, 0x00, 0x11, 0x08]);
    bytes.extend(height.to_be_bytes());
    bytes.extend(width.to_be_bytes());
    bytes.extend([0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
    bytes.extend([0xff, 0xd9]);
    bytes
}

/// A RIFF WebP file with one chunk.
fn webp(chunk: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    body.extend(chunk);
    body.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
    body.extend(data);
    if data.len() % 2 == 1 {
        body.push(0);
    }
    let mut bytes = b"RIFF".to_vec();
    bytes.extend(u32::try_from(body.len()).unwrap().to_le_bytes());
    bytes.extend(body);
    bytes
}

/// A lossy WebP (`VP8 `) of `width` × `height`.
fn webp_lossy(width: u16, height: u16) -> Vec<u8> {
    let mut data = vec![0x00, 0x00, 0x00, 0x9d, 0x01, 0x2a];
    data.extend(width.to_le_bytes());
    data.extend(height.to_le_bytes());
    webp(b"VP8 ", &data)
}

/// A lossless WebP (`VP8L`) of `width` × `height`.
fn webp_lossless(width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width - 1, height - 1);
    let bits = w | (h << 14);
    let mut data = vec![0x2f];
    data.extend(bits.to_le_bytes());
    webp(b"VP8L", &data)
}

/// An extended WebP (`VP8X`) of `width` × `height`.
fn webp_extended(width: u32, height: u32) -> Vec<u8> {
    let mut data = vec![0u8; 4];
    data.extend(&(width - 1).to_le_bytes()[..3]);
    data.extend(&(height - 1).to_le_bytes()[..3]);
    webp(b"VP8X", &data)
}

/// A GIF header of `width` × `height`.
fn gif(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = b"GIF89a".to_vec();
    bytes.extend(width.to_le_bytes());
    bytes.extend(height.to_le_bytes());
    bytes.extend([0, 0, 0, 0x3b]);
    bytes
}

/// A small One app with the example's `node_modules`, whose page imports each of `imports`
/// (`(name, path from app/)`); `files` are written as they are.
fn app(dir: &Path, imports: &[(&str, &str)], files: &[(&str, Vec<u8>)]) -> PathBuf {
    app_with_packages(dir, imports, files, &[])
}

/// As [`app`], with `packages` (`(path under node_modules, bytes)`) written into a real `node_modules`
/// directory that links each package of the example.
fn app_with_packages(dir: &Path, imports: &[(&str, &str)], files: &[(&str, Vec<u8>)], packages: &[(&str, Vec<u8>)]) -> PathBuf {
    let app = dir.join("app");
    write(&app, "package.json", b"{\"name\": \"native-output\"}");
    write(&app, "app/_layout.tsx", b"import { Slot } from 'one'\nexport default function L() { return <Slot /> }\n");
    let mut page = String::new();
    for (name, path) in imports {
        page.push_str(&format!("import {name} from '{path}'\n"));
    }
    let names: Vec<&str> = imports.iter().map(|(name, _)| *name).collect();
    page.push_str(&format!("export default function P() {{ return String([{}, 'MARKER_PAGE']) }}\n", names.join(", ")));
    write(&app, "app/index.tsx", page.as_bytes());
    for (path, bytes) in files {
        write(&app, path, bytes);
    }
    let example = Path::new(EXAMPLE_MODULES)
        .canonicalize()
        .unwrap_or_else(|e| panic!("cannot find example/node_modules ({e}); run `pnpm install --frozen-lockfile` in example/"));
    if packages.is_empty() {
        std::os::unix::fs::symlink(example, app.join("node_modules")).unwrap();
        return app;
    }
    let modules = app.join("node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    for entry in std::fs::read_dir(&example).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
    for (path, bytes) in packages {
        write(&modules, path, bytes);
    }
    app
}

/// A progressive JPEG (`SOF2`) of `width` × `height`, after an APP1 (Exif) segment.
fn jpeg_progressive_with_exif(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1, 0x00, 0x10];
    bytes.extend(b"Exif\0\0MM\0\x2a\0\0\0\x08");
    bytes.extend([0xff, 0xc2, 0x00, 0x11, 0x08]);
    bytes.extend(height.to_be_bytes());
    bytes.extend(width.to_be_bytes());
    bytes.extend([0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
    bytes.extend([0xff, 0xd9]);
    bytes
}

/// A JPEG with an APP1 (Exif) segment, then a baseline frame, as a phone camera writes it.
fn jpeg_with_exif(width: u16, height: u16) -> Vec<u8> {
    let plain = jpeg(width, height);
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1, 0x00, 0x10];
    bytes.extend(b"Exif\0\0II\x2a\0\x08\0\0\0");
    bytes.extend(&plain[2..]);
    bytes
}

/// The app of most tests: an image of the app in `lib/media`.
fn pixel_app(dir: &Path) -> PathBuf {
    app(dir, &[("pixel", "../lib/media/pixel.png")], &[("lib/media/pixel.png", png(3, 2))])
}

fn options(platform: Platform) -> NativeOptions {
    NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

async fn build(app: &Path, out: &Path, options: &NativeOptions) -> Result<(NativeOutput, String), BuildError> {
    let output = build_native(app, out, options).await?;
    let code = std::fs::read_to_string(out.join("bundle.js")).unwrap();
    Ok((output, code))
}

fn read_tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = walkdir::WalkDir::new(dir)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
        .collect();
    files.sort();
    files
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The asset files of the app in the output: not the bundle, and not the assets of packages (React
/// Navigation has some).
fn app_assets(output: &NativeOutput) -> Vec<&str> {
    output.manifest.files.keys().map(String::as_str).filter(|p| *p != "bundle.js" && !p.contains("node_modules")).collect()
}

/// The object that the bundle registers for the asset `name`, with no white space:
/// `{__packager_asset:true,name:"pixel",...}`.
fn registered(code: &str, name: &str) -> String {
    let flat: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let needle = format!("name:\"{name}\",");
    let at = flat.find(&needle).unwrap_or_else(|| panic!("the asset {name} is not registered in the bundle"));
    let start = flat[..at].rfind('{').unwrap();
    let end = at + flat[at..].find('}').unwrap();
    flat[start..=end].to_string()
}

#[tokio::test]
async fn output_has_the_bundle_the_assets_and_the_manifest() {
    let work = ferrobase_testlog::private_tempdir();
    let app = pixel_app(work.path());
    for (platform, asset) in [(Platform::Ios, "assets/lib/media/pixel.png"), (Platform::Android, "drawable-mdpi/lib_media_pixel.png")] {
        let out = work.path().join(format!("out-{platform}"));
        let (output, code) = build(&app, &out, &options(platform)).await.unwrap();
        assert!(code.contains("MARKER_PAGE"), "{platform}: the page is not in the bundle");
        let object = registered(&code, "pixel");
        let hash = &sha256(&png(3, 2))[..16];
        assert_eq!(
            object,
            format!(
                "{{__packager_asset:true,name:\"pixel\",type:\"png\",scales:[1],httpServerLocation:\"/assets/lib/media\",hash:\"{hash}\",width:3,height:2}}"
            ),
            "{platform}"
        );
        assert!(code.contains("registerAsset"), "{platform}: the asset module does not call the registry");
        assert_eq!(std::fs::read(out.join(asset)).unwrap(), png(3, 2), "{platform}: {asset}");

        let manifest = read_native_manifest(&out).unwrap();
        assert_eq!(manifest, output.manifest);
        assert_eq!(manifest.launch, "bundle.js");
        assert_eq!(manifest.platform, platform.as_str());
        assert_eq!(manifest.bytecode_version, None);
        assert_eq!(manifest.format_version, NATIVE_FORMAT_VERSION);
        assert_eq!(manifest.fingerprint, None);
        assert_eq!(manifest.bundle_id.len(), 20);
        assert!(manifest.bundle_id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{}", manifest.bundle_id);
        // Every file of the directory is listed with its real size and hash; the manifest lists no other.
        let mut on_disk = BTreeMap::new();
        for (path, bytes) in read_tree(&out) {
            if path != "native.json" {
                on_disk.insert(path, (bytes.len() as u64, sha256(&bytes)));
            }
        }
        let listed: BTreeMap<String, (u64, String)> =
            manifest.files.iter().map(|(path, entry)| (path.clone(), (entry.bytes, entry.sha256.clone()))).collect();
        assert_eq!(listed, on_disk, "{platform}");
        assert!(listed.contains_key("bundle.js"));
        assert_eq!(app_assets(&output), [asset]);
        // A package's asset (React Navigation's back icon) has its place from the package's name.
        let package_asset = match platform {
            Platform::Ios => "assets/node_modules/@react-navigation/elements/lib/module/assets/back-icon.png",
            _ => "drawable-mdpi/node_modules_reactnavigation_elements_lib_module_assets_backicon.png",
        };
        assert!(listed.contains_key(package_asset), "{platform}: no {package_asset}");
        let mut files: Vec<String> = on_disk.keys().cloned().collect();
        files.push("native.json".into());
        files.sort();
        assert_eq!(output.files, files);
        // The manifest is JSON with the names of the format.
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(out.join("native.json")).unwrap()).unwrap();
        let keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        // iOS also has the link set of the bundle (One's feature groups and SDK frameworks; `native_link_set`).
        let expected: &[&str] = match platform {
            Platform::Ios => &["bundleId", "bytecodeVersion", "files", "fingerprint", "formatVersion", "iosLinkSet", "launch", "platform"],
            _ => &["bundleId", "bytecodeVersion", "files", "fingerprint", "formatVersion", "launch", "platform"],
        };
        assert_eq!(keys, expected, "{platform}");
        // No path of the build machine in the output.
        for (path, bytes) in read_tree(&out) {
            let text = String::from_utf8_lossy(&bytes);
            for part in [work.path().canonicalize().unwrap(), Path::new(EXAMPLE_MODULES).canonicalize().unwrap()] {
                assert!(!text.contains(&*part.to_string_lossy()), "{path} has the path {}", part.display());
            }
        }
    }
}

// Metro's default `assetExts` has `bmp`, and Metro gives a BMP its size (`isAssetTypeAnImage`). Android has no
// BMP drawable type, so the file goes to `raw/`.
#[tokio::test]
async fn a_bmp_is_an_image_asset_with_a_size_that_android_puts_in_raw() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path(), &[("marker", "../assets/marker.bmp")], &[("assets/marker.bmp", bmp(16, -12))]);
    let out = work.path().join("out");
    let (output, code) = build(&app, &out, &options(Platform::Android)).await.unwrap();
    assert_eq!(app_assets(&output), ["raw/assets_marker.bmp"]);
    assert_eq!(
        registered(&code, "marker"),
        format!(
            "{{__packager_asset:true,name:\"marker\",type:\"bmp\",scales:[1],httpServerLocation:\"/assets/assets\",hash:\"{}\",width:16,height:12}}",
            &sha256(&bmp(16, -12))[..16]
        )
    );
    let ios = work.path().join("ios");
    let (output, _) = build(&app, &ios, &options(Platform::Ios)).await.unwrap();
    assert_eq!(app_assets(&output), ["assets/assets/marker.bmp"]);
}

#[tokio::test]
async fn android_asset_names_are_resource_names() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(
        work.path(),
        &[("logo", "../lib/My Images/Big-Logo.png"), ("font", "../lib/fonts/Mono.ttf")],
        &[("lib/My Images/Big-Logo.png", png(4, 4)), ("lib/fonts/Mono.ttf", b"font bytes".to_vec())],
    );
    let out = work.path().join("out");
    let (output, code) = build(&app, &out, &options(Platform::Android)).await.unwrap();
    // React Native's `getAndroidResourceIdentifier`: the path in lower case, `/` as `_`, no other character.
    // A file type that is no drawable (a font) goes to `raw/` (`getAndroidResourceFolderName`).
    let assets = app_assets(&output);
    assert_eq!(assets, ["drawable-mdpi/lib_myimages_biglogo.png", "raw/lib_fonts_mono.ttf"]);
    // The font has no size: React Native's registry does not need one for a file that is no image.
    assert_eq!(
        registered(&code, "Mono"),
        format!(
            "{{__packager_asset:true,name:\"Mono\",type:\"ttf\",scales:[1],httpServerLocation:\"/assets/lib/fonts\",hash:\"{}\"}}",
            &sha256(b"font bytes")[..16]
        )
    );
    // The registry gets the directory as it is: the resource name is React Native's to make.
    assert!(code.contains("httpServerLocation: \"/assets/lib/My Images\""), "the directory of Big-Logo changed");
    // iOS keeps the path as it is.
    let ios = work.path().join("ios");
    let (output, _) = build(&app, &ios, &options(Platform::Ios)).await.unwrap();
    let assets = app_assets(&output);
    assert_eq!(assets, ["assets/lib/My Images/Big-Logo.png", "assets/lib/fonts/Mono.ttf"]);

    // Two assets with one Android name: the build names both files and writes nothing.
    let work = ferrobase_testlog::private_tempdir();
    let app = self::app(
        work.path(),
        &[("a", "../lib/a-b/x.png"), ("b", "../lib/ab/x.png")],
        &[("lib/a-b/x.png", png(1, 1)), ("lib/ab/x.png", png(2, 2))],
    );
    let out = work.path().join("out");
    let error = build(&app, &out, &options(Platform::Android)).await.unwrap_err();
    assert_eq!(error.code(), "native_asset", "{error}");
    let text = error.to_string();
    assert!(text.contains("lib/a-b/x.png") && text.contains("lib/ab/x.png") && text.contains("lib_ab_x"), "{text}");
    assert!(!out.exists());
    // On iOS the two have two paths.
    build(&app, &out, &options(Platform::Ios)).await.unwrap();
}

#[tokio::test]
async fn jpeg_and_webp_assets_have_their_real_size() {
    /// The name, the extension, the bytes and the size of one image.
    type Case = (&'static str, &'static str, Vec<u8>, (u32, u32));
    let work = ferrobase_testlog::private_tempdir();
    let cases: [Case; 7] = [
        ("photo", "jpg", jpeg(37, 21), (37, 21)),
        ("camera", "jpeg", jpeg_with_exif(4032, 3024), (4032, 3024)),
        ("progressive", "jpg", jpeg_progressive_with_exif(640, 427), (640, 427)),
        ("lossy", "webp", webp_lossy(40, 30), (40, 30)),
        ("lossless", "webp", webp_lossless(300, 17), (300, 17)),
        // Not 1000: the printer of the bundle may write it as `1e3`.
        ("extended", "webp", webp_extended(1001, 999), (1001, 999)),
        ("anim", "gif", gif(12, 9), (12, 9)),
    ];
    let imports: Vec<(String, String)> =
        cases.iter().map(|(name, ext, ..)| ((*name).to_string(), format!("../lib/media/{name}.{ext}"))).collect();
    let import_refs: Vec<(&str, &str)> = imports.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let files: Vec<(String, Vec<u8>)> =
        cases.iter().map(|(name, ext, bytes, _)| (format!("lib/media/{name}.{ext}"), bytes.clone())).collect();
    let file_refs: Vec<(&str, Vec<u8>)> = files.iter().map(|(path, bytes)| (path.as_str(), bytes.clone())).collect();
    let app = app(work.path(), &import_refs, &file_refs);
    let (_, code) = build(&app, &work.path().join("out"), &options(Platform::Ios)).await.unwrap();
    for (name, ext, _, (width, height)) in &cases {
        let object = registered(&code, name);
        assert!(object.contains(&format!("type:\"{ext}\"")), "{object}");
        assert!(object.ends_with(&format!(",width:{width},height:{height}}}")), "{name}: {object}");
    }
}

#[tokio::test]
async fn asset_with_an_unreadable_size_fails_with_its_name() {
    for (file, bytes) in [
        ("lib/media/broken.png", b"not an image".to_vec()),
        ("lib/media/empty.png", Vec::new()),
        ("lib/media/zero.png", png(0, 0)),
        ("lib/media/cut.jpg", jpeg(5, 5)[..12].to_vec()),
    ] {
        let work = ferrobase_testlog::private_tempdir();
        let app = app(work.path(), &[("image", &format!("../{file}"))], &[(file, bytes)]);
        let out = work.path().join("out");
        let error = build(&app, &out, &options(Platform::Ios)).await.unwrap_err();
        assert!(matches!(&error, BuildError::NativeAsset { file: named, .. } if named == file), "{file}: {error}");
        assert_eq!(error.code(), "native_asset");
        assert_eq!(error.diagnostics()[0].file.as_deref(), Some(file));
        assert!(!out.exists(), "{file}: a failed build wrote its output");
    }
}

/// The size error names the types whose size the build reads; an image type with no such reader (SVG) is not
/// supported on native, and the error says so.
#[tokio::test]
async fn size_errors_name_the_types_that_the_build_reads() {
    let work = ferrobase_testlog::private_tempdir();
    let file = "lib/media/broken.png";
    let app_dir = app(work.path(), &[("image", &format!("../{file}"))], &[(file, b"not an image".to_vec())]);
    let error = build(&app_dir, &work.path().join("out"), &options(Platform::Ios)).await.unwrap_err();
    assert!(error.to_string().contains("PNG, JPEG, GIF, WebP or BMP"), "{error}");

    let work = ferrobase_testlog::private_tempdir();
    let file = "lib/media/logo.svg";
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"/>".to_vec();
    let app_dir = app(work.path(), &[("image", &format!("../{file}"))], &[(file, svg)]);
    let error = build(&app_dir, &work.path().join("out"), &options(Platform::Android)).await.unwrap_err();
    assert_eq!(error.code(), "native_asset", "{error}");
    let text = error.to_string();
    for part in ["logo.svg", "svg", "not supported on native", "PNG, JPEG, GIF, WebP or BMP"] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[tokio::test]
async fn scale_files_are_listed() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(
        work.path(),
        &[("icon", "../lib/media/icon.png"), ("logo", "../lib/media/logo.png"), ("badge", "../lib/media/badge.png")],
        &[
            ("lib/media/icon.png", png(10, 6)),
            ("lib/media/icon@2x.png", png(20, 12)),
            ("lib/media/icon@3x.png", png(30, 18)),
            ("lib/media/icon@1.5x.png", png(15, 9)),
            // Only a scaled file: the size is the file's size over its scale.
            ("lib/media/logo@2x.png", png(9, 4)),
            // A file of the platform wins over the plain file on that platform, with its own scales.
            ("lib/media/badge.png", png(5, 5)),
            ("lib/media/badge.ios.png", png(7, 7)),
            ("lib/media/badge@2x.ios.png", png(14, 14)),
            ("lib/media/badge.android.png", png(8, 8)),
        ],
    );
    let ios = work.path().join("ios");
    let (output, code) = build(&app, &ios, &options(Platform::Ios)).await.unwrap();
    let icon = registered(&code, "icon");
    // iOS registers the scales that it copies: 1.5 is not one of them.
    assert!(icon.contains("scales:[1,2,3]"), "{icon}");
    assert!(icon.ends_with(",width:10,height:6}"), "{icon}");
    let logo = registered(&code, "logo");
    assert!(logo.contains("scales:[2]") && logo.ends_with(",width:4.5,height:2}"), "{logo}");
    let badge = registered(&code, "badge");
    assert!(badge.contains("scales:[1,2]") && badge.ends_with(",width:7,height:7}"), "{badge}");
    // The hash covers every file of the asset, in the order of the scales.
    let mut all = png(7, 7);
    all.extend(png(14, 14));
    assert!(badge.contains(&format!("hash:\"{}\"", &sha256(&all)[..16])), "{badge}");
    // React Native's CLI copies the iOS scales 1, 2 and 3 only; the name drops the platform.
    let assets = app_assets(&output);
    assert_eq!(
        assets,
        [
            "assets/lib/media/badge.png",
            "assets/lib/media/badge@2x.png",
            "assets/lib/media/icon.png",
            "assets/lib/media/icon@2x.png",
            "assets/lib/media/icon@3x.png",
            "assets/lib/media/logo@2x.png",
        ]
    );
    assert_eq!(std::fs::read(ios.join("assets/lib/media/badge.png")).unwrap(), png(7, 7));

    let android = work.path().join("android");
    let (output, code) = build(&app, &android, &options(Platform::Android)).await.unwrap();
    let badge = registered(&code, "badge");
    assert!(badge.contains("scales:[1]") && badge.ends_with(",width:8,height:8}"), "{badge}");
    let assets = app_assets(&output);
    assert_eq!(
        assets,
        [
            "drawable-hdpi/lib_media_icon.png",
            "drawable-mdpi/lib_media_badge.png",
            "drawable-mdpi/lib_media_icon.png",
            "drawable-xhdpi/lib_media_icon.png",
            "drawable-xhdpi/lib_media_logo.png",
            "drawable-xxhdpi/lib_media_icon.png",
        ]
    );
    assert_eq!(std::fs::read(android.join("drawable-mdpi/lib_media_badge.png")).unwrap(), png(8, 8));

    // Metro does not resolve an import of a scaled file itself: the import names the plain file.
    let work = ferrobase_testlog::private_tempdir();
    let app = self::app(work.path(), &[("icon", "../lib/media/icon@2x.png")], &[("lib/media/icon@2x.png", png(2, 2))]);
    let error = build(&app, &work.path().join("out"), &options(Platform::Ios)).await.unwrap_err();
    assert_eq!(error.code(), "native_asset", "{error}");
    assert!(error.to_string().contains("lib/media/icon@2x.png"), "{error}");
}

#[tokio::test]
async fn bundle_id_is_equal_for_the_same_app_in_two_directories() {
    let first = ferrobase_testlog::private_tempdir();
    let second = ferrobase_testlog::private_tempdir();
    let a = pixel_app(first.path());
    let b = pixel_app(&second.path().join("deeper/place"));
    let out_a = first.path().join("out");
    let out_b = second.path().join("elsewhere/native");
    let (one, code_a) = build(&a, &out_a, &options(Platform::Android)).await.unwrap();
    let (two, code_b) = build(&b, &out_b, &options(Platform::Android)).await.unwrap();
    assert!(code_a == code_b, "two apps with the same source in two directories have two bundles");
    assert_eq!(one.manifest.bundle_id, two.manifest.bundle_id);
    assert_eq!(read_tree(&out_a), read_tree(&out_b));
}

/// A build with a fingerprint is an update: a fingerprint or a path that breaks the grammar of the update id fails the
/// build before the output is replaced, so the last good output stays.
#[tokio::test]
async fn a_build_that_cannot_be_an_update_keeps_the_last_output() {
    let work = ferrobase_testlog::private_tempdir();
    let app = pixel_app(work.path());
    let out = work.path().join("out");
    // Android: an iOS build checks its fingerprint against the app's native tree (`native_link_set`).
    let fingerprint =
        |text: &str| NativeOptions { fingerprint: Some(NativeFingerprint::Given(text.to_string())), ..options(Platform::Android) };
    build_native(&app, &out, &fingerprint("0123456789abcdef0123")).await.unwrap();
    let before = read_tree(&out);
    let error = build_native(&app, &out, &fingerprint("ab\u{1}c")).await.unwrap_err();
    assert_eq!(error.code(), "ota_bundle_invalid", "{error}");
    assert_eq!(read_tree(&out), before);
}

#[tokio::test]
async fn bundle_id_changes_with_the_platform_the_fingerprint_and_a_source_change() {
    let work = ferrobase_testlog::private_tempdir();
    let app = pixel_app(work.path());
    // One output directory for all builds: each one replaces the last.
    let out = work.path().join("out");
    let id = |output: NativeOutput| output.manifest.bundle_id;
    let base = id(build_native(&app, &out, &options(Platform::Ios)).await.unwrap());
    assert_eq!(base, id(build_native(&app, &out, &options(Platform::Ios)).await.unwrap()), "one input gave two ids");
    let android = id(build_native(&app, &out, &options(Platform::Android)).await.unwrap());
    // Android: an iOS build checks its fingerprint against the app's native tree (`native_link_set`).
    let fingerprint =
        |text: &str| NativeOptions { fingerprint: Some(NativeFingerprint::Given(text.to_string())), ..options(Platform::Android) };
    let output = build_native(&app, &out, &fingerprint("abc")).await.unwrap();
    assert_eq!(output.manifest.fingerprint.as_deref(), Some("abc"));
    let abc = id(output);
    let abd = id(build_native(&app, &out, &fingerprint("abd")).await.unwrap());
    let minified = id(build_native(&app, &out, &NativeOptions { minify: true, ..options(Platform::Ios) }).await.unwrap());
    write(&app, "app/other.tsx", b"export default function O() { return 'MARKER_OTHER' }\n");
    let source = id(build_native(&app, &out, &options(Platform::Ios)).await.unwrap());
    write(&app, "lib/media/pixel.png", &png(3, 3));
    let asset = id(build_native(&app, &out, &options(Platform::Ios)).await.unwrap());
    let all = [&base, &android, &abc, &abd, &minified, &source, &asset];
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            assert_ne!(a, b, "two different builds have one id: {all:?}");
        }
    }
    assert_eq!(names(work.path()), ["app", "out"], "a build left a directory beside the output");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_build_keeps_the_last_output() {
    let work = ferrobase_testlog::private_tempdir();
    let app = pixel_app(work.path());
    let parent = work.path().join("site");
    std::fs::create_dir(&parent).unwrap();
    let out = parent.join("native");

    // No earlier output: a cancelled build writes none.
    let cancel = Cancel::new();
    assert!(cancel.cancel());
    let error = build_native(&app, &out, &NativeOptions { cancel, ..options(Platform::Ios) }).await.unwrap_err();
    assert!(matches!(error, BuildError::Cancelled), "{error}");
    assert_eq!(names(&parent), Vec::<String>::new());

    build_native(&app, &out, &options(Platform::Ios)).await.unwrap();
    let before = read_tree(&out);
    // A change, so that a build that did run would change the output.
    write(&app, "app/other.tsx", b"export default function O() { return 'MARKER_OTHER' }\n");

    let cancel = Cancel::new();
    assert!(cancel.cancel());
    let error = build_native(&app, &out, &NativeOptions { cancel, ..options(Platform::Ios) }).await.unwrap_err();
    assert!(matches!(error, BuildError::Cancelled), "{error}");
    assert_eq!(read_tree(&out), before);
    assert_eq!(names(&parent), ["native"]);

    // A build that fails (an image with no size) leaves the last output.
    write(&app, "lib/media/pixel.png", b"broken");
    let error = build_native(&app, &out, &options(Platform::Ios)).await.unwrap_err();
    assert_eq!(error.code(), "native_asset", "{error}");
    assert_eq!(read_tree(&out), before);
    assert_eq!(names(&parent), ["native"]);
    write(&app, "lib/media/pixel.png", &png(3, 2));

    // A build future that is dropped while it runs leaves no directory and the output as it was.
    let options = options(Platform::Ios);
    let mut dropped_while_running = 0;
    for polls in [1_usize, 4, 16] {
        let mut build = Box::pin(build_native(&app, &out, &options));
        let mut finished = false;
        for _ in 0..polls {
            finished = std::future::poll_fn(|cx| Poll::Ready(build.as_mut().poll(cx).is_ready())).await;
            if finished {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        drop(build);
        if finished {
            // The build won: its output is complete and verified.
            read_native_manifest(&out).unwrap();
            break;
        }
        dropped_while_running += 1;
        assert_eq!(read_tree(&out), before, "the output changed after {polls} polls");
        assert_eq!(names(&parent), ["native"], "a directory is left after {polls} polls");
    }
    assert!(dropped_while_running > 0, "no build was dropped while it ran");
}

#[tokio::test]
async fn read_native_manifest_refuses_a_web_build_directory() {
    let work = ferrobase_testlog::private_tempdir();
    let app = pixel_app(work.path());
    let web = work.path().join("web");
    ferrobase_build::build_web(&app, &web, &ferrobase_build::BuildOptions::default()).await.unwrap();
    let error = read_native_manifest(&web).unwrap_err();
    assert!(matches!(&error, ManifestError::Read { file, .. } if file == "native.json"), "{error}");
    // The native build does not replace a web build, and the web build does not replace a native one.
    let error = build_native(&app, &web, &options(Platform::Ios)).await.unwrap_err();
    assert!(
        matches!(&error, BuildError::OutputNotABuild { unexpected, .. } if unexpected == "assets" || unexpected == "build.json"),
        "{error}"
    );
    let native = work.path().join("native");
    build_native(&app, &native, &options(Platform::Ios)).await.unwrap();
    let error = ferrobase_build::build_web(&app, &native, &ferrobase_build::BuildOptions::default()).await.unwrap_err();
    assert!(matches!(&error, BuildError::OutputNotABuild { .. }), "{error}");
    assert!(read_native_manifest(&native).is_ok());
    assert!(ferrobase_build::read_manifest(&native).is_err());

    // A file added to a native output, and a changed file, are refused by the reader.
    std::fs::write(native.join("extra.txt"), "x").unwrap();
    assert!(matches!(read_native_manifest(&native).unwrap_err(), ManifestError::Unlisted { file, .. } if file == "extra.txt"));
    std::fs::remove_file(native.join("extra.txt")).unwrap();
    std::fs::write(native.join("bundle.js"), "changed").unwrap();
    assert!(matches!(read_native_manifest(&native).unwrap_err(), ManifestError::Mismatch { file, .. } if file == "bundle.js"));
    // An unknown key is refused.
    let text = std::fs::read_to_string(native.join("native.json")).unwrap();
    std::fs::write(native.join("native.json"), text.replacen('{', "{\"extra\": 1,", 1)).unwrap();
    assert!(matches!(read_native_manifest(&native).unwrap_err(), ManifestError::Invalid { .. }));
}

#[tokio::test]
async fn android_resources_with_one_name_and_two_extensions_fail_with_both_files() {
    // aapt2 names a resource by its type (`drawable`, `raw`) and the file name without the extension, and
    // React Native looks an embedded asset up by that name only: `a.png` and `a.jpg` are one resource.
    for (kind, first, second) in [("drawable", "lib/a.png", "lib/a.jpg"), ("raw", "lib/s.mp3", "lib/s.wav")] {
        let work = ferrobase_testlog::private_tempdir();
        let bytes = |file: &str| match file.rsplit_once('.').map(|(_, ext)| ext) {
            Some("png") => png(2, 2),
            Some("jpg") => jpeg(2, 2),
            _ => b"sound".to_vec(),
        };
        let app = app(
            work.path(),
            &[("one", &format!("../{first}")), ("two", &format!("../{second}"))],
            &[(first, bytes(first)), (second, bytes(second))],
        );
        let out = work.path().join("android");
        let error = build(&app, &out, &options(Platform::Android)).await.unwrap_err();
        assert_eq!(error.code(), "native_asset", "{kind}: {error}");
        let text = error.to_string();
        assert!(text.contains(first) && text.contains(second), "{kind}: {text}");
        assert!(!out.exists());
        // iOS names files by path: the two are two files.
        build(&app, &work.path().join("ios"), &options(Platform::Ios)).await.unwrap();
    }
}

#[tokio::test]
async fn ios_registers_only_the_scales_that_it_copies() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(
        work.path(),
        &[("half", "../lib/media/half.png"), ("four", "../lib/media/four.png")],
        &[
            ("lib/media/half.png", png(4, 4)),
            ("lib/media/half@1.5x.png", png(6, 6)),
            ("lib/media/four.png", png(4, 4)),
            ("lib/media/four@4x.png", png(16, 16)),
        ],
    );
    let ios = work.path().join("ios");
    let (output, code) = build(&app, &ios, &options(Platform::Ios)).await.unwrap();
    for name in ["half", "four"] {
        let object = registered(&code, name);
        assert!(object.contains("scales:[1]"), "{object}");
        assert!(object.contains(&format!("hash:\"{}\"", &sha256(&png(4, 4))[..16])), "the hash covers a file that is not copied: {object}");
    }
    assert_eq!(app_assets(&output), ["assets/lib/media/four.png", "assets/lib/media/half.png"]);
    // Android copies every scale and registers them all.
    let (output, code) = build(&app, &work.path().join("android"), &options(Platform::Android)).await.unwrap();
    assert!(registered(&code, "half").contains("scales:[1,1.5]"));
    assert!(registered(&code, "four").contains("scales:[1,4]"));
    assert_eq!(
        app_assets(&output),
        [
            "drawable-hdpi/lib_media_half.png",
            "drawable-mdpi/lib_media_four.png",
            "drawable-mdpi/lib_media_half.png",
            "drawable-xxxhdpi/lib_media_four.png",
        ]
    );
}

#[tokio::test]
async fn android_resource_names_that_android_refuses_fail_with_the_file() {
    // Assets at the app root: the resource name is the file name, with only [a-z0-9_] kept.
    for (file, why) in [
        ("-.png", "empty"),
        ("日本.png", "empty"),
        ("404.png", "letter"),
        ("class.png", "keyword"),
        ("true.png", "keyword"),
        ("_.png", "keyword"),
    ] {
        let work = ferrobase_testlog::private_tempdir();
        let app = app(work.path(), &[("image", &format!("../{file}"))], &[(file, png(2, 2))]);
        let error = build(&app, &work.path().join("android"), &options(Platform::Android)).await.unwrap_err();
        assert!(matches!(&error, BuildError::NativeAsset { file: named, .. } if named == file), "{file}: {error}");
        assert!(error.to_string().contains(why), "{file}: {error}");
        // iOS has no such rule.
        build(&app, &work.path().join("ios"), &options(Platform::Ios)).await.unwrap();
    }
    // A leading underscore and a name with digits after a letter are valid.
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path(), &[("a", "../_icon.png"), ("b", "../icon2x.png")], &[("_icon.png", png(2, 2)), ("icon2x.png", png(2, 2))]);
    let (output, _) = build(&app, &work.path().join("android"), &options(Platform::Android)).await.unwrap();
    assert_eq!(app_assets(&output), ["drawable-mdpi/_icon.png", "drawable-mdpi/icon2x.png"]);
}

#[tokio::test]
async fn package_specifier_of_an_asset_with_only_scaled_files_resolves() {
    // Metro's `resolveAsset` expands `pkg/img/x.png` to `x@2x.png` as it does a relative path, from app
    // code and from package code.
    let work = ferrobase_testlog::private_tempdir();
    let app = app_with_packages(
        work.path(),
        &[("star", "scaledpkg/img/star.png"), ("user", "scaleduser")],
        &[],
        &[
            ("scaledpkg/package.json", b"{\"name\": \"scaledpkg\", \"version\": \"1.0.0\"}".to_vec()),
            ("scaledpkg/img/star@2x.png", png(8, 6)),
            ("scaledpkg/img/moon@3x.png", png(9, 9)),
            ("scaleduser/package.json", b"{\"name\": \"scaleduser\", \"version\": \"1.0.0\", \"main\": \"index.js\"}".to_vec()),
            ("scaleduser/index.js", b"module.exports = require('scaledpkg/img/moon.png')\n".to_vec()),
        ],
    );
    let (output, code) = build(&app, &work.path().join("ios"), &options(Platform::Ios)).await.unwrap();
    assert!(registered(&code, "star").contains("scales:[2]"));
    assert!(registered(&code, "star").ends_with(",width:4,height:3}"));
    assert!(registered(&code, "moon").contains("scales:[3]"));
    let files: Vec<&str> = output.manifest.files.keys().map(String::as_str).filter(|p| p.contains("scaledpkg")).collect();
    assert_eq!(files, ["assets/node_modules/scaledpkg/img/moon@3x.png", "assets/node_modules/scaledpkg/img/star@2x.png"]);
}
