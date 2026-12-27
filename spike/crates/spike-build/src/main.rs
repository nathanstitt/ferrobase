mod bundle_id;
mod compiler_bench;
mod depfix;
mod dev;
mod hermes;
mod native;
mod publish;
mod serve;
mod swcx;
mod tailwind_probe;
mod tailwind_rust_probe;
mod uniwind_native;
mod uniwind_probe;
mod web;

use std::path::PathBuf;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn required(args: &[String], name: &str) -> anyhow::Result<String> {
    arg(args, name).ok_or_else(|| anyhow::anyhow!("missing {name}"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("web") => {
            let app = PathBuf::from(required(&args, "--app")?).canonicalize()?;
            let out = PathBuf::from(required(&args, "--out")?);
            web::build(&app, &out, !args.iter().any(|a| a == "--no-minify"), args.iter().any(|a| a == "--react-compiler")).await
        }
        Some("native") => {
            let app = PathBuf::from(required(&args, "--app")?).canonicalize()?;
            let platform = required(&args, "--platform")?;
            let out = PathBuf::from(required(&args, "--out")?);
            let flag = |name: &str| args.iter().any(|a| a == name);
            // --css-module <css file>=<compiled js file>
            let css_module = match arg(&args, "--css-module") {
                Some(pair) => {
                    let (css, js) = pair.split_once('=').ok_or_else(|| anyhow::anyhow!("--css-module needs <css>=<js>"))?;
                    Some((PathBuf::from(css).canonicalize()?, std::fs::read_to_string(js)?))
                }
                None => None,
            };
            native::build(&app, &platform, &out, !flag("--no-minify"), !flag("--no-lower-loops"), css_module, flag("--react-compiler"))
                .await
        }
        Some("codegen") => {
            // Q1 (spike 2): `codegen --in <spec> [--reprint]`. Without --reprint: runs swc_react_native_codegen.
            // With --reprint: only parses and prints, to put Babel's output in the same printed form.
            let input = PathBuf::from(required(&args, "--in")?);
            let code = std::fs::read_to_string(&input)?;
            print!("{}", swcx::codegen(&input.display().to_string(), &code, args.iter().any(|a| a == "--reprint"))?);
            Ok(())
        }
        Some("hermes") => {
            if args.iter().any(|a| a == "--list") {
                for version in hermes::versions() {
                    println!("{version}");
                }
                return Ok(());
            }
            let version: u32 = required(&args, "--bytecode-version")?.parse()?;
            let data_dir = PathBuf::from(arg(&args, "--data-dir").unwrap_or_else(|| "/tmp/spike-data".into()));
            let input = PathBuf::from(required(&args, "--in")?);
            let output = PathBuf::from(required(&args, "--out")?);
            match hermes::compile(&data_dir, version, &input, &output) {
                Err(error) if error.is::<hermes::UnknownVersion>() => {
                    eprintln!("error: {error}");
                    std::process::exit(2);
                }
                other => other,
            }
        }
        Some("dev") => {
            let app = PathBuf::from(required(&args, "--app")?).canonicalize()?;
            let out = PathBuf::from(arg(&args, "--out").unwrap_or_else(|| "/tmp/spike-dev".into()));
            dev::run(&app, &out, required(&args, "--port")?.parse()?).await
        }
        Some("hmr-probe") => {
            let app = PathBuf::from(required(&args, "--app")?).canonicalize()?;
            dev::hmr_probe(&app, &PathBuf::from("/tmp/spike-hmr")).await
        }
        Some("bundle-id") => {
            let app = PathBuf::from(required(&args, "--app")?).canonicalize()?;
            let version: u32 = required(&args, "--bytecode-version")?.parse()?;
            println!("{}", bundle_id::compute(&app, &required(&args, "--platform")?, version)?);
            Ok(())
        }
        Some("publish") => {
            let assets_dir = arg(&args, "--assets-dir").map(PathBuf::from);
            let id = publish::publish(
                &PathBuf::from(required(&args, "--out")?),
                &publish::Update {
                    platform: &required(&args, "--platform")?,
                    runtime_version: &required(&args, "--runtime-version")?,
                    bundle: &PathBuf::from(required(&args, "--bundle")?),
                    assets_dir: assets_dir.as_deref(),
                    bundle_id: &arg(&args, "--bundle-id").unwrap_or_default(),
                    id: arg(&args, "--id").as_deref(),
                    created_at: arg(&args, "--created-at").as_deref(),
                },
            )?;
            println!("{id}");
            Ok(())
        }
        Some("compile-bench") => {
            let root = PathBuf::from(required(&args, "--root")?).canonicalize()?;
            let cache = PathBuf::from(required(&args, "--cache")?);
            let report = arg(&args, "--report").map(PathBuf::from);
            compiler_bench::run(&root, &cache, report.as_deref())
        }
        Some("uniwind-probe") => {
            // Writes the native stylesheet module, in the form of uniwind's Metro transformer.
            let app = PathBuf::from(required(&args, "--app")?).canonicalize()?;
            let platform = required(&args, "--platform")?;
            let json = uniwind_probe::run(&app, &platform, "./global.css").await?;
            let value: serde_json::Value = serde_json::from_str(&json)?;
            let (code, themes) = (value["code"].as_str().unwrap_or(""), value["themes"].as_str().unwrap_or("[]"));
            let module = format!("const {{ Uniwind }} = require('uniwind');Uniwind.__reinit(rt => {code}, {themes}, 'spike');");
            std::fs::write(required(&args, "--out")?, module)?;
            Ok(())
        }
        Some("uniwind-native") => {
            // Q6 (spike 2): uniwind's native style module, as its Metro transformer writes it, with no Node.
            // --debug-dir <dir> also writes the artifact, Tailwind's CSS and uniwind's console lines.
            let app = PathBuf::from(required(&args, "--app")?).canonicalize()?;
            let platform = required(&args, "--platform")?;
            let styles = uniwind_native::build(&app, &platform, "./global.css").await?;
            std::fs::write(required(&args, "--out")?, &styles.module)?;
            if let Some(dir) = arg(&args, "--debug-dir") {
                let dir = PathBuf::from(dir);
                std::fs::create_dir_all(&dir)?;
                std::fs::write(dir.join("uniwind.css"), &styles.artifact)?;
                std::fs::write(dir.join(format!("{platform}.tailwind.css")), &styles.tailwind_css)?;
                std::fs::write(dir.join(format!("{platform}.log.txt")), styles.log.join("\n"))?;
            }
            eprintln!(
                "uniwind native ({platform}): {} bytes, {} candidates, Tailwind {}; {}; {} console lines",
                styles.module.len(),
                styles.candidates,
                styles.tailwind_version,
                styles.timings,
                styles.log.len()
            );
            Ok(())
        }
        Some("css-ast") => {
            // Q6: the Lightning CSS crate's AST as the adapter gives it to uniwind's code (JSON).
            print!("{}", uniwind_native::parse_css(&std::fs::read_to_string(args.get(1).ok_or_else(|| anyhow::anyhow!("missing file"))?)?));
            Ok(())
        }
        Some("tailwind-rust-probe") => {
            let css = PathBuf::from(required(&args, "--css")?).canonicalize()?;
            let candidates: Vec<String> = required(&args, "--candidates")?.split(',').map(String::from).collect();
            let started = std::time::Instant::now();
            let package = arg(&args, "--package").map(PathBuf::from);
            let output = tailwind_rust_probe::run(&css, package.as_deref(), &candidates)?;
            eprintln!("tailwind in Rust: {} bytes of CSS in {} ms", output.len(), started.elapsed().as_millis());
            std::fs::write(required(&args, "--out")?, output)?;
            Ok(())
        }
        Some("tailwind-probe") => {
            let css = PathBuf::from(required(&args, "--css")?).canonicalize()?;
            let package = PathBuf::from(required(&args, "--package")?).canonicalize()?;
            let candidates: Vec<String> = required(&args, "--candidates")?.split(',').map(String::from).collect();
            let started = std::time::Instant::now();
            let output = tailwind_probe::run(&css, &package, &candidates)?;
            eprintln!("tailwind in QuickJS: {} bytes of CSS in {} ms", output.len(), started.elapsed().as_millis());
            std::fs::write(required(&args, "--out")?, output)?;
            Ok(())
        }
        Some("flow-strip") => {
            let file = args.get(1).ok_or_else(|| anyhow::anyhow!("missing file"))?;
            print!("{}", swcx::strip_flow(file, &std::fs::read_to_string(file)?)?);
            Ok(())
        }
        Some("worklets") => {
            let file = args.get(1).ok_or_else(|| anyhow::anyhow!("missing file"))?;
            print!("{}", swcx::worklets(file, &std::fs::read_to_string(file)?, "0.13.1")?);
            Ok(())
        }
        Some("serve") => {
            let dir = PathBuf::from(required(&args, "--dir")?);
            let port: u16 = required(&args, "--port")?.parse()?;
            serve::serve(&dir, port)
        }
        _ => {
            eprintln!("usage: spike-build <web|native|serve|hermes>");
            std::process::exit(2);
        }
    }
}
