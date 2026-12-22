//! Q2: native (iOS/Android) bundle of a One app with the Rolldown crate.
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use rolldown::{
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookRenderChunkArgs, HookRenderChunkOutput,
        HookRenderChunkReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn, HookTransformArgs, HookTransformOutput,
        HookTransformReturn, HookUsage, Plugin, PluginContext, SharedLoadPluginContext, SharedTransformPluginContext,
    },
    Bundler, BundlerOptions, BundlerTransformOptions, Either, InputItem, JsxOptions, ModuleType, OutputFormat, Platform, RawMinifyOptions,
    ResolveOptions,
};

use crate::swcx;

const ENTRY: &str = "virtual:one-entry-native";
const ENTRY_RESOLVED: &str = "\0one-entry-native";
const ASSET_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];
const PRELUDE: &str = include_str!("native_prelude.js");
/// uniwind's `SUPPORTED_COMPONENTS` (resolvers.ts 43-67).
const UNIWIND_COMPONENTS: &[&str] = &[
    "ActivityIndicator",
    "Button",
    "FlatList",
    "Image",
    "ImageBackground",
    "InputAccessoryView",
    "KeyboardAvoidingView",
    "Modal",
    "Pressable",
    "RefreshControl",
    "SafeAreaView",
    "ScrollView",
    "SectionList",
    "Switch",
    "Text",
    "TextInput",
    "TouchableHighlight",
    "TouchableNativeFeedback",
    "TouchableOpacity",
    "TouchableWithoutFeedback",
    "View",
    "VirtualizedList",
    "createOrderedCSSStyleSheet",
];

#[derive(Debug)]
struct NativePlugin {
    app: PathBuf,
    lower_loops: bool,
    minify: bool,
    worklets_version: String,
    /// (absolute CSS file, JS module code): the CSS entry of a styling system, already compiled for native.
    css_module: Option<(PathBuf, String)>,
    react_compiler: bool,
    platform: String,
    assets_out: PathBuf,
}

fn route_files(app: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = walkdir::WalkDir::new(app.join("app"))
        .into_iter()
        .filter_map(Result::ok)
        .map(|e| e.into_path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            p.is_file() && (name.ends_with(".tsx") || name.ends_with(".ts")) && !name.contains(".web.") && !name.contains("+api.")
        })
        .collect();
    files.sort();
    files
}

fn png_size(bytes: &[u8]) -> (u32, u32) {
    if bytes.len() < 24 || &bytes[1..4] != b"PNG" {
        return (0, 0);
    }
    let read = |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    (read(16), read(20))
}

/// Port of `vxrn:asset`: an image import becomes an AssetRegistry entry.
/// The file itself is already in the app binary at the same relative path.
fn asset_module(app: &Path, file: &Path, platform: &str, assets_out: &Path) -> anyhow::Result<String> {
    let bytes = std::fs::read(file)?;
    emit_asset(app, file, platform, assets_out, &bytes)?;
    let (width, height) = png_size(&bytes);
    let name = file.file_stem().and_then(|s| s.to_str()).unwrap_or("asset");
    let ext = file.extension().and_then(|s| s.to_str()).unwrap_or("png");
    let dir = file.parent().unwrap().strip_prefix(app).unwrap_or(Path::new("")).display().to_string();
    Ok(format!(
        "module.exports = require('react-native/asset-registry').registerAsset({{ __packager_asset: true, name: {name:?}, type: {ext:?}, scales: [1], httpServerLocation: {:?}, hash: \"spike\", width: {width}, height: {height} }});\n",
        format!("/assets/{dir}")
    ))
}

/// Copies the asset to the place where React Native looks for it in an update:
/// iOS `assets/<dir>/<name>.<ext>`; Android `drawable-mdpi/<resource id>.<ext>`.
fn emit_asset(app: &Path, file: &Path, platform: &str, assets_out: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let relative = file.strip_prefix(app).unwrap_or(file);
    let target = if platform == "android" {
        let id: String = format!("{}", relative.with_extension("").display())
            .to_lowercase()
            .replace('/', "_")
            .chars()
            .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
            .collect();
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("png");
        assets_out.join("drawable-mdpi").join(format!("{id}.{ext}"))
    } else {
        assets_out.join("assets").join(relative)
    };
    std::fs::create_dir_all(target.parent().unwrap())?;
    std::fs::write(target, bytes)?;
    Ok(())
}

/// One's test: a file named `*NativeComponent.*` or in a `spec`/`specs` directory, with a call.
fn is_codegen_spec(id: &str, code: &str) -> bool {
    let name_ok =
        ["NativeComponent.js", "NativeComponent.ts", "NativeComponent.tsx", "NativeComponent.jsx"].iter().any(|s| id.ends_with(s))
            || id.contains("/spec/")
            || id.contains("/specs/");
    let is_source = [".js", ".ts", ".tsx", ".jsx"].iter().any(|s| id.ends_with(s));
    name_ok && is_source && (code.contains("codegenNativeComponent<") || code.contains("codegenNativeComponent("))
}

fn needs_flow_strip(id: &str, code: &str) -> bool {
    let is_js = id.ends_with(".js") || id.ends_with(".jsx");
    let in_react_native = id.contains("/node_modules/react-native/") || id.contains("/node_modules/@react-native/");
    is_js && (in_react_native || code.contains("@flow"))
}

/// The worklets plugin must see app source and the Reanimated and Worklets packages, which ship untransformed source.
fn needs_worklets(id: &str, code: &str) -> bool {
    let is_source = [".ts", ".tsx", ".js", ".jsx"].iter().any(|ext| id.ends_with(ext));
    let in_other_package = id.contains("/node_modules/")
        && !id.contains("/node_modules/react-native-reanimated/")
        && !id.contains("/node_modules/react-native-worklets/");
    is_source
        && !in_other_package
        && (code.contains("worklet") || code.contains("react-native-reanimated") || code.contains("react-native-worklets"))
}

impl Plugin for NativePlugin {
    fn name(&self) -> Cow<'static, str> {
        "spike:native".into()
    }

    async fn resolve_id(&self, _ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        if args.specifier == ENTRY {
            return Ok(Some(HookResolveIdOutput::from_id(ENTRY_RESOLVED)));
        }
        // Port of uniwind's Metro `nativeResolver` (uniwind/src/bundler/adapters/metro/resolvers.ts 69-108):
        // app code and packages get uniwind's components (which accept `className`) for `react-native`, and
        // for a file of `react-native/Libraries` that is one of uniwind's components (e.g. `.../View/View`).
        // uniwind itself and React Native get the real module, except React Native's Animated components
        // (`Animated/components/`), which get uniwind's (so `Animated.View` accepts `className`).
        let Some(importer) = args.importer else { return Ok(None) };
        if self.css_module.is_none() || importer.contains("/node_modules/uniwind/") {
            return Ok(None);
        }
        let from_react_native = importer.contains("/node_modules/react-native/") || importer.contains("/node_modules/@react-native/");
        if from_react_native && !importer.contains("/Animated/components/") {
            return Ok(None);
        }
        let redirect = |target: String| async move {
            match _ctx.resolve(&target, Some(importer), None).await? {
                Ok(id) => {
                    if let Ok(list) = std::env::var("SPIKE_UNIWIND_REDIRECTS") {
                        use std::io::Write;
                        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(list)?;
                        f.write_all(format!("{} {} -> {}\n", importer, args.specifier, id.id).as_bytes())?;
                    }
                    Ok(Some(HookResolveIdOutput::from_resolved_id(id)))
                }
                Err(error) => Err(anyhow::anyhow!("cannot resolve {target}: {error:?}")),
            }
        };
        if args.specifier == "react-native" {
            return redirect("uniwind/components".to_string()).await;
        }
        if args.specifier.starts_with('.') || args.specifier.starts_with("react-native/") {
            if let Ok(resolved) = _ctx.resolve(args.specifier, Some(importer), None).await? {
                let path = resolved.id.to_string();
                if path.contains("/react-native/Libraries/") {
                    let file = path.rsplit('/').next().unwrap_or("");
                    let module = file.split('.').next().unwrap_or("");
                    if UNIWIND_COMPONENTS.contains(&module) {
                        return redirect(format!("uniwind/components/{module}")).await;
                    }
                }
            }
        }
        Ok(None)
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        let path = Path::new(args.id);
        if path.extension().and_then(|e| e.to_str()).is_some_and(|e| ASSET_EXTENSIONS.contains(&e)) {
            let code = asset_module(&self.app, path, &self.platform, &self.assets_out)?;
            return Ok(Some(HookLoadOutput { code: code.into(), module_type: Some(ModuleType::Js), ..Default::default() }));
        }
        if path.extension().and_then(|e| e.to_str()) == Some("css") {
            // the CSS entry becomes its compiled JS module; any other CSS file is empty on native
            let code = match &self.css_module {
                Some((file, code)) if file == path => code.clone(),
                _ => String::new(),
            };
            return Ok(Some(HookLoadOutput { code: code.into(), module_type: Some(ModuleType::Js), ..Default::default() }));
        }
        if args.id != ENTRY_RESOLVED {
            return Ok(None);
        }
        let routes: String = route_files(&self.app)
            .iter()
            .map(|file| {
                let key = format!("/{}", file.strip_prefix(&self.app).unwrap().display());
                format!("  {key:?}: () => import({:?}),\n", file.display().to_string())
            })
            .collect();
        let code = format!(
            "import * as ReactNativeEnvironment from 'react-native/setup-env';\n\
             import NativeWebSocket from 'react-native/Libraries/WebSocket/WebSocket';\n\
             import {{ createApp }} from 'one';\n\
             void ReactNativeEnvironment;\n\
             globalThis.WebSocket = NativeWebSocket;\n\
             globalThis.__vxrnVersion = (globalThis.__vxrnVersion || 0) + 1;\n\
             const routes = {{\n{routes}}};\n\
             createApp({{ routes, routerRoot: \"app\", flags: {{}} }});\n"
        );
        Ok(Some(HookLoadOutput { code: code.into(), module_type: Some(ModuleType::Js), ..Default::default() }))
    }

    async fn transform(&self, _ctx: SharedTransformPluginContext, args: &HookTransformArgs<'_>) -> HookTransformReturn {
        // Spike 2: SPIKE_MODULES_OUT=<file> appends the id of each module in the graph (Q1 call-site count).
        if let Ok(list) = std::env::var("SPIKE_MODULES_OUT") {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(list)?;
            writeln!(f, "{}", args.id)?;
        }
        // Spike 2: in-memory dependency patches (Q2) and the codegen trace (Q1).
        let mut patched = crate::depfix::apply(args.id, args.code);
        // Spike 2 (Q1): SPIKE_CODEGEN=1 runs swc_react_native_codegen on each component spec, before
        // the Flow strip (it reads the types). The file test is One's (`@vxrn/compiler` reactNativeCodegen.ts).
        if std::env::var("SPIKE_CODEGEN").is_ok() && is_codegen_spec(args.id, patched.as_deref().unwrap_or(args.code.as_str())) {
            let source = patched.as_deref().unwrap_or(args.code.as_str());
            patched = Some(swcx::codegen(args.id, source, false)?);
        }
        let args_code: &str = patched.as_deref().unwrap_or(args.code.as_str());
        if needs_flow_strip(args.id, args_code) {
            let code = swcx::strip_flow(args.id, args_code)?;
            return Ok(Some(HookTransformOutput { code: Some(code), ..Default::default() }));
        }
        if let Some(code) = patched {
            if needs_worklets(args.id, &code) {
                let code = swcx::worklets(args.id, &code, &self.worklets_version)?;
                return Ok(Some(HookTransformOutput { code: Some(code), ..Default::default() }));
            }
            return Ok(Some(HookTransformOutput { code: Some(code), ..Default::default() }));
        }
        if needs_flow_strip(args.id, args.code) {
            let code = swcx::strip_flow(args.id, args.code)?;
            return Ok(Some(HookTransformOutput { code: Some(code), ..Default::default() }));
        }
        // React Compiler must see the source first; the worklets pass then runs on its output.
        let is_app_source = !args.id.contains("/node_modules/") && (args.id.ends_with(".tsx") || args.id.ends_with(".ts"));
        let compiled =
            if self.react_compiler && is_app_source { crate::compiler_bench::compile_source(Path::new(args.id), args.code)? } else { None };
        let code = compiled.as_deref().unwrap_or(args.code.as_str());
        if needs_worklets(args.id, code) {
            let code = swcx::worklets(args.id, code, &self.worklets_version)?;
            return Ok(Some(HookTransformOutput { code: Some(code), ..Default::default() }));
        }
        Ok(compiled.map(|code| HookTransformOutput { code: Some(code), ..Default::default() }))
    }

    async fn render_chunk(&self, _ctx: &PluginContext, args: &HookRenderChunkArgs<'_>) -> HookRenderChunkReturn {
        if !self.lower_loops {
            return Ok(None);
        }
        let code = swcx::lower_block_scoping("bundle.js", &args.code, self.minify)?;
        Ok(Some(HookRenderChunkOutput { code, map: Default::default() }))
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load | HookUsage::Transform | HookUsage::RenderChunk
    }
}

fn extensions(platform: &str) -> Vec<String> {
    let mut out = vec![];
    for prefix in [format!(".{platform}"), ".native".to_string(), String::new()] {
        for ext in [".tsx", ".ts", ".jsx", ".js"] {
            out.push(format!("{prefix}{ext}"));
        }
    }
    out.extend([".mjs", ".cjs", ".json"].map(String::from));
    out
}

pub async fn build(
    app: &Path,
    platform: &str,
    out_file: &Path,
    minify: bool,
    lower_loops: bool,
    css_module: Option<(PathBuf, String)>,
    react_compiler: bool,
) -> anyhow::Result<()> {
    let out_dir = out_file.parent().unwrap_or(Path::new(".")).to_path_buf();
    std::fs::create_dir_all(&out_dir)?;
    let mut define = <_>::default();
    let defines = [
        ("__DEV__", "false".to_string()),
        ("process.env.NODE_ENV", "\"production\"".to_string()),
        ("process.env.VXRN_REACT_19", "false".to_string()),
        ("process.env.VITE_ENVIRONMENT", format!("\"{platform}\"")),
        ("process.env.VITE_NATIVE", "\"1\"".to_string()),
        ("process.env.ONE_PLATFORM", format!("\"{platform}\"")),
        ("process.env.EXPO_OS", format!("\"{platform}\"")),
        ("process.env.TAMAGUI_TARGET", "\"native\"".to_string()),
        ("process.env.TAMAGUI_ENVIRONMENT", format!("\"{platform}\"")),
        ("process.env.ONE_APP_NAME", "\"Fixture\"".to_string()),
        ("import.meta.env.SSR", "false".to_string()),
        ("import.meta.env.DEV", "false".to_string()),
        ("import.meta.env.PROD", "true".to_string()),
        ("import.meta.env.MODE", "\"production\"".to_string()),
        ("import.meta.env", "{}".to_string()),
    ];
    for (key, value) in defines {
        Extend::extend(&mut define, [(key.to_string(), value)]);
    }
    let mut module_types = <_>::default();
    Extend::extend(&mut module_types, [(".js".to_string(), ModuleType::Jsx)]);
    let file_name = out_file.file_name().unwrap().to_string_lossy().to_string();
    let options = BundlerOptions {
        input: Some(vec![InputItem { name: Some("main".into()), import: ENTRY.into() }]),
        cwd: Some(app.to_path_buf()),
        dir: Some(out_dir.display().to_string()),
        entry_filenames: Some(file_name.clone().into()),
        platform: Some(Platform::Neutral),
        format: Some(OutputFormat::Iife),
        shim_missing_exports: Some(true),
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(false)),
        intro: Some(rolldown::AddonOutputOption::String(Some(PRELUDE.replace("__PLATFORM__", platform)))),
        minify: Some(RawMinifyOptions::Bool(minify)),
        keep_names: Some(!minify),
        define: Some(define),
        module_types: Some(module_types),
        resolve: Some(ResolveOptions {
            extensions: Some(extensions(platform)),
            // Metro's native conditions. With "import" or "browser" here, a package that lists those keys before
            // "react-native" (uniwind does) resolves to its web build.
            condition_names: Some(["react-native", "require"].map(String::from).to_vec()),
            main_fields: Some(["react-native", "browser", "main", "module"].map(String::from).to_vec()),
            alias_fields: Some(vec![vec!["react-native".to_string()], vec!["browser".to_string()]]),
            ..Default::default()
        }),
        transform: Some(BundlerTransformOptions {
            jsx: Some(Either::Right(JsxOptions { runtime: Some("automatic".into()), ..Default::default() })),
            target: Some(Either::Left("es2020".to_string())),
            ..Default::default()
        }),
        ..Default::default()
    };
    let worklets_package = std::fs::read_to_string(app.join("node_modules/react-native-worklets/package.json")).unwrap_or_default();
    let worklets_version =
        worklets_package.split("\"version\":").nth(1).and_then(|rest| rest.split('"').nth(1)).unwrap_or("0.13.0").to_string();
    let plugin = std::sync::Arc::new(Pluginable::new(NativePlugin {
        app: app.to_path_buf(),
        lower_loops,
        minify,
        worklets_version,
        css_module,
        react_compiler,
        platform: platform.to_string(),
        assets_out: out_dir.join("update-assets"),
    }));
    let mut bundler = Bundler::with_plugins(options, vec![plugin])?;
    let output = bundler.write().await?;
    let mut shown = 0;
    for warning in &output.warnings {
        let text = format!("{warning:?}");
        if !text.contains("MODULE_LEVEL_DIRECTIVE") && shown < 15 {
            shown += 1;
            eprintln!("warning: {}", &text[..text.len().min(260)]);
        }
    }
    eprintln!("wrote {} ({} warnings)", out_file.display(), output.warnings.len());
    Ok(())
}
